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
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::ads;
use crate::util::resolve_url;

/// How often the served playlist becomes Twitch's newest one. mpv reloads a
/// live playlist about every target duration — two seconds on Twitch — so a
/// little more often than that is enough to make a reload instant.
const REFRESH_EVERY: Duration = Duration::from_millis(250);
/// How often a stream that has ended is asked about. It is not coming back by
/// itself, and a tile can sit on its "stream ended" line for hours; asking once
/// a second for the whole of that is a request nobody needs.
const REFRESH_ENDED: Duration = Duration::from_secs(10);

/// How many times one segment is fetched before the proxy gives up on it, and
/// how long it waits between tries. A dropped connection is a hiccup on the
/// link; a 502 handed to mpv instead is a stall it has to ride out.
const SEGMENT_TRIES: u32 = 3;
const SEGMENT_BACKOFF: Duration = Duration::from_millis(200);
/// A prefetch URL can show up before Twitch's CDN has the segment ready, so
/// the background fetch tries for longer before marking the slot failed.
const PREFETCH_TRIES: u32 = 8;
const PREFETCH_BACKOFF: Duration = Duration::from_millis(300);

/// How many recent IDs to keep in addition to the active playlists.
const SEGMENTS_KEPT_BEHIND: u64 = 240;

/// How much of the live stream the proxy waits to buffer before allowing
/// playback to start. That buffer absorbs ordinary delivery jitter instead of
/// turning every hiccup into a rebuffer.
const LIVE_BUFFER: f64 = 0.3;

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
    /// Program-date-time of each segment, for placing live jumps on the real
    /// stream's clock.
    timeline: HashMap<u64, (f64, f64)>,
    /// The kept segments in playlist order, with their program-date-time
    /// bounds, for serving the continuous live stream.
    live_timeline: Vec<(u64, f64, f64)>,
    /// Program-date-time where the current continuous live stream started.
    live_start: Option<f64>,
    /// Twitch's wall clock minus this machine's, fixed by the first playlist.
    clock_offset: Option<f64>,
    /// Program-date-time of the segment that became mpv's timeline zero.
    anchor: Option<f64>,
    /// Segments already being pulled from Twitch ahead of mpv asking for them.
    prefetch: HashMap<u64, Arc<Prefetch>>,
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

/// One segment fetched ahead of mpv, so its bytes are already waiting when
/// mpv asks for it instead of paying Twitch's start-of-segment delay again.
struct Prefetch {
    state: Mutex<PrefetchState>,
    ready: Condvar,
}

#[derive(Default)]
struct PrefetchState {
    data: Vec<u8>,
    first_at: Option<Instant>,
    done: bool,
    failed: bool,
    served: bool,
}

impl Prefetch {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PrefetchState::default()),
            ready: Condvar::new(),
        })
    }
}

impl Proxy {
    pub fn start(
        playlist_url: String,
        headers: Vec<(String, String)>,
        strip_ads: bool,
    ) -> Result<Proxy, String> {
        Self::start_inner(playlist_url, headers, strip_ads, false)
    }

    /// Serves a past broadcast. Its playlist is complete and does not move, so
    /// it is fetched once instead of polled every second.
    pub fn start_vod(
        playlist_url: String,
        headers: Vec<(String, String)>,
        strip_ads: bool,
    ) -> Result<Proxy, String> {
        Self::start_inner(playlist_url, headers, strip_ads, true)
    }

    fn start_inner(
        playlist_url: String,
        headers: Vec<(String, String)>,
        strip_ads: bool,
        vod: bool,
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
                timeline: HashMap::new(),
                live_timeline: Vec::new(),
                live_start: None,
                clock_offset: None,
                anchor: None,
                prefetch: HashMap::new(),
                next_id: 0,
                speed: Speed::default(),
                snapshot: Snapshot::default(),
            }),
        });

        // Fetch once up front so a dead channel or a bad token is reported in
        // the window instead of as a silent black screen.
        refresh(&shared)?;

        if vod {
            let empty = match shared.inner.lock() {
                Ok(inner) => inner.playlist.is_empty(),
                Err(_) => true,
            };
            if empty {
                return Err("this broadcast has no playable video".to_string());
            }
        }

        let stop = Arc::new(AtomicBool::new(false));

        // The playlist keeps itself current, off mpv's path. A failed fetch
        // leaves the last good playlist in place: Twitch being unreachable for
        // a second is not a reason to stop the picture, and the segments mpv
        // already has are fetched by id whether the playlist moved or not.
        // A past broadcast's playlist already has its whole timeline, so it is
        // left alone.
        if !vod {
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
        }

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

    /// The continuous live stream mpv plays: Twitch's kept segments stitched
    /// together with no HLS reloads or segment boundaries between them.
    pub fn live_url(&self) -> String {
        format!("http://127.0.0.1:{}/live.ts", self.port)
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

    /// Where playback has to be, in mpv's timeline seconds, to be watching
    /// the real stream at this moment. `None` until mpv has connected.
    pub fn live_target(&self) -> Option<f64> {
        let inner = self.shared.inner.lock().ok()?;
        let offset = inner.clock_offset.unwrap_or(0.0);
        if let Some(start) = inner.live_start {
            return Some(unix_now() + offset - start);
        }
        let anchor = inner.anchor?;
        Some(unix_now() + offset - anchor)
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
fn refresh(shared: &Arc<Shared>) -> Result<(), String> {
    let (url, headers) = {
        let Ok(inner) = shared.inner.lock() else {
            return Err("the proxy state was poisoned".to_string());
        };
        (inner.playlist_url.clone(), inner.headers.clone())
    };

    let body = fetch(&shared.agent, &url, &headers)?;

    let started = {
        let Ok(mut inner) = shared.inner.lock() else {
            return Ok(());
        };
        apply(&mut inner, &body)
    };
    for (_, slot, url) in started {
        let shared = shared.clone();
        let headers = headers.clone();
        thread::spawn(move || prefetch_segment(shared, slot, url, headers));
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
fn apply(inner: &mut Inner, body: &str) -> Vec<(u64, Arc<Prefetch>, String)> {
    let now = unix_now();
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

    let mut started = Vec::new();
    for segment in &filtered.timeline {
        inner
            .timeline
            .insert(segment.seq, (segment.start, segment.end));
        if segment.prefetch && !inner.prefetch.contains_key(&segment.seq) {
            if let Some(url) = inner.segments.get(&segment.seq).cloned() {
                let slot = Prefetch::new();
                inner.prefetch.insert(segment.seq, slot.clone());
                started.push((segment.seq, slot, url));
            }
        }
    }
    if filtered.segments != 0 {
        inner.live_timeline = filtered
            .timeline
            .iter()
            .map(|segment| (segment.seq, segment.start, segment.end))
            .collect();
    }
    if inner.clock_offset.is_none() {
        if let Some(clock) = filtered.clock {
            let offset = clock - now;
            inner.clock_offset = Some(if offset.abs() <= 60.0 { offset } else { 0.0 });
        }
    }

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
        return started;
    }

    if filtered.segments == 0 {
        // Nothing but ads so far: keep serving the last real playlist so mpv
        // waits instead of failing.
        inner.snapshot.live = !inner.playlist.is_empty();
        inner.snapshot.ad_break = true;
        inner.snapshot.error = None;
        return started;
    }

    inner.snapshot.live = true;
    inner.snapshot.ad_break = filtered.had_ads;
    inner.snapshot.error = None;
    started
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
    inner.timeline.retain(|id, _| keep(id));
    // Prefetch slots are only needed for the live window around now. Once a
    // segment has played and slid behind the live point, its buffer can go.
    let now = unix_now() + inner.clock_offset.unwrap_or(0.0);
    let live = inner.live_timeline.clone();
    inner.prefetch.retain(|id, _| {
        let still_live = live
            .iter()
            .any(|(segment, _, end)| segment == id && *end >= now - 2.0);
        still_live
            || (*id >= inner.next_id.saturating_sub(8)
                && inner.playlist_ids.contains(id)
                && live.is_empty())
    });
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

/// Pulls one prefetch segment in the background into its slot, waking any
/// request already waiting for it as each chunk lands.
fn prefetch_segment(
    shared: Arc<Shared>,
    slot: Arc<Prefetch>,
    url: String,
    headers: Vec<(String, String)>,
) {
    for attempt in 0..PREFETCH_TRIES {
        if attempt > 0 {
            thread::sleep(PREFETCH_BACKOFF * attempt.min(4));
        }

        let mut request = shared.agent.get(&url);
        for (name, value) in &headers {
            request = request.set(name, value);
        }

        match request.call() {
            Ok(response) => {
                let mut reader = response.into_reader();
                let mut buf = [0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => {
                            if let Ok(mut state) = slot.state.lock() {
                                state.done = true;
                                slot.ready.notify_all();
                            }
                            return;
                        }
                        Ok(n) => {
                            let Ok(mut state) = slot.state.lock() else {
                                return;
                            };
                            if state.data.is_empty() {
                                state.first_at = Some(Instant::now());
                            }
                            state.data.extend_from_slice(&buf[..n]);
                            slot.ready.notify_all();
                        }
                        Err(_) => {
                            if let Ok(mut state) = slot.state.lock() {
                                state.done = true;
                                slot.ready.notify_all();
                            }
                            return;
                        }
                    }
                }
            }
            Err(_) => {}
        }
    }

    if let Ok(mut state) = slot.state.lock() {
        state.done = true;
        if state.data.is_empty() {
            state.failed = true;
        }
        slot.ready.notify_all();
    }
}

/// Streams a prefetched segment to mpv, waiting on the slot as bytes arrive.
/// `Ok(None)` means the prefetch gave up, so the request should fall back to
/// fetching the segment directly.
fn stream_prefetched(
    stream: &mut TcpStream,
    slot: &Prefetch,
    content_type: &str,
) -> Result<Option<u64>, String> {
    let mut state = slot
        .state
        .lock()
        .map_err(|_| "prefetch state lost".to_string())?;
    if state.served {
        return Ok(None);
    }
    while state.data.is_empty() && !state.done {
        state = slot
            .ready
            .wait(state)
            .map_err(|_| "prefetch state lost".to_string())?;
    }
    if state.data.is_empty() || state.failed {
        return Ok(None);
    }
    drop(state);

    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(head.as_bytes())
        .map_err(|err| err.to_string())?;

    let mut state = slot
        .state
        .lock()
        .map_err(|_| "prefetch state lost".to_string())?;
    let mut sent = 0usize;
    loop {
        let end = state.data.len();
        if sent < end {
            let chunk = state.data[sent..end].to_vec();
            sent = end;
            drop(state);
            stream
                .write_all(&chunk)
                .map_err(|err| err.to_string())?;
            state = slot
                .state
                .lock()
                .map_err(|_| "prefetch state lost".to_string())?;
            continue;
        }
        if state.done {
            break;
        }
        state = slot
            .ready
            .wait(state)
            .map_err(|_| "prefetch state lost".to_string())?;
    }
    let _ = stream.flush();
    state.served = true;
    state.data = Vec::new();
    Ok(Some(sent as u64))
}

fn serve(mut stream: TcpStream, shared: &Shared) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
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

    if path.starts_with("/live.ts") {
        return serve_live(&mut stream, shared);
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

        let (url, headers, prefetched) = {
            let Ok(mut inner) = shared.inner.lock() else {
                return respond(&mut stream, 500, "text/plain", b"proxy state lost");
            };
            // The first segment mpv asks for is the one its timeline starts
            // at. Recording it lets the app turn the real stream's clock into
            // a position mpv can seek to, even after a long pause.
            if inner.anchor.is_none() {
                if let Some((start, _)) = inner.timeline.get(&id) {
                    inner.anchor = Some(*start);
                }
            }
            let prefetched = inner.prefetch.get(&id).cloned();
            match inner.segments.get(&id) {
                Some(url) => (url.clone(), inner.headers.clone(), prefetched),
                None => return respond(&mut stream, 404, "text/plain", b"unknown segment"),
            }
        };

        let started = Instant::now();
        let mut bytes = None;
        if let Some(slot) = prefetched {
            match stream_prefetched(&mut stream, &slot, content_type(&url)) {
                Ok(Some(count)) => bytes = Some(count),
                Ok(None) => {}
                Err(err) => {
                    let _ = respond(&mut stream, 502, "text/plain", err.as_bytes());
                    return Ok(());
                }
            }
        }
        let bytes = match bytes {
            Some(count) => count,
            None => match stream_segment(&mut stream, shared, &url, &headers, content_type(&url)) {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = respond(&mut stream, 502, "text/plain", err.as_bytes());
                    return Ok(());
                }
            },
        };

        if let Ok(mut inner) = shared.inner.lock() {
            inner.speed.push(bytes, started.elapsed());
        }
        return Ok(());
    }

    respond(&mut stream, 404, "text/plain", b"rustich proxy")
}

/// Serves the continuous live stream: the kept segments after the next live
/// boundary, stitched together as one growing MPEG-TS response. mpv's HLS
/// demuxer waits for each segment to finish before opening the next, which
/// left the picture a segment or more behind the real stream; one continuous
/// response lets it follow Twitch's bytes as they arrive.
fn serve_live(stream: &mut TcpStream, shared: &Shared) -> std::io::Result<()> {
    let waited = Instant::now();
    let start_epoch = loop {
        let chosen = {
            let Ok(mut inner) = shared.inner.lock() else {
                return respond(stream, 500, "text/plain", b"proxy state lost");
            };
            let now = unix_now() + inner.clock_offset.unwrap_or(0.0);
            let latest = inner
                .live_timeline
                .iter()
                .filter(|(_, start, _)| *start <= now + 0.03)
                .map(|(_, start, _)| *start)
                .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let chosen = latest
                .filter(|start| now - start <= LIVE_BUFFER + 0.4)
                .or_else(|| {
                    inner
                        .live_timeline
                        .iter()
                        .filter(|(_, start, _)| *start >= now + 0.03)
                        .map(|(_, start, _)| *start)
                        .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                });
            if let Some(start) = chosen {
                inner.live_start = Some(start);
            }
            chosen
        };
        if let Some(start) = chosen {
            break start;
        }
        if waited.elapsed() >= PLAYLIST_WAIT {
            return respond(stream, 502, "text/plain", b"the live stream has no video yet");
        }
        thread::sleep(Duration::from_millis(50));
    };

    // Wait for the prefetcher to collect LIVE_BUFFER seconds of the first
    // segment before mpv starts reading. Waiting from the segment boundary is
    // not enough: Twitch does not start sending the segment until it has been
    // produced, so a fixed wait from the boundary can expire before any bytes
    // exist. Timing from the first byte means the buffer is really there.
    let starting_slot = {
        shared.inner.lock().ok().and_then(|inner| {
            inner
                .live_timeline
                .iter()
                .find(|(_, start, _)| (*start - start_epoch).abs() < 0.0005)
                .and_then(|(id, _, _)| inner.prefetch.get(id).cloned())
        })
    };
    if let Some(slot) = starting_slot {
        if let Ok(mut state) = slot.state.lock() {
            loop {
                if state.done || state.failed {
                    break;
                }
                let wait = match state.first_at {
                    Some(first) => {
                        let elapsed = first.elapsed();
                        let want = Duration::from_secs_f64(LIVE_BUFFER);
                        if elapsed >= want {
                            break;
                        }
                        want - elapsed
                    }
                    None => Duration::from_millis(100),
                };
                match slot.ready.wait_timeout(state, wait) {
                    Ok((next, _)) => state = next,
                    Err(_) => break,
                }
            }
        }
    }

    let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    stream.write_all(head.as_bytes())?;

    let mut current = start_epoch;
    loop {
        let entry = {
            let Ok(inner) = shared.inner.lock() else {
                return Ok(());
            };
            inner
                .live_timeline
                .iter()
                .find(|(_, start, _)| (*start - current).abs() < 0.0005)
                .and_then(|(id, _, _)| {
                    inner.segments.get(id).cloned().map(|url| {
                        (
                            url,
                            inner.headers.clone(),
                            inner.prefetch.get(id).cloned(),
                        )
                    })
                })
        };
        let Some((url, headers, slot)) = entry else {
            let next = {
                let Ok(inner) = shared.inner.lock() else {
                    return Ok(());
                };
                let next = inner
                    .live_timeline
                    .iter()
                    .filter(|(_, start, _)| *start > current + 0.0005)
                    .map(|(_, start, _)| *start)
                    .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                (next, inner.snapshot.error.is_some())
            };
            match next {
                (Some(start), _) => {
                    current = start;
                    continue;
                }
                (None, true) => return Ok(()),
                (None, false) => {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
            }
        };

        let started = Instant::now();
        let mut bytes = 0u64;
        let mut delivered = false;
        for attempt in 0..3 {
            if let Some(slot) = &slot {
                match copy_prefetched(stream, slot) {
                    Ok(Some(count)) => {
                        bytes = count;
                        delivered = true;
                        break;
                    }
                    Ok(None) => {}
                    Err(_) => return Ok(()),
                }
            }
            match write_upstream_body(stream, shared, &url, &headers) {
                Ok(count) => {
                    bytes = count;
                    delivered = true;
                    break;
                }
                Err(_) => {
                    if attempt < 2 {
                        thread::sleep(Duration::from_millis(250));
                    }
                }
            }
        }
        if !delivered {
            return Ok(());
        }
        if let Ok(mut inner) = shared.inner.lock() {
            inner.speed.push(bytes, started.elapsed());
        }

        loop {
            let next = {
                let Ok(inner) = shared.inner.lock() else {
                    return Ok(());
                };
                let next = inner
                    .live_timeline
                    .iter()
                    .filter(|(_, start, _)| *start > current + 0.0005)
                    .map(|(_, start, _)| *start)
                    .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                (next, inner.snapshot.error.is_some())
            };
            match next {
                (Some(start), _) => {
                    current = start;
                    break;
                }
                (None, true) => return Ok(()),
                (None, false) => thread::sleep(Duration::from_millis(50)),
            }
        }
    }
}

/// Copies a prefetched segment's bytes to the live response without consuming
/// the slot, so a reconnect can read the same segment if it arrives late.
fn copy_prefetched(stream: &mut TcpStream, slot: &Prefetch) -> Result<Option<u64>, String> {
    let mut state = slot
        .state
        .lock()
        .map_err(|_| "prefetch state lost".to_string())?;
    while state.data.is_empty() && !state.done {
        state = slot
            .ready
            .wait(state)
            .map_err(|_| "prefetch state lost".to_string())?;
    }
    if state.data.is_empty() || state.failed {
        return Ok(None);
    }
    let mut sent = 0usize;
    loop {
        let end = state.data.len();
        if sent < end {
            let chunk = state.data[sent..end].to_vec();
            sent = end;
            drop(state);
            stream
                .write_all(&chunk)
                .map_err(|err| err.to_string())?;
            state = slot
                .state
                .lock()
                .map_err(|_| "prefetch state lost".to_string())?;
            continue;
        }
        if state.done {
            break;
        }
        state = slot
            .ready
            .wait(state)
            .map_err(|_| "prefetch state lost".to_string())?;
    }
    Ok(Some(sent as u64))
}

/// Writes one upstream segment straight into the live response, retrying only
/// before the first bytes so a failed request does not split the stream.
fn write_upstream_body(
    stream: &mut TcpStream,
    shared: &Shared,
    url: &str,
    headers: &[(String, String)],
) -> Result<u64, String> {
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
                let mut reader = response.into_reader();
                let mut buf = [0u8; 64 * 1024];
                let first = match reader.read(&mut buf) {
                    Ok(n) => n,
                    Err(err) => {
                        problem = err.to_string();
                        continue;
                    }
                };
                let mut total = 0u64;
                if first > 0 {
                    stream
                        .write_all(&buf[..first])
                        .map_err(|err| err.to_string())?;
                    total += first as u64;
                }
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            stream
                                .write_all(&buf[..n])
                                .map_err(|err| err.to_string())?;
                            total += n as u64;
                        }
                        Err(_) => break,
                    }
                }
                let _ = stream.flush();
                return Ok(total);
            }
            Err(err) => problem = describe(err),
        }
    }
    Err(problem)
}

/// One segment, streamed to mpv as it arrives from Twitch.
///
/// Twitch serves a prefetch segment progressively while it is being encoded.
/// Waiting for the whole segment before answering used to add up to two seconds
/// to live playback, and made a jump to the live edge land on a part of the
/// stream that did not exist yet. Only the first bytes are waited for before
/// the response starts, so an upstream that rejects the request can still be
/// retried; once bytes are on the wire, an upstream failure ends this response.
fn stream_segment(
    stream: &mut TcpStream,
    shared: &Shared,
    url: &str,
    headers: &[(String, String)],
    content_type: &str,
) -> Result<u64, String> {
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
                let mut reader = response.into_reader();
                let mut buf = [0u8; 64 * 1024];
                let first = match reader.read(&mut buf) {
                    Ok(n) => n,
                    Err(err) => {
                        problem = err.to_string();
                        continue;
                    }
                };

                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
                );
                stream
                    .write_all(head.as_bytes())
                    .map_err(|err| err.to_string())?;
                let mut total = 0u64;
                if first > 0 {
                    stream
                        .write_all(&buf[..first])
                        .map_err(|err| err.to_string())?;
                    total += first as u64;
                }
                loop {
                    let read = match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    stream
                        .write_all(&buf[..read])
                        .map_err(|err| err.to_string())?;
                    total += read as u64;
                }
                let _ = stream.flush();
                return Ok(total);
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
    use std::net::TcpListener;

    #[test]
    fn segments_stream_before_upstream_finishes() {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let upstream_thread = thread::spawn(move || {
            let (mut conn, _) = upstream.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = conn.read(&mut buf);
            conn.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap();
            conn.write_all(b"5\r\nhello\r\n").unwrap();
            conn.flush().unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            conn.write_all(b"6\r\n world\r\n0\r\n\r\n").unwrap();
            conn.flush().unwrap();
        });

        let sink = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut response = TcpStream::connect(sink.local_addr().unwrap()).unwrap();
        let (mut client, _) = sink.accept().unwrap();
        let reader = thread::spawn(move || {
            let mut raw = Vec::new();
            let mut buf = [0u8; 256];
            let mut released = false;
            loop {
                let n = client.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if !released {
                    if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        if raw.len() >= at + 4 + 5 {
                            release_tx.send(()).unwrap();
                            released = true;
                        }
                    }
                }
            }
            raw
        });

        let shared = Shared {
            inner: Mutex::new(Inner {
                port: 0,
                playlist_url: "https://example.com/live.m3u8".into(),
                headers: Vec::new(),
                strip_ads: true,
                playlist: String::new(),
                playlist_ids: Arc::default(),
                served_ids: Arc::default(),
                previous_served_ids: Arc::default(),
                ids: HashMap::new(),
                segments: HashMap::new(),
                timeline: HashMap::new(),
                live_timeline: Vec::new(),
                live_start: None,
                clock_offset: None,
                anchor: None,
                prefetch: HashMap::new(),
                next_id: 0,
                speed: Speed::default(),
                snapshot: Snapshot::default(),
            }),
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(5))
                .build(),
        };
        let url = format!("http://127.0.0.1:{upstream_port}/seg.ts");
        let bytes = stream_segment(
            &mut response,
            &shared,
            &url,
            &[],
            "video/mp2t",
        )
        .unwrap();
        drop(response);

        let raw = reader.join().unwrap();
        upstream_thread.join().unwrap();
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let head = String::from_utf8_lossy(&raw[..split]);
        assert!(head.starts_with("HTTP/1.1 200 OK"));
        assert!(head.contains("Connection: close"));
        assert!(!head.contains("Content-Length"));
        assert_eq!(&raw[split..], b"hello world");
        assert_eq!(bytes, 11);
    }

    #[test]
    fn vod_playlist_keeps_init_and_all_segments_addressable() {
        let mut inner = Inner {
            port: 1234,
            playlist_url: "https://example.com/vod/index-dvr.m3u8".into(),
            headers: Vec::new(),
            strip_ads: true,
            playlist: String::new(),
            playlist_ids: Arc::default(),
            served_ids: Arc::default(),
            previous_served_ids: Arc::default(),
            ids: HashMap::new(),
            segments: HashMap::new(),
            timeline: HashMap::new(),
            live_timeline: Vec::new(),
            live_start: None,
            clock_offset: None,
            anchor: None,
            prefetch: HashMap::new(),
            next_id: 0,
            speed: Speed::default(),
            snapshot: Snapshot::default(),
        };
        let mut body = String::from(
            "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:10\n\
             #EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI=\"init-0.mp4\"\n",
        );
        for i in 0..300 {
            writeln!(body, "#EXTINF:10.000,\n{i}.mp4").unwrap();
        }
        body.push_str("#EXT-X-ENDLIST\n");
        apply(&mut inner, &body);

        let playlist = inner.playlist_for_client();
        assert!(playlist.contains("http://127.0.0.1:1234/seg/0"));
        assert!(playlist.contains("http://127.0.0.1:1234/seg/1"));
        assert!(playlist.contains("http://127.0.0.1:1234/seg/300"));
        assert!(playlist.ends_with("#EXT-X-ENDLIST\n"));
        assert!(inner
            .segments
            .values()
            .any(|url| url == "https://example.com/vod/init-0.mp4"));
        assert!(inner
            .segments
            .values()
            .any(|url| url == "https://example.com/vod/0.mp4"));
        assert!(inner
            .segments
            .values()
            .any(|url| url == "https://example.com/vod/299.mp4"));
    }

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
            timeline: HashMap::new(),
            live_timeline: Vec::new(),
            live_start: None,
            clock_offset: None,
            anchor: None,
            prefetch: HashMap::new(),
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
