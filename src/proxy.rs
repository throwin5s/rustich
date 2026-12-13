//! A tiny local HTTP proxy between mpv and Twitch.
//!
//! mpv is pointed at `http://127.0.0.1:<port>/playlist.m3u8`. Twitch's current
//! playlist is fetched a second at a time, its ad segments are dropped, and the
//! segment URIs are pointed at `/seg/<id>` on this same server. Segments are
//! streamed through untouched, so the proxy never holds more than one of them
//! in memory.
//!
//! No network request happens while the state is locked: mpv asks for a
//! playlist and a segment at the same time, and waiting on one behind the other
//! was enough to make playback hitch.
//!
//! The playlist is refreshed by a thread of its own, once a second, and mpv is
//! served the last one that came back. Asking Twitch while mpv waits is a stall
//! the picture cannot buffer through: a slow answer, or one that had to be
//! retried, used to be a hole in the middle of the stream.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::ads;
use crate::util::resolve_url;

/// How often the served playlist becomes Twitch's newest one. mpv reloads a
/// live playlist about every target duration — two seconds on Twitch — so a
/// little more often than that is enough to make a reload instant.
const REFRESH_EVERY: Duration = Duration::from_secs(1);
/// How often a stream that has ended is asked about. It is not coming back by
/// itself, and a tile can sit on its "stream ended" line for hours; asking once
/// a second for the whole of that is a request nobody needs.
const REFRESH_ENDED: Duration = Duration::from_secs(10);

/// How many times one segment is fetched before the proxy gives up on it, and
/// how long it waits between tries. A dropped connection is a hiccup on the
/// link; a 502 handed to mpv instead is a stall it has to ride out.
const SEGMENT_TRIES: u32 = 3;
const SEGMENT_BACKOFF: Duration = Duration::from_millis(200);

/// How many recent IDs to keep in addition to the active playlists.
const SEGMENTS_KEPT_BEHIND: u64 = 240;

/// How long a request for a playlist that has nothing in it yet is held open.
/// A channel opened during a preroll ad has no segment to serve until the ad
/// is over, and an empty playlist is exactly what a player reads as the end of
/// the stream: holding the request is waiting out the ad, failing it is a
/// stream that never starts.
const PLAYLIST_WAIT: Duration = Duration::from_secs(35);
const PLAYLIST_POLL: Duration = Duration::from_millis(250);

pub struct Proxy {
    pub port: u16,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    /// A playlist was fetched at least once.
    pub live: bool,
    /// The current playlist had nothing but ads left in it.
    pub ad_break: bool,
    /// The last error from Twitch, if any.
    pub error: Option<String>,
}

/// Download rate of the recent segments, which `RUSTICH_DEBUG` prints. It was
/// the guess Auto quality went by once, which is why Auto sat on 720p: timing
/// a handful of small live segments measures the link badly.
#[derive(Default)]
struct Speed {
    samples: VecDeque<(u64, f64)>,
}

impl Speed {
    fn push(&mut self, bytes: u64, elapsed: Duration) {
        self.samples
            .push_back((bytes, elapsed.as_secs_f64().max(0.001)));
        while self.samples.len() > 12 {
            self.samples.pop_front();
        }
    }

    fn bytes_per_second(&self) -> f64 {
        if self.samples.len() < 2 {
            return 0.0;
        }
        let bytes: u64 = self.samples.iter().map(|(bytes, _)| bytes).sum();
        let seconds: f64 = self.samples.iter().map(|(_, seconds)| seconds).sum();
        if seconds <= 0.0 {
            return 0.0;
        }
        bytes as f64 / seconds
    }
}

struct Inner {
    port: u16,
    playlist_url: String,
    headers: Vec<(String, String)>,
    strip_ads: bool,
    playlist: String,
    playlist_ids: Arc<HashSet<u64>>,
    served_ids: Arc<HashSet<u64>>,
    previous_served_ids: Arc<HashSet<u64>>,
    /// Every upstream segment URL and the proxy's own number for it, handed
    /// out in the order the URLs were first seen. That number is both the
    /// `/seg/<id>` the playlist points at and its media sequence number.
    ids: HashMap<String, u64>,
    /// The reverse of `ids`, for answering `/seg/<id>`.
    segments: HashMap<u64, String>,
    next_id: u64,
    speed: Speed,
    snapshot: Snapshot,
}

impl Inner {
    fn playlist_for_client(&mut self) -> String {
        // While mpv is paused or behind, background refreshes must not age
        // out its playlist. Keep the prior reply too for concurrent reads.
        if !Arc::ptr_eq(&self.playlist_ids, &self.served_ids) {
            let last = std::mem::replace(&mut self.served_ids, self.playlist_ids.clone());
            if *last != *self.served_ids {
                self.previous_served_ids = last;
            }
        }
        self.playlist.clone()
    }
}

struct Shared {
    inner: Mutex<Inner>,
    agent: ureq::Agent,
}

impl Proxy {
    pub fn start(
        playlist_url: String,
        headers: Vec<(String, String)>,
        strip_ads: bool,
    ) -> Result<Proxy, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("could not open a local port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("could not read the local port: {e}"))?
            .port();

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent(crate::twitch::UA)
            .build();

        let shared = Arc::new(Shared {
            agent,
            inner: Mutex::new(Inner {
                port,
                playlist_url,
                headers,
                strip_ads,
                playlist: String::new(),
                playlist_ids: Arc::default(),
                served_ids: Arc::default(),
                previous_served_ids: Arc::default(),
                ids: HashMap::new(),
                segments: HashMap::new(),
                next_id: 0,
                speed: Speed::default(),
                snapshot: Snapshot::default(),
            }),
        });

        // Fetch once up front so a dead channel or a bad token is reported in
        // the window instead of as a silent black screen.
        refresh(&shared)?;

        let stop = Arc::new(AtomicBool::new(false));

        // The playlist keeps itself current, off mpv's path. A failed fetch
        // leaves the last good playlist in place: Twitch being unreachable for
        // a second is not a reason to stop the picture, and the segments mpv
        // already has are fetched by id whether the playlist moved or not.
        let refresh_shared = shared.clone();
        let refresh_stop = stop.clone();
        thread::spawn(move || {
            while !refresh_stop.load(Ordering::Relaxed) {
                let ended = match refresh_shared.inner.lock() {
                    Ok(inner) => inner.snapshot.error.is_some(),
                    Err(_) => break,
                };

                thread::sleep(if ended { REFRESH_ENDED } else { REFRESH_EVERY });
                if refresh_stop.load(Ordering::Relaxed) {
                    break;
                }
                let _ = refresh(&refresh_shared);
            }
        });

        let thread_shared = shared.clone();
        let thread_stop = stop.clone();
        thread::spawn(move || {
            for incoming in listener.incoming() {
                if thread_stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = incoming else { continue };
                let shared = thread_shared.clone();
                thread::spawn(move || {
                    let _ = serve(stream, &shared);
                });
            }
        });

        Ok(Proxy { port, shared, stop })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/playlist.m3u8", self.port)
    }

    pub fn snapshot(&self) -> Snapshot {
        match self.shared.inner.lock() {
            Ok(inner) => inner.snapshot.clone(),
            Err(_) => Snapshot::default(),
        }
    }

    /// Bits per second the stream is actually arriving at.
    pub fn speed_bps(&self) -> f64 {
        match self.shared.inner.lock() {
            Ok(inner) => inner.speed.bytes_per_second() * 8.0,
            Err(_) => 0.0,
        }
    }

    /// Turns ad stripping on or off without rebuilding the player: the next
    /// playlist reload picks it up.
    pub fn set_strip_ads(&self, strip: bool) {
        if let Ok(mut inner) = self.shared.inner.lock() {
            inner.strip_ads = strip;
        }
    }

    /// The playlist currently being served, for `--probe`.
    pub fn playlist(&self) -> String {
        match self.shared.inner.lock() {
            Ok(inner) => inner.playlist.clone(),
            Err(_) => String::new(),
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Unblock the accept loop.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Fetches Twitch's current playlist outside the lock, then applies it.
fn refresh(shared: &Shared) -> Result<(), String> {
    let (url, headers) = {
        let Ok(inner) = shared.inner.lock() else {
            return Err("the proxy state was poisoned".to_string());
        };
        (inner.playlist_url.clone(), inner.headers.clone())
    };

    let body = fetch(&shared.agent, &url, &headers)?;

    if let Ok(mut inner) = shared.inner.lock() {
        apply(&mut inner, &body);
    }
    Ok(())
}

fn fetch(agent: &ureq::Agent, url: &str, headers: &[(String, String)]) -> Result<String, String> {
    let mut request = agent.get(url);
    for (name, value) in headers {
        request = request.set(name, value);
    }

    match request.call() {
        Ok(response) => response
            .into_string()
            .map_err(|err| format!("could not read Twitch's playlist: {err}")),
        Err(err) => Err(describe(err)),
    }
}

/// Filters the playlist and rewrites its segment URIs. No I/O, so this can hold
/// the lock without getting in the way of a segment request.
fn apply(inner: &mut Inner, body: &str) {
    let base = inner.playlist_url.clone();
    let port = inner.port;
    let strip_ads = inner.strip_ads;

    let mut playlist_ids = HashSet::new();
    let filtered = ads::filter(body, strip_ads, |uri| {
        let absolute = resolve_url(&base, uri);
        let id = *inner.ids.entry(absolute.clone()).or_insert_with(|| {
            let id = inner.next_id;
            inner.next_id += 1;
            inner.segments.insert(id, absolute);
            id
        });
        playlist_ids.insert(id);
        (format!("http://127.0.0.1:{port}/seg/{id}"), id)
    });

    if filtered.upstream_segments == 0 || filtered.segments != 0 {
        inner.playlist = filtered.playlist;
        // Repeated pulls of the same window should not displace an older reply.
        if playlist_ids != *inner.playlist_ids {
            inner.playlist_ids = Arc::new(playlist_ids);
        }
    }
    prune(inner);

    if filtered.upstream_segments == 0 {
        // The stream ended (or went offline): hand mpv an empty playlist and let
        // it stop on its own.
        inner.snapshot.live = false;
        inner.snapshot.ad_break = false;
        inner.snapshot.error = Some("the stream ended".to_string());
        return;
    }

    if filtered.segments == 0 {
        // Nothing but ads so far: keep serving the last real playlist so mpv
        // waits instead of failing.
        inner.snapshot.live = !inner.playlist.is_empty();
        inner.snapshot.ad_break = true;
        inner.snapshot.error = None;
        return;
    }

    inner.snapshot.live = true;
    inner.snapshot.ad_break = filtered.had_ads;
    inner.snapshot.error = None;
}

fn prune(inner: &mut Inner) {
    let cutoff = inner.next_id.saturating_sub(SEGMENTS_KEPT_BEHIND);
    let keep = |id: &u64| {
        *id >= cutoff
            || inner.playlist_ids.contains(id)
            || inner.served_ids.contains(id)
            || inner.previous_served_ids.contains(id)
    };
    inner.ids.retain(|_, id| keep(id));
    inner.segments.retain(|id, _| keep(id));
}

fn serve(mut stream: TcpStream, shared: &Shared) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut buf = [0u8; 2048];

    while head.len() < 16 * 1024 {
        let read = stream.read(&mut buf)?;
        if read == 0 {
            break;
        }
        head.extend_from_slice(&buf[..read]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }

    let line_end = head.iter().position(|&b| b == b'\r').unwrap_or(head.len());
    let request = String::from_utf8_lossy(&head[..line_end]).to_string();
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");

    if method != "GET" {
        return respond(&mut stream, 405, "text/plain", b"only GET");
    }

    if path.starts_with("/playlist.m3u8") {
        // The playlist the refresher last brought back, handed over at once:
        // mpv asking for it must never wait on Twitch. An ad break that has
        // left nothing but ads behind it is the one thing worth waiting for,
        // and only when there is no earlier playlist to keep serving.
        let waited = Instant::now();
        let body = loop {
            let (body, waiting) = match shared.inner.lock() {
                Ok(mut inner) => (
                    inner.playlist_for_client(),
                    inner.snapshot.ad_break && inner.playlist.is_empty(),
                ),
                Err(_) => return respond(&mut stream, 500, "text/plain", b"proxy state lost"),
            };

            if !body.is_empty() || !waiting {
                break body;
            }
            if waited.elapsed() >= PLAYLIST_WAIT {
                break body;
            }
            thread::sleep(PLAYLIST_POLL);
        };

        if body.is_empty() {
            return respond(
                &mut stream,
                502,
                "text/plain",
                b"the stream playlist could not be fetched",
            );
        }
        return respond(
            &mut stream,
            200,
            "application/vnd.apple.mpegurl",
            body.as_bytes(),
        );
    }

    if let Some(rest) = path.strip_prefix("/seg/") {
        let id: u64 = match rest
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap_or("")
            .parse()
        {
            Ok(id) => id,
            Err(_) => return respond(&mut stream, 400, "text/plain", b"bad segment id"),
        };

        let (url, headers) = {
            let Ok(inner) = shared.inner.lock() else {
                return respond(&mut stream, 500, "text/plain", b"proxy state lost");
            };
            match inner.segments.get(&id) {
                Some(url) => (url.clone(), inner.headers.clone()),
                None => return respond(&mut stream, 404, "text/plain", b"unknown segment"),
            }
        };

        let started = Instant::now();
        let data = match fetch_segment(shared, &url, &headers) {
            Ok(data) => data,
            Err(err) => return respond(&mut stream, 502, "text/plain", err.as_bytes()),
        };

        if let Ok(mut inner) = shared.inner.lock() {
            inner.speed.push(data.len() as u64, started.elapsed());
        }
        return respond(&mut stream, 200, content_type(&url), &data);
    }

    respond(&mut stream, 404, "text/plain", b"rustich proxy")
}

/// One whole segment, retried: a connection that drops mid-segment is a hiccup
/// on the link, and mpv counting it as a failed segment is a stall.
fn fetch_segment(
    shared: &Shared,
    url: &str,
    headers: &[(String, String)],
) -> Result<Vec<u8>, String> {
    let mut problem = String::new();

    for attempt in 0..SEGMENT_TRIES {
        if attempt > 0 {
            thread::sleep(SEGMENT_BACKOFF * attempt);
        }

        let mut request = shared.agent.get(url);
        for (name, value) in headers {
            request = request.set(name, value);
        }

        match request.call() {
            Ok(response) => {
                let mut data = Vec::new();
                match response.into_reader().read_to_end(&mut data) {
                    Ok(_) => return Ok(data),
                    Err(err) => problem = err.to_string(),
                }
            }
            Err(err) => problem = describe(err),
        }
    }

    Err(problem)
}

fn content_type(url: &str) -> &'static str {
    let lower = url.to_lowercase();
    if lower.contains(".aac") || lower.contains("audio_only") {
        "audio/aac"
    } else if lower.contains(".m4s") || lower.contains(".mp4") {
        "video/mp4"
    } else {
        "video/mp2t"
    }
}

fn respond(
    stream: &mut TcpStream,
    code: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        _ => "Bad Gateway",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn describe(err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(code, _) => format!("Twitch answered HTTP {code}"),
        ureq::Error::Transport(t) => format!("network error: {t}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    #[test]
    fn playlist_turnover_keeps_segment_ids_addressable() {
        let mut inner = Inner {
            port: 1234,
            playlist_url: "https://example.com/live.m3u8".into(),
            headers: Vec::new(),
            strip_ads: true,
            playlist: String::new(),
            playlist_ids: Arc::default(),
            served_ids: Arc::default(),
            previous_served_ids: Arc::default(),
            ids: HashMap::new(),
            segments: HashMap::new(),
            next_id: 0,
            speed: Speed::default(),
            snapshot: Snapshot::default(),
        };
        apply(&mut inner, "#EXTM3U\n#EXTINF:2,\nold.ts\n");
        assert!(inner
            .playlist_for_client()
            .lines()
            .any(|line| line.ends_with("/seg/0")));

        let mut body = String::from("#EXTM3U\n");
        for i in 0..300 {
            writeln!(body, "#EXTINF:2,\nnew-{i}.ts").unwrap();
        }
        apply(&mut inner, &body);
        assert!(inner.playlist.lines().any(|line| line.ends_with("/seg/1")));
        assert!(inner.segments.contains_key(&1), "in the current playlist");
        assert!(inner.segments.contains_key(&0), "in the last playlist sent");

        apply(&mut inner, "#EXTM3U\n#EXTINF:2,AmazonAd\nad.ts\n");
        assert!(inner.segments.contains_key(&1), "still served during ads");
        assert!(inner.segments.contains_key(&0), "still in the last reply");

        inner.playlist_for_client();
        apply(&mut inner, &body);
        inner.playlist_for_client();
        assert!(inner.segments.contains_key(&0), "in the prior reply");

        apply(&mut inner, "#EXTM3U\n#EXTINF:2,\nnext.ts\n");
        inner.playlist_for_client();
        apply(&mut inner, "#EXTM3U\n#EXTINF:2,\nnext.ts\n");
        assert!(!inner.segments.contains_key(&0));
        assert!(!inner.ids.contains_key("https://example.com/old.ts"));
    }
}
