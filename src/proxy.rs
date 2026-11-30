//! A tiny local HTTP proxy between mpv and Twitch.
//!
//! mpv is pointed at `http://127.0.0.1:<port>/playlist.m3u8`. Every time mpv
//! reloads the playlist this fetches Twitch's current one, drops the ad
//! segments and hands back a playlist whose segment URIs point at `/seg/<id>`
//! on this same server. Segments are streamed through untouched, so the proxy
//! never holds more than one of them in memory.
//!
//! No network request happens while the state is locked: mpv asks for a
//! playlist and a segment at the same time, and waiting on one behind the other
//! was enough to make playback hitch.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::ads;
use crate::util::resolve_url;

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

/// Download rate of the recent segments, which is what the auto quality uses.
/// Timing how long each fetch took matters: measuring how often segments
/// arrive would just measure the playback rate, not what the link can do.
#[derive(Default)]
struct Speed {
    samples: VecDeque<(u64, f64)>,
}

impl Speed {
    fn push(&mut self, bytes: u64, elapsed: Duration) {
        self.samples.push_back((bytes, elapsed.as_secs_f64().max(0.001)));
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
    segments: HashMap<u32, String>,
    ids: HashMap<String, u32>,
    next_id: u32,
    seqs: HashMap<String, u64>,
    next_seq: u64,
    speed: Speed,
    snapshot: Snapshot,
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
                segments: HashMap::new(),
                ids: HashMap::new(),
                next_id: 0,
                seqs: HashMap::new(),
                next_seq: 0,
                speed: Speed::default(),
                snapshot: Snapshot::default(),
            }),
        });

        // Fetch once up front so a dead channel or a bad token is reported in
        // the window instead of as a silent black screen.
        refresh(&shared)?;

        let stop = Arc::new(AtomicBool::new(false));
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

        Ok(Proxy {
            port,
            shared,
            stop,
        })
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

    // Taken out so the mapping closure can use them; put back right after.
    let mut segments = std::mem::take(&mut inner.segments);
    let mut ids = std::mem::take(&mut inner.ids);
    let mut seqs = std::mem::take(&mut inner.seqs);
    let mut next_id = inner.next_id;
    let mut next_seq = inner.next_seq;

    let filtered = ads::filter(body, strip_ads, |uri| {
        let absolute = resolve_url(&base, uri);

        let id = *ids.entry(absolute.clone()).or_insert_with(|| {
            let id = next_id;
            next_id += 1;
            segments.insert(id, absolute.clone());
            id
        });
        let seq = *seqs.entry(absolute).or_insert_with(|| {
            let seq = next_seq;
            next_seq += 1;
            seq
        });

        (format!("http://127.0.0.1:{port}/seg/{id}"), seq)
    });

    inner.segments = segments;
    inner.ids = ids;
    inner.seqs = seqs;
    inner.next_id = next_id;
    inner.next_seq = next_seq;

    if filtered.upstream_segments == 0 {
        // The stream ended (or went offline): hand mpv an empty playlist and let
        // it stop on its own.
        inner.playlist = filtered.playlist;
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

    inner.playlist = filtered.playlist;
    inner.snapshot.live = true;
    inner.snapshot.ad_break = filtered.had_ads;
    inner.snapshot.error = None;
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
        let _ = refresh(shared);

        let body = match shared.inner.lock() {
            Ok(inner) => inner.playlist.clone(),
            Err(_) => return respond(&mut stream, 500, "text/plain", b"proxy state lost"),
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
        let id: u32 = match rest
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

        let mut request = shared.agent.get(&url);
        for (name, value) in &headers {
            request = request.set(name, value);
        }

        let started = Instant::now();

        return match request.call() {
            Ok(response) => {
                let mut data = Vec::new();
                if let Err(err) = response.into_reader().read_to_end(&mut data) {
                    return respond(&mut stream, 502, "text/plain", err.to_string().as_bytes());
                }
                if let Ok(mut inner) = shared.inner.lock() {
                    inner.speed.push(data.len() as u64, started.elapsed());
                }
                respond(&mut stream, 200, content_type(&url), &data)
            }
            Err(err) => respond(&mut stream, 502, "text/plain", describe(err).as_bytes()),
        };
    }

    respond(&mut stream, 404, "text/plain", b"rustich proxy")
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
