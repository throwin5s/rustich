use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

use std::path::PathBuf;

use crate::account::{self, Account, Channel};
use crate::auto::Auto;
use crate::awake::KeepAwake;
use crate::chat::Chat;
use crate::chatterino;
use crate::config::Config;
use crate::icons::{self, Icon};
use crate::mpv::Player;
use crate::proxy::{Proxy, Snapshot};
use crate::stats::{self, Stats};
use crate::sync;
use crate::theme;
use crate::toast;
use crate::twitch::{self, Quality, Variant, Vod};
use crate::update::{self, Release};
use crate::util::normalize_channel;
use crate::wifi;

const HEADERS: [(&str, &str); 2] = [
    ("Referer", "https://player.twitch.tv/"),
    ("Origin", "https://player.twitch.tv"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Watch,
    Stats,
    Settings,
}

/// What the home screen's open field is looking for: a live channel, or a
/// channel's past broadcasts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenTab {
    Live,
    Vods,
}

/// Which column is open on the right of the picture: the chat, the watch time,
/// the settings, or nothing. They share one column, so no two of them can land
/// on each other or on a tile.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Panel {
    #[default]
    None,
    Chat,
    Stats,
    Settings,
}

enum Action {
    /// A channel as its own tab.
    Open(String),
    /// A past broadcast as its own tab.
    OpenVod(String, Vod),
    /// Ask Twitch for a channel's past broadcasts.
    LoadVods(String),
    /// Jump to a place in a past broadcast, in seconds.
    Seek(f64),
    /// The grid, as one tab.
    OpenGrid(Vec<String>),
    Activate(usize),
    Home,
    CloseTab(usize),
    /// Start a tab that has no players left.
    Start(usize),
    /// The strip's plus.
    Add,
    /// Stop the tab that is showing, keeping its place in the strip.
    Stop,
    /// Jump the picture to the live edge.
    GoLive,
    TogglePause,
    ToggleMute,
    Fullscreen(bool),
    SwitchVariant(usize),
    /// The next (or previous) tab, for Ctrl+Tab.
    Next(bool),
    Panel(Panel),
    /// The chat setting was switched to or away from Chatterino.
    Chatterino,
    TogglePip,
    Volume(f32),
    Quality(Quality),
    BlockAds(bool),
    CheckUpdates,
    DownloadUpdate,
    OpenRelease,
    PreviewToast(Option<String>),
    PreviewSound,
    ClearToasts,
    RefreshLive,
    ResetStats,
    ForgetEverything,
    Forget(String),
    ToggleFavorite(String),
    /// One more channel in the grid that is showing.
    AddTile(String),
    /// Give one tile of a grid the sound, the chat and the controls.
    Focus(usize),
    RemoveTile(usize),
    ReloadTile(usize),
}

/// The size of the picture-in-picture window, 16:9.
const PIP_SIZE: egui::Vec2 = egui::vec2(420.0, 236.0);
/// The smallest the window goes while it is in picture-in-picture; without
/// lowering this, Windows clamps the window back to the normal minimum size.
const PIP_MIN: egui::Vec2 = egui::vec2(240.0, 140.0);
/// The smallest size of a normal window, restored when leaving.
const WINDOW_MIN: egui::Vec2 = egui::vec2(560.0, 420.0);
/// The chat column's width, when there is room for it.
const CHAT_WIDTH: f32 = 320.0;
/// The right column's width for the watch time and the settings, which need a
/// little more than the chat does.
const PANEL_WIDTH: f32 = 380.0;
/// The tab strip's height: the traffic lights on macOS sit in its first 32
/// points, and every control in it is 28 high with 2 points above and below.
const TAB_HEIGHT: f32 = 32.0;
/// The height of a control in the tab strip.
const STRIP_CONTROL: f32 = 28.0;
/// Where the three window buttons end on macOS, where the title bar is
/// transparent and they float over the top-left of the content: the strip
/// starts its controls after them rather than underneath them. They end at 69
/// points on a standard window; the strip's own 8-point margin brings the
/// first control to 78.
#[cfg(target_os = "macos")]
const WINDOW_BUTTONS: i8 = 70;
#[cfg(not(target_os = "macos"))]
const WINDOW_BUTTONS: i8 = 0;
/// How far from the top edge the pointer has to be for the strip to come back.
const STRIP_REACH: f32 = 56.0;
/// How far the strip slides in from above, in points.
const STRIP_SLIDE: f32 = 52.0;
/// How long the strip stays down after a tab is picked, so picking one says
/// where you are even when the pointer is nowhere near the top.
const STRIP_HOLD: Duration = Duration::from_millis(1200);
/// How long a message stays under the strip.
const MESSAGE_FOR: Duration = Duration::from_secs(8);
/// How long the controls stay up after the last pointer move.
const CHROME_IDLE: Duration = Duration::from_secs(3);
/// How long after a painted picture the next one is asked for: just over a
/// sixtieth of a second, which is the most a stream has. Asking the window
/// manager for a repaint right away instead paints as fast as the display
/// goes — twice that on a 120 Hz screen — which is twice the UI work and
/// twice the picture drawn for frames that are not there. The swap waits for
/// the display to refresh, so asking a little after the second refresh on a
/// 120 Hz screen keeps every picture on the same beat.
const VIDEO_FRAME: Duration = Duration::from_millis(17);
/// How long they take to fade, in seconds.
const CHROME_FADE: f32 = 0.18;
/// How long a tab switch takes to fade its picture in, in seconds.
const SWITCH_FADE: f32 = 0.16;
/// How far behind the real stream's clock the continuous live stream sits on
/// purpose: Twitch's delivery lead, the proxy's small play-ahead buffer, and
/// mpv's own input delay.
const LIVE_LATENCY: f64 = 0.7;
/// How far past that a picture may fall before *Go live* counts it as behind.
const LIVE_GAP: f64 = 0.5;
/// How far a playing live stream may drift behind before it reconnects to the
/// live edge without waiting for *Go live*.
const LIVE_DRIFT: f64 = 1.0;

/// What to do to bring a live tile back to the real stream.
enum LiveCue {
    AtEdge,
    Reopen,
}

/// Where a live tile stands against the real stream. The proxy streams the
/// live segments continuously from the wall-clock boundary and knows where
/// mpv's timeline started, so a long pause or a stall cannot hide from this.
fn live_cue(tile: &Tile, slack: f64) -> Option<LiveCue> {
    let position = tile.player.number("time-pos")?;
    let wall_pos = tile.proxy.live_target()?;
    let ideal = (wall_pos - LIVE_LATENCY).max(0.0);
    if ideal - position <= slack {
        Some(LiveCue::AtEdge)
    } else {
        Some(LiveCue::Reopen)
    }
}

/// The window geometry to put back when leaving fullscreen or picture-in-picture.
#[derive(Clone, Copy)]
struct WindowState {
    size: Option<egui::Vec2>,
    position: Option<egui::Pos2>,
    maximized: bool,
}

/// The primary monitor's size in egui points, from Win32. A secondary
/// monitor can be larger than the window's offset, so the current monitor's
/// size cannot say whether the window is on the primary one.
#[cfg(windows)]
fn primary_monitor_points(scale: f32) -> Option<egui::Vec2> {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn MonitorFromPoint(point: Point, flags: u32) -> *mut std::ffi::c_void;
        fn GetMonitorInfoW(monitor: *mut std::ffi::c_void, info: *mut MonitorInfo) -> i32;
    }

    const MONITOR_DEFAULTTOPRIMARY: u32 = 1;
    let monitor = unsafe { MonitorFromPoint(Point { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if monitor.is_null() {
        return None;
    }

    let empty = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut info = MonitorInfo {
        size: std::mem::size_of::<MonitorInfo>() as u32,
        monitor: empty,
        work: Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        flags: 0,
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }

    let width = (info.monitor.right - info.monitor.left) as f32;
    let height = (info.monitor.bottom - info.monitor.top) as f32;
    let scale = scale.max(0.1);
    Some(egui::vec2(width / scale, height / scale))
}

/// How many channels a grid holds: each one is a decoder of its own.
const MAX_TILES: usize = 4;
/// How many of the channels watched last get a small preview at the top of
/// the home screen.
const MAX_PREVIEWS: usize = 3;
/// How often a preview takes a new picture from mpv. A thumbnail does not
/// need sixty a second, and the window paints far more often than that while
/// scrolling or moving the pointer: the preview copies the picture it already
/// has on those passes, which is what keeps scrolling smooth.
const PREVIEW_FRAME: Duration = Duration::from_millis(50);
/// How many players are kept alive at once across every tab. A tab that falls
/// out of that budget keeps its place in the strip and starts again when it is
/// picked, so ten open tabs are not ten decoders.
const MAX_WARM: usize = 4;
/// How many channels' chats are kept, so coming back to one does not rejoin IRC
/// and fetch its emotes again.
const MAX_CHATS: usize = 3;

struct Tile {
    channel: String,
    variants: Vec<Variant>,
    index: usize,
    callback: Arc<egui_glow::CallbackFn>,
    url: String,
    proxy: Proxy,
    player: Player,
    /// True when this tile plays a past broadcast instead of the live channel.
    vod: bool,
    /// How long the past broadcast is, in seconds.
    duration: f64,
    /// A place to jump to once a reopened broadcast has loaded again.
    pending_seek: Option<f64>,
    loaded: bool,
    /// When the player was opened, so Auto can tell the first buffer fill from
    /// a link that cannot keep up.
    started: Instant,
    paused: bool,
    buffering: bool,
    /// mpv has run out of data and is waiting on the network, which is what
    /// Auto steps down by. It is not the same as `buffering`, which also holds
    /// the idle core of a paused picture.
    stalled: bool,
    /// The stream is over: an offline channel, or a broadcast that ended.
    ended: bool,
    position: Option<f64>,
    /// Whether this tile's player has an audio track at all.
    audio: bool,
    /// A variant the user picked by hand, which later reloads keep.
    pinned: Option<usize>,
    /// When the player last jumped to the live edge on its own.
    live_seek_at: Option<Instant>,
}

impl Tile {
    fn open(
        channel: String,
        variants: Vec<Variant>,
        index: usize,
        block_ads: bool,
    ) -> Result<Tile, String> {
        Self::open_with(channel, variants, index, block_ads, false, 0.0)
    }

    fn open_vod(
        channel: String,
        variants: Vec<Variant>,
        index: usize,
        block_ads: bool,
        duration: f64,
    ) -> Result<Tile, String> {
        Self::open_with(channel, variants, index, block_ads, true, duration)
    }

    fn open_with(
        channel: String,
        variants: Vec<Variant>,
        index: usize,
        block_ads: bool,
        vod: bool,
        duration: f64,
    ) -> Result<Tile, String> {
        let Some(variant) = variants.get(index).cloned() else {
            return Err(format!("{channel} has no playable stream"));
        };

        let headers = HEADERS
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let proxy = if vod {
            Proxy::start_vod(variant.url.clone(), headers, block_ads)?
        } else {
            Proxy::start(variant.url.clone(), headers, block_ads)?
        };
        let player = Player::new(!vod)?;
        if vod {
            // Keep the last frame so the seek bar can go back to the start.
            player.set_property("keep-open", "yes");
        }
        let url = if vod { proxy.url() } else { proxy.live_url() };
        let callback = player.render_callback();

        Ok(Tile {
            channel,
            variants,
            index,
            callback,
            url,
            proxy,
            player,
            vod,
            duration,
            pending_seek: None,
            loaded: false,
            started: Instant::now(),
            paused: false,
            buffering: true,
            stalled: false,
            ended: false,
            position: None,
            // mpv starts with its audio track on; the first `set_audio` is what
            // turns it off for the tiles out of focus.
            audio: true,
            pinned: None,
            live_seek_at: None,
        })
    }

    /// Audio is a decoder of its own in every instance, and a grid is watched
    /// with one pair of ears: only the tile in focus has a track at all, and the
    /// others leave theirs undecoded (`aid=no`) instead of decoding four
    /// streams to play one.
    fn set_audio(&mut self, on: bool, volume: f32, muted: bool) {
        if self.audio != on {
            self.audio = on;
            self.player
                .set_property("aid", if on { "auto" } else { "no" });
        }
        self.player.set_volume(volume as f64);
        self.player.set_mute(muted || !on);
    }

    /// What the tile has to say about itself: why it is not showing a picture,
    /// or nothing while it plays.
    fn status(&self) -> Option<(&'static str, egui::Color32)> {
        if self.ended {
            return Some(("stream ended", theme::DANGER));
        }
        if self.buffering {
            return Some(("buffering…", theme::MUTED));
        }
        if self.paused {
            return Some(("paused", theme::MUTED));
        }
        None
    }
}

/// One of the small previews at the top of the home screen: a channel
/// watched lately, playing muted at no more than 720p, since the picture is
/// a thumbnail and 1080p would be decoded to be scaled down.
struct Preview {
    channel: String,
    /// Its player, once the stream was found.
    tile: Option<Tile>,
    /// Why there is nothing to show: the channel is offline, or the stream
    /// could not be opened.
    note: Option<String>,
}

enum Reopen {
    Default,
    Keep,
    Auto(usize),
    Pin(usize),
}

impl Reopen {
    fn variant(
        &self,
        quality: Quality,
        variants: &[Variant],
        pinned: Option<usize>,
        current: usize,
    ) -> Option<usize> {
        match *self {
            Self::Default => pinned.or_else(|| quality.pick(variants)),
            Self::Keep => Some(current),
            Self::Auto(index) | Self::Pin(index) => Some(index),
        }
    }
}

type StreamLookup = Receiver<(String, Result<Vec<Variant>, String>)>;
type VodLookup = Receiver<Result<Vec<Variant>, String>>;

/// A warm tab has players. A cold tab keeps its place in the strip.
struct Tab {
    grid: bool,
    /// The past broadcast this tab plays, if it is not a live channel.
    vod: Option<Vod>,
    /// The channels it plays.
    channels: Vec<String>,
    tiles: Vec<Tile>,
    /// Which tile has the sound in a grid.
    focus: usize,
    /// The channels still to be looked up.
    queue: VecDeque<String>,
    /// The channel being looked up now.
    pending: Option<String>,
    /// When the tab was last picked, for the warm budget.
    used: Instant,
    /// What Auto quality knows about this tab's picture.
    auto: Auto,
    /// Why it has nothing to show.
    error: Option<String>,
}

impl Tab {
    fn channel(channel: String) -> Tab {
        Tab {
            grid: false,
            vod: None,
            channels: vec![channel],
            tiles: Vec::new(),
            focus: 0,
            queue: VecDeque::new(),
            pending: None,
            used: Instant::now(),
            auto: Auto::new(),
            error: None,
        }
    }

    fn grid(channels: Vec<String>) -> Tab {
        Tab {
            grid: true,
            vod: None,
            channels,
            tiles: Vec::new(),
            focus: 0,
            queue: VecDeque::new(),
            pending: None,
            used: Instant::now(),
            auto: Auto::new(),
            error: None,
        }
    }

    /// What the strip calls it.
    fn title(&self) -> String {
        if self.grid {
            format!("{} channels", self.channels.len())
        } else if self.vod.is_some() {
            format!(
                "{} · VOD",
                self.channels.first().cloned().unwrap_or_default()
            )
        } else {
            self.channels.first().cloned().unwrap_or_default()
        }
    }

    /// The channel with the sound and the chat.
    fn focused(&self) -> Option<&str> {
        match self.tiles.get(self.focus) {
            Some(tile) => Some(tile.channel.as_str()),
            _ => self.channels.first().map(String::as_str),
        }
    }

    fn warm(&self) -> bool {
        !self.tiles.is_empty()
    }

    fn loading(&self) -> bool {
        self.pending.is_some() || !self.queue.is_empty()
    }

    /// The dot in the strip: playing, loading, stopped, or wrong.
    fn state(&self) -> egui::Color32 {
        if self.error.is_some() {
            return theme::DANGER;
        }
        if self.loading() {
            return theme::WARN;
        }
        match self.tiles.get(self.focus) {
            Some(tile) if tile.ended => theme::DANGER,
            Some(tile) if tile.buffering => theme::WARN,
            Some(tile) if tile.vod => theme::ACCENT_LIGHT,
            Some(_) => theme::LIVE,
            None => theme::FAINT,
        }
    }
}

enum LoginUpdate {
    Code { code: String, url: String },
    Finished(Result<Account, String>),
}

/// A message on its way to Twitch: the channel it is for, what it says and
/// the answer when it arrives.
struct Pending {
    channel: String,
    text: String,
    rx: Receiver<Result<(), String>>,
}

#[derive(Default)]
struct TwitchUi {
    account: Option<Account>,
    login: Option<Receiver<LoginUpdate>>,
    login_cancel: Option<mpsc::Sender<()>>,
    activation: Option<(String, String)>,
    login_error: Option<String>,
    client_id_input: String,
    favorite_input: String,
    channels: Vec<Channel>,
    channels_rx: Option<Receiver<Result<Vec<Channel>, String>>>,
    channels_error: Option<String>,
    /// When the sign-in code was last copied, for the brief "Copied" note.
    copied_at: Option<Instant>,
    /// What each channel's live status was on the last check, and whether a
    /// check has finished yet: the first one only sets the baseline, so
    /// signing in does not announce everyone who was already live.
    live_states: HashMap<String, bool>,
    live_baseline: bool,
    refresh_at: Option<Instant>,
    drafts: HashMap<String, String>,
    send: Option<Pending>,
    send_error: Option<(String, String)>,
}

impl TwitchUi {
    /// Picks up sign-in, follow checks and chat posts. Returns the channels
    /// that were offline on the last check and have just gone live.
    fn tick(&mut self, ctx: &egui::Context, favorites: &[String]) -> Vec<String> {
        let mut went_live = Vec::new();
        if let Some(rx) = &self.login {
            match rx.try_recv() {
                Ok(LoginUpdate::Code { code, url }) => self.activation = Some((code, url)),
                Ok(LoginUpdate::Finished(result)) => {
                    self.login = None;
                    self.login_cancel = None;
                    self.activation = None;
                    match result {
                        Ok(account) => self.account = Some(account),
                        Err(err) => self.login_error = Some(err),
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.login = None;
                    self.login_cancel = None;
                    self.activation = None;
                    self.login_error = Some("Twitch sign-in stopped. Try again.".into());
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.channels_rx {
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err("The channel check stopped.".into())),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.channels_rx = None;
                match result {
                    Ok(channels) => {
                        if self.live_baseline {
                            went_live = account::went_live(&self.live_states, &channels);
                        }
                        self.live_baseline = true;
                        self.live_states = channels
                            .iter()
                            .filter_map(|channel| {
                                channel.live.map(|live| (channel.login.clone(), live))
                            })
                            .collect();
                        self.channels = channels;
                        self.channels_error = None;
                    }
                    Err(err) if err == account::SIGN_IN_AGAIN => self.session_ended(err),
                    Err(err) => self.channels_error = Some(err),
                }
            }
        }
        if let Some(account) = &self.account {
            let now = Instant::now();
            if self.channels_rx.is_none() && self.refresh_at.is_none_or(|at| now >= at) {
                self.refresh_at = Some(now + Duration::from_secs(60));
                let account = account.clone();
                let favorites = favorites.to_vec();
                let (tx, rx) = mpsc::channel();
                self.channels_rx = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(account.channels(&favorites));
                });
            }
        }

        if let Some(pending) = &self.send {
            let result = match pending.rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err(
                    "Could not confirm that Twitch posted your message.".into(),
                )),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                let channel = pending.channel.clone();
                let text = pending.text.clone();
                self.send = None;
                match result {
                    Ok(()) => {}
                    Err(err) if err == account::SIGN_IN_AGAIN => {
                        let draft = self.drafts.entry(channel).or_default();
                        if draft.trim().is_empty() {
                            *draft = text;
                        }
                        self.session_ended(err);
                    }
                    Err(err) => {
                        // Put the message back unless something has been
                        // typed into the box since it went; if something has,
                        // keep both the new draft and the line that failed in
                        // the error so neither is lost.
                        let draft = self.drafts.entry(channel.clone()).or_default();
                        if draft.trim().is_empty() {
                            *draft = text;
                            self.send_error = Some((channel, err));
                        } else {
                            self.send_error = Some((channel, format!("{err} (not sent: {text})")));
                        }
                    }
                }
            }
        }

        if self.login.is_some() || self.channels_rx.is_some() || self.send.is_some() {
            ctx.request_repaint_after(Duration::from_millis(125));
        } else if let Some(at) = self.refresh_at {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
        went_live
    }

    fn session_ended(&mut self, message: String) {
        self.account = None;
        self.channels.clear();
        self.channels_rx = None;
        self.channels_error = None;
        self.live_states.clear();
        self.live_baseline = false;
        self.refresh_at = None;
        self.copied_at = None;
        self.login_error = Some(message);
    }

    fn account_controls(&mut self, ui: &mut egui::Ui, show_setup: bool) {
        let ctx = ui.ctx().clone();
        if let Some(account) = &self.account {
            let sign_out = ui
                .horizontal_wrapped(|ui| {
                    ui.label(format!("Signed in as {}", account.login));
                    ui.add_enabled(self.send.is_none(), egui::Button::new("Sign out"))
                        .on_disabled_hover_text("Wait for your message to finish sending")
                        .clicked()
                })
                .inner;
            if sign_out {
                *self = Self {
                    client_id_input: std::mem::take(&mut self.client_id_input),
                    favorite_input: std::mem::take(&mut self.favorite_input),
                    drafts: std::mem::take(&mut self.drafts),
                    ..Self::default()
                };
            }
        } else if self.login.is_some() {
            if let Some((code, url)) = self.activation.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.hyperlink_to("Open Twitch to sign in", url.as_str());
                    ui.label(format!("Code: {code}"));
                    if ui.small_button("Copy").clicked() {
                        ctx.copy_text(code.clone());
                        self.copied_at = Some(Instant::now());
                    }
                    if let Some(at) = self.copied_at {
                        if at.elapsed() < Duration::from_secs(2) {
                            ui.label(egui::RichText::new("Copied").small().color(theme::LIVE));
                            ctx.request_repaint_after(Duration::from_secs(2) - at.elapsed());
                        } else {
                            self.copied_at = None;
                        }
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Getting a sign-in code…");
                });
            }
            if ui.small_button("Cancel").clicked() {
                self.login = None;
                self.login_cancel = None;
                self.activation = None;
                self.copied_at = None;
            }
        } else {
            let client_id = account::client_id();
            if client_id.is_none() {
                egui::CollapsingHeader::new("Set up Twitch sign-in")
                    .default_open(show_setup)
                    .show(ui, |ui| {
                        ui.label(
                        "This build needs a public Twitch app Client ID. Do not enter a secret.",
                    );
                        ui.hyperlink_to(
                            "Twitch Developer Console",
                            "https://dev.twitch.tv/console/apps",
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.client_id_input)
                                .hint_text("Public Twitch app Client ID"),
                        );
                    });
            }
            let id = client_id.as_deref().unwrap_or(self.client_id_input.trim());
            let ready = !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric());
            if ui
                .add_enabled(ready, egui::Button::new("Sign in with Twitch"))
                .on_disabled_hover_text("Enter your public Twitch app Client ID first")
                .clicked()
            {
                let id = id.to_owned();
                let (tx, rx) = mpsc::channel();
                let (proof, cancelled) = mpsc::channel::<()>();
                self.login = Some(rx);
                self.login_cancel = Some(proof);
                self.login_error = None;
                std::thread::spawn(move || {
                    let result = account::begin(&id).and_then(|device| {
                        tx.send(LoginUpdate::Code {
                            code: device.code.clone(),
                            url: device.url.clone(),
                        })
                        .map_err(|_| "Twitch sign-in cancelled.".to_owned())?;
                        account::finish(&id, device, || {
                            cancelled.try_recv() != Err(TryRecvError::Empty)
                        })
                    });
                    let _ = tx.send(LoginUpdate::Finished(result));
                });
                ctx.request_repaint();
            }
        }
        if let Some(err) = &self.login_error {
            ui.colored_label(theme::WARN, err);
        }
    }

    fn compose(&mut self, ui: &mut egui::Ui, channel: &str) {
        let Some(account) = self.account.clone() else {
            ui.hyperlink_to("Open official Twitch chat ↗", format!("https://www.twitch.tv/popout/{channel}/chat"))
                .on_hover_text("Uses your browser's Twitch login and 7TV extension");
            self.account_controls(ui, false);
            return;
        };
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("Chatting as {}", account.login))
                            .small()
                            .color(theme::MUTED),
                    )
                    .truncate(),
                );
            },
            |ui| {
                ui.hyperlink_to(
                    egui::RichText::new("Popout ↗").small(),
                    format!("https://www.twitch.tv/popout/{channel}/chat"),
                );
            },
        );
        let pending = self.send.as_ref().map(|pending| pending.channel.clone());
        let sending = pending.as_deref() == Some(channel);
        let busy = pending.is_some();
        let draft = self.drafts.entry(channel.to_owned()).or_default();
        let mut submit = false;
        let mut edited = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ready = !busy && !draft.trim().is_empty();
            let clicked = ui
                .add_enabled(ready, theme::primary("Send"))
                .on_disabled_hover_text(if busy {
                    "A message is still on its way to Twitch"
                } else {
                    "Type a message first"
                })
                .clicked();
            let edit = ui.add(
                egui::TextEdit::singleline(draft)
                    .id_salt(("twitch-chat-draft", channel))
                    .hint_text("Send a message")
                    .char_limit(500)
                    .desired_width(f32::INFINITY),
            );
            edited = edit.changed();
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let send = clicked || (ready && enter);
            if send {
                edit.request_focus();
            }
            submit = send;
        });
        if submit {
            // The box empties as the message goes; the draft is kept for the
            // channel and put back if Twitch turns the line down.
            let text = std::mem::take(draft);
            let name = channel.to_owned();
            let (tx, rx) = mpsc::channel();
            self.send = Some(Pending {
                channel: name.clone(),
                text: text.clone(),
                rx,
            });
            self.send_error = None;
            std::thread::spawn(move || {
                let _ = tx.send(account.send(&name, &text));
            });
            ui.ctx().request_repaint();
        }
        if edited {
            self.send_error = None;
        }
        if sending {
            ui.label(egui::RichText::new("Sending…").small().color(theme::MUTED));
        } else if let Some(other) = pending {
            ui.label(
                egui::RichText::new(format!("Sending in #{other}…"))
                    .small()
                    .color(theme::MUTED),
            );
        }
        if let Some((_, err)) = self.send_error.as_ref().filter(|(name, _)| name == channel) {
            ui.colored_label(theme::WARN, err);
        }
    }
}

/// The home screen's past broadcast browser: a channel, its videos, and the
/// lookup in flight.
#[derive(Default)]
struct VodUi {
    channel_input: String,
    loading: Option<String>,
    rx: Option<Receiver<Result<Vec<Vod>, String>>>,
    channel: Option<String>,
    vods: Vec<Vod>,
    error: Option<String>,
}

/// The sync worker and what the Settings panel says about it.
#[derive(Default)]
struct SyncState {
    worker: Option<sync::Worker>,
    /// The folder and device the worker was started for.
    folder: String,
    device: String,
    busy: bool,
    /// When the next sync is due, even if nothing changed here.
    due: Option<Instant>,
    /// The shared settings, favorites and recents as they were last sent, so
    /// a change is sent at once instead of at the next turn of the interval.
    prompt: String,
    error: Option<String>,
    ok_at: Option<Instant>,
}

/// Wi-Fi sync: the paired device (or the one showing a pairing code) and the
/// background pairing attempt, if any.
#[derive(Default)]
struct WifiState {
    node: Option<wifi::Node>,
    error: Option<String>,
    pair_rx: Option<Receiver<Result<wifi::Paired, String>>>,
    /// What is typed into the code field.
    link_code: String,
    /// The shared settings, favorites and recents as they were last sent.
    prompt: String,
    confirm_leave: bool,
}

pub struct App {
    config: Config,
    twitch_ui: TwitchUi,
    toasts: toast::Toasts,
    /// The field under the tab strip, and on the home screen.
    channel_input: String,
    /// Whether the home screen's open card is watching live or browsing VODs.
    open_tab: OpenTab,
    /// What is typed into the grid card's field.
    multi_input: String,
    /// The channel name typed into the debug menu's test alert.
    debug_channel: String,
    /// The open tabs, and which one is showing; none is the home screen.
    tabs: Vec<Tab>,
    active: Option<usize>,
    /// One lookup at a time, and the tab it belongs to.
    resolving: Option<(usize, StreamLookup)>,
    /// One past broadcast lookup at a time, and the tab it belongs to.
    vod_resolving: Option<(usize, VodLookup)>,
    vod_ui: VodUi,
    /// Where the pointer is dragging the seek bar of a past broadcast.
    seek_drag: Option<f64>,
    /// The previews at the top of the home screen, and the recents they were
    /// started for: the row is built again only when those change.
    previews: Vec<Preview>,
    previews_rx: Option<StreamLookup>,
    previews_for: Vec<String>,
    /// The chats, the most recently used first.
    chats: Vec<Chat>,
    chatterino: chatterino::Sessions,
    /// The strip's plus, and what is typed into it.
    add_open: bool,
    focus_add: bool,
    add_input: String,
    /// The line under the strip: the last thing that happened.
    message: Option<String>,
    message_at: Instant,
    fullscreen: bool,
    pip: bool,
    window_before_pip: Option<(egui::Vec2, Option<egui::Pos2>, bool)>,
    /// The size, place and maximized state the window had before fullscreen.
    window_before_full: Option<WindowState>,
    dirty: bool,
    last_save: Instant,
    autoplay: Option<String>,
    debug: bool,
    frames: u64,
    poll_at: Instant,
    last_painted: u64,
    view: View,
    panel: Panel,
    stats_range: stats::Range,
    stats: Stats,
    sync: SyncState,
    /// Channels removed from recents since the last sync, sent as tombstones.
    sync_forgotten: Vec<String>,
    wifi: WifiState,
    awake: KeepAwake,
    watch_at: Instant,
    update_rx: Option<Receiver<Result<Release, String>>>,
    download_rx: Option<Receiver<Result<PathBuf, String>>>,
    download_progress: Arc<AtomicU64>,
    download_total: u64,
    release: Option<Release>,
    update_status: String,
    /// How visible the controls are, 0 to 1.
    chrome: f32,
    /// When the pointer last moved, which is what fades them.
    pointer_at: Instant,
    pointer_seen: Option<egui::Pos2>,
    /// Where the control bar was drawn last frame, 0 to 1 per axis.
    bar_rect: Option<egui::Rect>,
    /// The second press of "Reset all", which deletes what it says it will.
    confirm_reset: bool,
    /// The second press of "Clear" under the grid's list.
    confirm_clear: bool,
    confirm_recents: bool,
    /// How the grid was split last frame, so a resize does not flip the
    /// arrangement back and forth around the threshold.
    columns: usize,
    /// When a tab was last picked, which is what fades the picture in.
    switch_at: Instant,
    /// How visible the strip is, 0 to 1. It slides down when the pointer
    /// reaches the top of the window and away again when it leaves, because a
    /// strip of channel names is the one thing here that never changes, and
    /// never changing is what burns into a screen.
    strip: f32,
    /// When the strip was last asked for, so a picked tab can show it for a
    /// moment without a pointer anywhere near the top.
    strip_at: Instant,
    /// Where the strip was drawn last frame: resting the pointer on it keeps it
    /// there.
    strip_rect: Option<egui::Rect>,
    /// The tab to scroll into sight in the strip, set when one is picked.
    scroll_strip: Option<usize>,
    /// Trackpad scroll still in flight. A trackpad sends its movement in
    /// bursts, and applying each burst whole makes the content jump on a few
    /// frames and stand still on the others. The movement is handed to egui a
    /// piece per painted frame instead, so every frame moves it and the
    /// scroll glides.
    scroll_residual: egui::Vec2,
    scroll_at: Instant,
    /// The display's own refresh clock, run while a scroll is moving so the
    /// glide paints on every screen refresh instead of in bursts that follow
    /// the input events.
    #[cfg(target_os = "macos")]
    display_link: Option<crate::display_link::DisplayLink>,
    /// Players being let go, dropped at the start of the next frame rather than
    /// in the middle of this one: a paint callback already queued for the
    /// picture must not draw into a player that has been destroyed.
    retired: Vec<Tile>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        autoplay: Option<String>,
        multi: Vec<String>,
    ) -> App {
        crate::theme::apply(&cc.egui_ctx);

        if let Some(font) = crate::fonts::install(&cc.egui_ctx) {
            if std::env::var_os("RUSTICH_DEBUG").is_some() {
                eprintln!("[rustich] ui font: {font}");
            }
        }

        let config = Config::load();
        let channel_input = config.channel.clone();
        // The tabs come back as tabs; picking one starts it.
        let tabs: Vec<Tab> = config
            .tabs
            .iter()
            .map(|channel| Tab::channel(channel.clone()))
            .collect();

        // Chatterino, when the settings ask for it, is the chat: the column this
        // app draws does not open on launch to sit empty beside its window.
        let panel = if config.chatterino || config.browser_chat {
            Panel::None
        } else {
            Panel::Chat
        };

        let mut app = App {
            view: View::Watch,
            panel,
            stats_range: stats::Range::Week,
            stats: Stats::load(),
            sync: SyncState::default(),
            sync_forgotten: Vec::new(),
            wifi: WifiState::default(),
            awake: KeepAwake::new(),
            watch_at: Instant::now(),
            update_rx: None,
            download_rx: None,
            download_progress: Arc::new(AtomicU64::new(0)),
            download_total: 0,
            release: None,
            update_status: format!("Rustich {}", update::current()),
            chrome: 0.0,
            pointer_at: Instant::now(),
            pointer_seen: None,
            bar_rect: None,
            confirm_reset: false,
            confirm_clear: false,
            confirm_recents: false,
            columns: 0,
            switch_at: Instant::now(),
            // The strip is there at launch, so the tabs are found without
            // hunting for the top edge.
            strip: 1.0,
            strip_at: Instant::now(),
            strip_rect: None,
            scroll_strip: None,
            scroll_residual: egui::Vec2::ZERO,
            scroll_at: Instant::now(),
            #[cfg(target_os = "macos")]
            display_link: crate::display_link::DisplayLink::new(&cc.egui_ctx),
            retired: Vec::new(),
            twitch_ui: TwitchUi {
                client_id_input: config.twitch_client_id.clone(),
                ..TwitchUi::default()
            },
            toasts: toast::Toasts::default(),
            config,
            channel_input,
            open_tab: OpenTab::Live,
            multi_input: String::new(),
            debug_channel: String::new(),
            tabs,
            active: None,
            resolving: None,
            vod_resolving: None,
            vod_ui: VodUi::default(),
            seek_drag: None,
            previews: Vec::new(),
            previews_rx: None,
            previews_for: Vec::new(),
            chats: Vec::new(),
            chatterino: chatterino::Sessions::default(),
            add_open: false,
            focus_add: false,
            add_input: String::new(),
            message: None,
            message_at: Instant::now(),
            fullscreen: false,
            pip: false,
            window_before_pip: None,
            window_before_full: None,
            dirty: false,
            last_save: Instant::now(),
            autoplay,
            debug: std::env::var_os("RUSTICH_DEBUG").is_some(),
            frames: 0,
            poll_at: Instant::now(),
            last_painted: 0,
        };

        if app.config.auto_update {
            app.check_updates();
        }

        // `--multi a,b` opens straight into the grid, the way a channel name
        // opens straight into that channel.
        if multi.len() >= 2 {
            app.open_grid(multi);
        } else if multi.len() == 1 {
            app.message("A grid needs two channels or more.");
        }

        app
    }

    fn check_updates(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        self.update_status = "checking for a newer version…".to_string();

        let (sender, receiver) = mpsc::channel();
        self.update_rx = Some(receiver);
        std::thread::spawn(move || {
            let _ = sender.send(update::check());
        });
    }

    fn download_update(&mut self) {
        if self.download_rx.is_some() {
            return;
        }
        let Some((url, digest, size)) = self.release.as_ref().and_then(|release| {
            release
                .asset
                .clone()
                .map(|url| (url, release.digest.clone(), release.size.unwrap_or(0)))
        }) else {
            return;
        };
        let Some(dir) = crate::config::directory().map(|dir| dir.join("update")) else {
            return;
        };

        self.update_status = "downloading the new build…".to_string();
        let progress = Arc::new(AtomicU64::new(0));
        self.download_progress = Arc::clone(&progress);
        self.download_total = size;

        let (sender, receiver) = mpsc::channel();
        self.download_rx = Some(receiver);
        std::thread::spawn(move || {
            let _ = sender.send(update::download(
                &url,
                &dir,
                digest.as_deref(),
                Some(&progress),
            ));
        });
    }

    /// The line under the strip: a fallback, a channel that could not open, a
    /// key that needs a grid. Anything that used to happen silently.
    fn message(&mut self, text: impl Into<String>) {
        self.message = Some(text.into());
        self.message_at = Instant::now();
    }

    // ---------------------------------------------------------------- tabs

    /// Opens a channel as its own tab, or picks the tab that already has it.
    fn open_tab(&mut self, input: String) {
        let Some(channel) = normalize_channel(&input) else {
            self.message("That does not look like a channel name.");
            return;
        };

        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| !tab.grid && tab.vod.is_none() && tab.channels.first() == Some(&channel))
        {
            self.activate(index);
            return;
        }

        self.config.remember(&channel);
        self.config.channel = channel.clone();
        self.dirty = true;
        self.channel_input.clear();

        self.tabs.push(Tab::channel(channel));
        let index = self.tabs.len() - 1;
        self.activate(index);
    }

    /// Opens one past broadcast as its own tab, or picks the tab that already
    /// has it.
    fn open_vod(&mut self, channel: String, vod: Vod) {
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.vod.as_ref().is_some_and(|open| open.id == vod.id))
        {
            self.activate(index);
            return;
        }

        self.config.remember(&channel);
        self.dirty = true;
        let mut tab = Tab::channel(channel);
        tab.vod = Some(vod);
        self.tabs.push(tab);
        let index = self.tabs.len() - 1;
        self.activate(index);
    }

    /// Whether the tab that is showing plays a past broadcast.
    fn active_is_vod(&self) -> bool {
        self.active
            .and_then(|index| self.tabs.get(index))
            .is_some_and(|tab| tab.vod.is_some())
    }

    /// Opens the grid: one tab, up to four channels, and the list under it on
    /// the home screen becomes these channels.
    fn open_grid(&mut self, channels: Vec<String>) {
        let mut names: Vec<String> = Vec::new();
        for channel in channels {
            let Some(name) = normalize_channel(&channel) else {
                continue;
            };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if names.len() < 2 {
            self.message("A grid needs two channels or more.");
            return;
        }
        names.truncate(MAX_TILES);

        if let Some(index) = self.tabs.iter().position(|tab| tab.grid) {
            self.close_tab(index);
        }

        self.config.multi = names.clone();
        self.dirty = true;
        // Three or four pictures need the width more than the chat does, and
        // the chat is one click away in the bar.
        if names.len() > 2 {
            self.panel = Panel::None;
        }

        self.tabs.push(Tab::grid(names));
        let index = self.tabs.len() - 1;
        self.activate(index);
    }

    /// Shows a tab, starting it if it has no players left.
    fn activate(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }

        self.active = Some(index);
        self.tabs[index].used = Instant::now();
        self.switch_at = Instant::now();
        // A picked tab says where it is: the strip comes down for a moment and
        // scrolls the tab into sight, even if the pointer is nowhere near the
        // top of the window.
        self.strip_at = Instant::now();
        self.scroll_strip = Some(index);

        if !self.tabs[index].warm() && !self.tabs[index].loading() {
            self.start_tab(index);
        }

        self.sync_sound();
        self.trim_warm();
        // Auto starts looking at the tab that was picked afresh, but keeps the
        // variant it already stepped down from.
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.auto.reopened(Instant::now());
        }
        self.watch_at = Instant::now();
        self.chrome = 1.0;
    }

    /// Closes a tab and gives its players back.
    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }

        if let Some(tab) = self.tabs.get_mut(index) {
            for tile in &tab.tiles {
                tile.player.stop();
            }
        }
        // A lookup that belonged to the tab goes with it, and one that
        // belonged to a tab after it shifts down with the rest.
        if let Some((looking, _)) = &self.resolving {
            if *looking == index {
                self.resolving = None;
            }
        }
        if let Some((looking, receiver)) = self.resolving.take() {
            let looking = if looking > index {
                looking - 1
            } else {
                looking
            };
            self.resolving = Some((looking, receiver));
        }
        if let Some((looking, _)) = &self.vod_resolving {
            if *looking == index {
                self.vod_resolving = None;
            }
        }
        if let Some((looking, receiver)) = self.vod_resolving.take() {
            let looking = if looking > index {
                looking - 1
            } else {
                looking
            };
            self.vod_resolving = Some((looking, receiver));
        }

        let mut removed = self.tabs.remove(index);
        self.retired.append(&mut removed.tiles);

        self.active = match self.active {
            Some(active) if active > index => Some(active - 1),
            Some(active) if active == index => {
                if self.tabs.is_empty() {
                    None
                } else {
                    Some(index.min(self.tabs.len() - 1))
                }
            }
            other => other,
        };

        self.sync_sound();
        self.trim_warm();
        self.write_tabs();
    }

    /// The tabs are part of the settings, so they come back next time.
    fn write_tabs(&mut self) {
        self.config.tabs = self
            .tabs
            .iter()
            .filter(|tab| !tab.grid && tab.vod.is_none())
            .filter_map(|tab| tab.channels.first().cloned())
            .collect();
        self.dirty = true;
    }

    /// Starts the lookups a cold tab needs, one channel at a time.
    fn start_tab(&mut self, index: usize) {
        // Only one past broadcast lookup can be in flight; picking another VOD
        // tab while this one runs leaves it with its Watch button to try again.
        if self.vod_resolving.is_some()
            && self
                .tabs
                .get(index)
                .is_some_and(|tab| tab.vod.is_some())
        {
            return;
        }
        let vod = {
            let Some(tab) = self.tabs.get_mut(index) else {
                return;
            };
            if tab.pending.is_some() || !tab.queue.is_empty() || !tab.tiles.is_empty() {
                return;
            }

            tab.error = None;
            tab.auto.reopened(Instant::now());
            self.chrome = 1.0;
            if let Some(vod) = tab.vod.clone() {
                tab.pending = tab.channels.first().cloned().or_else(|| Some(vod.id.clone()));
                Some(vod)
            } else {
                tab.queue = tab.channels.clone().into();
                None
            }
        };

        let Some(vod) = vod else {
            self.lookup_next(index);
            return;
        };

        let (sender, receiver) = mpsc::channel();
        self.vod_resolving = Some((index, receiver));
        let auth = self.config.auth.clone();
        std::thread::spawn(move || {
            let token = if auth.trim().is_empty() {
                None
            } else {
                Some(auth.as_str())
            };
            let result = twitch::resolve_vod(&vod.id, token);
            let _ = sender.send(result);
        });
    }

    /// Starts looking up the next channel of a tab. One at a time, so opening
    /// four channels does not hit Twitch with four requests at once.
    fn lookup_next(&mut self, index: usize) {
        if self.resolving.is_some() {
            return;
        }

        let channel = {
            let Some(tab) = self.tabs.get_mut(index) else {
                return;
            };
            match tab.queue.pop_front() {
                Some(channel) => {
                    tab.pending = Some(channel.clone());
                    Some(channel)
                }
                None => None,
            }
        };

        let Some(channel) = channel else {
            self.opened(index);
            return;
        };

        let (sender, receiver) = mpsc::channel();
        self.resolving = Some((index, receiver));

        let auth = self.config.auth.clone();
        let name = channel.clone();
        std::thread::spawn(move || {
            let token = if auth.trim().is_empty() {
                None
            } else {
                Some(auth.as_str())
            };
            let result = twitch::resolve(&name, token);
            let _ = sender.send((name, result));
        });
    }

    /// A lookup came back: open that channel in the tab, then carry on.
    fn arrived(&mut self, index: usize, channel: String, result: Result<Vec<Variant>, String>) {
        let mut note: Option<String> = None;
        let mut reason: Option<String> = None;

        if let Some(tab) = self.tabs.get_mut(index) {
            tab.pending = None;

            match result {
                Ok(variants) => {
                    // The quality is decided once, for the size the grid will
                    // have, so adding a tile never reloads the other ones.
                    let planned = (tab.tiles.len() + 1 + tab.queue.len()).max(1);
                    let quality = if tab.grid {
                        multi_quality(self.config.quality, planned)
                    } else {
                        self.config.quality
                    };

                    match quality.pick(&variants) {
                        Some(variant) => {
                            match Tile::open(
                                channel.clone(),
                                variants,
                                variant,
                                self.config.block_ads,
                            ) {
                                Ok(tile) => tab.tiles.push(tile),
                                Err(err) => {
                                    note = Some(format!("{channel}: {err}"));
                                    reason = Some(err);
                                }
                            }
                        }
                        None => {
                            note = Some(format!("{channel} has no playable stream"));
                            reason = Some("no playable stream".to_string());
                        }
                    }
                }
                Err(err) => {
                    note = Some(format!("{channel}: {err}"));
                    reason = Some(err);
                }
            }

            if let Some(reason) = reason {
                // A grid channel that could not be opened leaves the grid's
                // list too, so the next Add gets the free spot and the title
                // counts the pictures that are actually there.
                if tab.grid {
                    tab.channels.retain(|name| name != &channel);
                    if tab.channels.is_empty() {
                        tab.grid = false;
                        tab.channels = vec![channel.clone()];
                    }
                }
                tab.error = Some(reason);
            }
        }

        if let Some(note) = note {
            self.message(note);
        }
        if self
            .tabs
            .get(index)
            .map(|tab| tab.tiles.iter().any(|tile| tile.channel == channel))
            .unwrap_or(false)
        {
            self.config.remember(&channel);
        }

        self.lookup_next(index);
    }

    /// A past broadcast lookup came back: open it in its tab, or say why not.
    fn vod_arrived(&mut self, index: usize, result: Result<Vec<Variant>, String>) {
        let mut note: Option<String> = None;
        let mut reason: Option<String> = None;
        let mut opened_channel: Option<String> = None;

        if let Some(tab) = self.tabs.get_mut(index) {
            tab.pending = None;
            let channel = tab.channels.first().cloned().unwrap_or_default();
            let duration = tab
                .vod
                .as_ref()
                .map(|vod| vod.duration_secs as f64)
                .unwrap_or(0.0);

            match result {
                Ok(variants) => {
                    let quality = self.config.quality;
                    match quality.pick(&variants) {
                        Some(variant) => match Tile::open_vod(
                            channel.clone(),
                            variants,
                            variant,
                            self.config.block_ads,
                            duration,
                        ) {
                            Ok(tile) => {
                                tab.tiles.push(tile);
                                opened_channel = Some(channel);
                            }
                            Err(err) => {
                                note = Some(format!("{channel}: {err}"));
                                reason = Some(err);
                            }
                        },
                        None => {
                            note = Some(format!("{channel} has no playable video"));
                            reason = Some("no playable video".to_string());
                        }
                    }
                }
                Err(err) => {
                    note = Some(format!("{channel}: {err}"));
                    reason = Some(err);
                }
            }

            if let Some(reason) = reason {
                tab.error = Some(reason);
            }
        }

        if let Some(note) = note {
            self.message(note);
        }
        if let Some(channel) = opened_channel {
            self.config.remember(&channel);
            self.dirty = true;
        }
        self.opened(index);
    }

    /// Every lookup is done: the tab can play, or say why it cannot.
    fn opened(&mut self, index: usize) {
        let mut one_left = false;

        {
            let Some(tab) = self.tabs.get_mut(index) else {
                return;
            };
            tab.pending = None;

            if tab.tiles.is_empty() {
                if tab.error.is_none() {
                    tab.error = Some("Nothing could be played.".to_string());
                }
                return;
            }

            tab.error = None;
            tab.focus = tab.focus.min(tab.tiles.len() - 1);

            // A grid that ended up with one channel is a channel again, and
            // plays at the full quality rather than at the grid's cap.
            if tab.grid && tab.tiles.len() == 1 {
                let channel = tab.tiles[0].channel.clone();
                tab.grid = false;
                tab.channels = vec![channel];
                one_left = true;
            }
        }

        if one_left {
            if self.panel == Panel::None && !self.config.chatterino && !self.config.browser_chat {
                self.panel = Panel::Chat;
            }
            self.restart(index, 0, Reopen::Default);
        }

        if self.active == Some(index) {
            self.sync_sound();
            if let Some(channel) = self.tabs.get(index).and_then(|tab| tab.channels.first()) {
                self.config.channel = channel.clone();
                self.watch_at = Instant::now();
            }
        }

        self.trim_warm();
        self.write_tabs();
    }

    /// Only the active tab's focused tile has a sound: every other player is
    /// silent, and its audio track is not even decoded.
    fn sync_sound(&mut self) {
        let active = self.active;
        let volume = self.config.volume;
        let muted = self.config.muted;

        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let focus = tab.focus;
            for (tile_index, tile) in tab.tiles.iter_mut().enumerate() {
                let on = Some(index) == active && tile_index == focus;
                tile.set_audio(on, volume, muted);
            }
        }
    }

    /// Gives a tab's players back without closing it: it keeps its place in the
    /// strip and starts again when it is picked.
    fn stop_tab(&mut self, index: usize) {
        if self
            .resolving
            .as_ref()
            .map(|(looking, _)| *looking == index)
            == Some(true)
        {
            self.resolving = None;
        }
        if self
            .vod_resolving
            .as_ref()
            .map(|(looking, _)| *looking == index)
            == Some(true)
        {
            self.vod_resolving = None;
        }
        if let Some(tab) = self.tabs.get_mut(index) {
            for tile in &tab.tiles {
                tile.player.stop();
            }
            // A stopped tab is stopped, not broken: the reason a stream could
            // not be opened is not what this tab is about any more.
            tab.error = None;
            tab.focus = 0;
            tab.queue.clear();
            tab.pending = None;
            self.retired.append(&mut tab.tiles);
        }
        self.sync_sound();
    }

    /// Keeps the number of live players within `MAX_WARM`: the active tab keeps
    /// its own, and the least recently used of the others give theirs back.
    fn trim_warm(&mut self) {
        loop {
            let total: usize = self.tabs.iter().map(|tab| tab.tiles.len()).sum();
            if total <= MAX_WARM {
                break;
            }

            let victim = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(index, tab)| Some(*index) != self.active && !tab.tiles.is_empty())
                .min_by_key(|(_, tab)| tab.used)
                .map(|(index, _)| index);

            let Some(victim) = victim else {
                break;
            };
            self.stop_tab(victim);
        }

        self.chats.truncate(MAX_CHATS);
    }

    /// The chat for a channel, made on first sight and kept for the next time
    /// it is shown, so coming back to a channel does not rejoin IRC.
    fn chat_for(&mut self, channel: &str) -> Option<&mut Chat> {
        if let Some(index) = self.chats.iter().position(|chat| chat.channel == channel) {
            let chat = self.chats.remove(index);
            self.chats.insert(0, chat);
            return self.chats.first_mut();
        }

        self.chats.insert(
            0,
            Chat::new(
                channel,
                self.config.animate_emotes,
                self.config.animate_messages,
            ),
        );
        self.chats.truncate(MAX_CHATS);
        self.chats.first_mut()
    }

    /// The channel of the tab that is showing, which the chat follows.
    fn shown_channel(&self) -> Option<String> {
        let index = self.active?;
        self.tabs
            .get(index)?
            .focused()
            .map(|channel| channel.to_string())
    }

    /// The chat: the column this app draws, or Chatterino's own window when the
    /// settings ask for that. Never both, since they would be the same messages
    /// twice, and the second window on one channel is nobody's idea of a chat.
    fn show_chat(&mut self) {
        if self.active_is_vod() {
            self.message("Past broadcasts do not include chat replay.");
            return;
        }
        if !self.config.chatterino {
            self.panel = Panel::Chat;
            return;
        }

        self.panel = Panel::None;

        let Some(channel) = self.shown_channel() else {
            return;
        };
        match self.chatterino.open(&channel, &self.config.chatterino_path) {
            Ok(true) => self.message(format!("opened {channel} in Chatterino")),
            Ok(false) => self.message(format!("{channel} is already open in Chatterino")),
            Err(err) => self.message(err),
        }
    }

    /// The chat setting was switched: Chatterino taking over closes the column
    /// this app draws, and its connections with it, since nothing is showing
    /// them any more.
    fn use_chatterino(&mut self) {
        if self.config.chatterino {
            self.chats.clear();
            self.panel = Panel::None;
            self.show_chat();
        }
    }

    /// Reopens one tile on another variant, keeping its place in the grid.
    fn restart(&mut self, tab_index: usize, tile_index: usize, reopen: Reopen) -> bool {
        let Some(tab) = self.tabs.get_mut(tab_index) else {
            return false;
        };
        let Some(tile) = tab.tiles.get(tile_index) else {
            return false;
        };
        let channel = tile.channel.clone();
        let quality = if tab.grid {
            multi_quality(self.config.quality, tab.tiles.len())
        } else {
            self.config.quality
        };
        let Some(index) = reopen.variant(quality, &tile.variants, tile.pinned, tile.index) else {
            return false;
        };
        let vod = tile.vod;
        let duration = tile.duration;
        // A different quality must not start a past broadcast over: the new
        // player jumps back to where the old one was once it has loaded.
        let resume = if vod {
            Some(if tile.ended {
                0.0
            } else {
                tile.position.unwrap_or(0.0)
            })
        } else {
            None
        };
        match Tile::open_with(
            channel.clone(),
            tile.variants.clone(),
            index,
            self.config.block_ads,
            vod,
            duration,
        ) {
            Ok(mut fresh) => {
                fresh.pinned = if matches!(reopen, Reopen::Pin(_)) {
                    Some(index)
                } else {
                    tile.pinned
                };
                fresh.pending_seek = resume;
                self.retired
                    .push(std::mem::replace(&mut tab.tiles[tile_index], fresh));
                tab.auto.reopened(Instant::now());
                self.sync_sound();
                true
            }
            Err(err) => {
                self.message(format!("{channel}: {err}"));
                false
            }
        }
    }

    /// The window's size and place are part of the settings: a player that comes
    /// back at 1040×660 every launch is one you place twice a day.
    fn remember_window(&mut self, ctx: &egui::Context) {
        if self.pip || self.fullscreen {
            return;
        }
        let info = ctx.input(|i| i.viewport().clone());
        if info.maximized == Some(true) || info.minimized == Some(true) {
            return;
        }
        // The size is the content's and the place is the window's: they are not
        // the same rectangle, and saving one while restoring the other grows
        // the window by a title bar on every launch.
        let Some(inner) = info.inner_rect else {
            return;
        };
        let position = info.outer_rect.map(|rect| rect.min).unwrap_or(inner.min);

        let geometry = [position.x, position.y, inner.width(), inner.height()];
        let moved = self.config.window.is_none_or(|old| {
            (old[0] - geometry[0]).abs() > 1.0
                || (old[1] - geometry[1]).abs() > 1.0
                || (old[2] - geometry[2]).abs() > 1.0
                || (old[3] - geometry[3]).abs() > 1.0
        });
        if moved {
            self.config.window = Some(geometry);
            self.dirty = true;
        }
    }

    /// Auto quality: what playback says, not a guess at the link.
    ///
    /// The guess was the bug. Throughput measured from a handful of segment
    /// fetches reads low on a live stream — the segments are small and they
    /// arrive as fast as the link lets them, not in the shape a big download
    /// has — so the "three times the bitrate" a step up needed never came, and
    /// Auto sat on the 720p it starts at for the whole evening. A picture that
    /// plays without a rebuffer now takes the next step up, and one that stalls
    /// gives it back, which is the same signal the person watching is going by.
    ///
    /// Every step reopens the player, and a picture that is reopened has to
    /// fill its buffer again. A version of this counted that fill as a stall,
    /// stepped down, then had its own step-down buffering counted in turn: the
    /// picture cut out and came back a quality lower, over and over. So a stall
    /// has to last, the seconds after a player opens are not read at all, a
    /// variant that stalled is left alone for a while, and a step up needs a
    /// stretch of smooth playing behind it rather than one lucky second.
    ///
    /// Only a tab that plays one channel does this, and only when the user has
    /// not picked a variant by hand.
    fn adapt_quality(&mut self) {
        let Some(index) = self.active else {
            return;
        };
        if self.config.quality != Quality::Auto {
            return;
        }
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if tab.grid || tab.tiles.len() != 1 {
            return;
        }
        let tile = &tab.tiles[0];
        if !tile.loaded || tile.paused || tile.ended || tile.pinned.is_some() {
            return;
        }
        let now = Instant::now();
        let current = tile.index;
        let step = tab
            .auto
            .step(now, tile.started, &tile.variants, current, || {
                crate::mem::resident() > crate::auto::MEMORY_CEILING
            });
        if let Some(variant) = step {
            if self.restart(index, 0, Reopen::Auto(variant)) && variant > current {
                self.tabs[index].auto.stepped_down(current, now);
            }
        }
    }

    /// The live edge of the picture that is showing.
    ///
    /// The proxy streams Twitch's segments while they are produced, so the end
    /// of mpv's cache is the newest moment the real stream has. A player that
    /// stalled or just opened catches itself up in the poll loop; this is the
    /// explicit jump, and lands just behind that end so the picture can keep
    /// playing while the next bytes arrive.
    fn go_live(&mut self) {
        if self.active_is_vod() {
            self.message("This is a past broadcast. Use the seek bar to move through it.");
            return;
        }
        let Some(index) = self.active else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let focus = tab.focus;
        let Some(tile) = tab.tiles.get_mut(focus) else {
            return;
        };
        if !tile.loaded {
            return;
        }

        // A paused picture is behind by definition: playing it while seeking
        // would leave it behind again.
        if tile.paused {
            tile.player.set_paused(false);
            tile.paused = false;
        }

        match live_cue(tile, LIVE_GAP) {
            Some(LiveCue::AtEdge) => {
                self.message("already at the live edge");
                return;
            }
            _ => {
                if !tile.ended && tile.player.load(&tile.url).is_ok() {
                    // A jump is not smooth playing: Auto waits out its grace
                    // again before it considers a step up.
                    let now = Instant::now();
                    tile.live_seek_at = Some(now);
                    tab.auto.reopened(now);
                    self.message("jumped to the live edge");
                    return;
                }
            }
        }

        // The player could not reconnect through its proxy: reopening the
        // stream is the other way to the edge.
        if self.restart(index, focus, Reopen::Keep) {
            self.message("reopened at the live edge");
        }
    }

    /// Fullscreen on Windows, done here instead of by the window manager: the
    /// title bar is taken off and the window covers the monitor, sitting above
    /// the taskbar.
    ///
    /// The system's own borderless fullscreen was leaving the top of the screen
    /// to whatever was behind it — a bar across the top of an otherwise
    /// fullscreen picture. This pins the window to the monitor's corner, gives
    /// it the monitor's size and puts the size and place it had back on the way
    /// out. A window on another monitor falls back to the system's own
    /// fullscreen.
    #[cfg(windows)]
    fn windows_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        if !on {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            // Put the title bar back: a normal window keeps the system frame
            // so it can be moved, resized and closed like any other.
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
            if let Some(saved) = self.window_before_full.take() {
                if let Some(size) = saved.size {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                }
                if let Some(position) = saved.position {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
                }
                if saved.maximized {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                }
            }
            return;
        }

        let info = ctx.input(|i| i.viewport().clone());
        let Some(monitor) = info.monitor_size else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            return;
        };

        let Some(primary) = primary_monitor_points(ctx.pixels_per_point()) else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            return;
        };
        let on_primary = info.outer_rect.is_some_and(|rect| {
            let center = rect.center();
            center.x >= 0.0 && center.y >= 0.0 && center.x < primary.x && center.y < primary.y
        });
        if !on_primary {
            // Another monitor: the primary monitor's corner is not where this
            // window is, so let the system put it fullscreen on its own.
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            return;
        }

        // A maximized window ignores a move and resize, so restore it first;
        // the saved state puts it back to maximized on the way out.
        if self.window_before_full.is_some_and(|saved| saved.maximized) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
        }

        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
        // Above the taskbar, rather than under it.
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::AlwaysOnTop,
        ));
        // The corner first, then the size: a window grown before it is moved
        // is clamped by the screen it is still on.
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::Pos2::ZERO));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(monitor));
    }

    /// The previews at the top of the home screen: the last few channels
    /// watched, looked up and started while the Watch screen is showing, and
    /// let go as soon as it is not — a tab being watched does not want three
    /// more decoders running behind it.
    fn tick_previews(&mut self, ctx: &egui::Context) {
        if self.active.is_some() || self.view != View::Watch {
            if !self.previews.is_empty()
                || self.previews_rx.is_some()
                || !self.previews_for.is_empty()
            {
                self.previews.clear();
                self.previews_rx = None;
                self.previews_for.clear();
            }
            return;
        }

        // The row is for the last few channels watched, newest first.
        let wanted: Vec<String> = self
            .config
            .recents
            .iter()
            .take(MAX_PREVIEWS)
            .cloned()
            .collect();
        if wanted != self.previews_for {
            self.previews.clear();
            self.previews_rx = None;
            self.previews_for = wanted.clone();

            if !wanted.is_empty() {
                self.previews = wanted
                    .iter()
                    .map(|channel| Preview {
                        channel: channel.clone(),
                        tile: None,
                        note: None,
                    })
                    .collect();

                let (tx, rx) = mpsc::channel();
                self.previews_rx = Some(rx);
                let auth = self.config.auth.clone();
                std::thread::spawn(move || {
                    let token = if auth.trim().is_empty() {
                        None
                    } else {
                        Some(auth.as_str())
                    };
                    // One after another, the way a tab opens its channels:
                    // three channels at once would be three requests to
                    // Twitch for a row of thumbnails.
                    for channel in wanted {
                        let result = twitch::resolve(&channel, token);
                        if tx.send((channel, result)).is_err() {
                            break;
                        }
                    }
                });
            }
        }

        if let Some(receiver) = &self.previews_rx {
            let mut results = Vec::new();
            loop {
                match receiver.try_recv() {
                    Ok(result) => results.push(result),
                    Err(TryRecvError::Empty) => {
                        ctx.request_repaint_after(Duration::from_millis(80));
                        break;
                    }
                    Err(TryRecvError::Disconnected) => {
                        self.previews_rx = None;
                        break;
                    }
                }
            }

            let block_ads = self.config.block_ads;
            for (channel, result) in results {
                let Some(preview) = self.previews.iter_mut().find(|p| p.channel == channel) else {
                    continue;
                };
                if preview.tile.is_some() || preview.note.is_some() {
                    continue;
                }
                match result {
                    Ok(variants) => match Quality::P720.pick(&variants) {
                        Some(index) => {
                            match Tile::open(channel.clone(), variants, index, block_ads) {
                                Ok(mut tile) => {
                                    // Muted, and with no track decoded to be
                                    // silent: a thumbnail is a picture to
                                    // look at, not to hear.
                                    tile.set_audio(false, 0.0, true);
                                    tile.player.set_frame_interval(PREVIEW_FRAME);
                                    preview.tile = Some(tile);
                                }
                                Err(err) => preview.note = Some(err),
                            }
                        }
                        None => preview.note = Some("no playable stream".to_string()),
                    },
                    Err(err) => preview.note = Some(err),
                }
            }
        }

        // Each preview loads once its own render context exists, as a tile
        // does, but it never falls back to a window of its own: a small
        // preview that cannot be drawn is simply said to have failed.
        let mut loading = false;
        for preview in &mut self.previews {
            let failed = match &mut preview.tile {
                Some(tile) if !tile.loaded => {
                    if let Some(err) = tile.player.render_error() {
                        Some(format!("could not be drawn ({err})"))
                    } else if tile.player.render_ready() {
                        match tile.player.load(&tile.url) {
                            Ok(()) => {
                                tile.loaded = true;
                                // The track is left out once the file is
                                // there, where mpv takes a track to leave out.
                                tile.player.set_property("aid", "no");
                                tile.player.set_mute(true);
                                None
                            }
                            Err(err) => Some(err),
                        }
                    } else {
                        loading = true;
                        None
                    }
                }
                Some(_) => None,
                None => {
                    if preview.note.is_none() {
                        loading = true;
                    }
                    None
                }
            };
            if let Some(note) = failed {
                preview.tile = None;
                preview.note = Some(note);
            }
        }

        // While the window is being scrolled, the previews keep showing the
        // picture they have rather than asking mpv for new ones: the frames
        // are busy moving the content, and a fresh picture from three players
        // in the middle of that is what makes the scroll catch.
        let held = ctx.input(|input| input.is_scrolling())
            || self.scroll_residual != egui::Vec2::ZERO;
        for preview in &mut self.previews {
            if let Some(tile) = &preview.tile {
                tile.player.set_frames_held(held);
            }
        }

        let playing = self
            .previews
            .iter()
            .any(|preview| preview.tile.as_ref().is_some_and(|tile| tile.loaded));
        if loading {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else if playing {
            // The previews ask for a pass at their own rate rather than on
            // every frame: the window paints for scrolling and hover on its
            // own, and that pass only copies the picture already drawn.
            ctx.request_repaint_after(PREVIEW_FRAME);
        }
    }

    /// Picks up the answer to a past broadcast lookup on the home screen.
    fn tick_vods(&mut self, ctx: &egui::Context) {
        let mut done: Option<Result<Vec<Vod>, String>> = None;
        let mut stopped = false;
        if let Some(receiver) = &self.vod_ui.rx {
            match receiver.try_recv() {
                Ok(result) => done = Some(result),
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(120));
                }
                Err(TryRecvError::Disconnected) => stopped = true,
            }
        }
        if done.is_some() || stopped {
            self.vod_ui.rx = None;
            self.vod_ui.loading = None;
            match done {
                Some(Ok(vods)) => {
                    self.vod_ui.error = None;
                    self.vod_ui.vods = vods;
                }
                Some(Err(error)) => {
                    self.vod_ui.vods.clear();
                    self.vod_ui.error = Some(error);
                }
                None => {
                    self.vod_ui.vods.clear();
                    self.vod_ui.error =
                        Some("The past broadcast lookup stopped unexpectedly.".into());
                }
            }
        }
    }

    /// Spreads a trackpad's scroll over the painted frames to come, so the
    /// content moves on every frame instead of in fits that match the input
    /// events. Wheel notches already get this from egui and are left alone.
    fn smooth_scroll(&mut self, ctx: &egui::Context) {
        const TAU: f32 = 0.035;
        let now = Instant::now();
        let wall_dt = now
            .duration_since(self.scroll_at)
            .as_secs_f32()
            .clamp(0.0, 0.05);
        self.scroll_at = now;

        let (delta, direct) = ctx.input(|input| {
            let mut direct = false;
            for event in &input.events {
                if let egui::Event::MouseWheel { unit, .. } = event {
                    direct = matches!(unit, egui::MouseWheelUnit::Point);
                }
            }
            (input.smooth_scroll_delta, direct)
        });

        if direct {
            self.scroll_residual += delta;
        }
        let scrolling = ctx.input(|input| input.is_scrolling());
        let moving = self.scroll_residual != egui::Vec2::ZERO;

        // Paint while the scroll moves, at the display's own beat. The display
        // link does for egui what AppKit's scroll view does for a native one:
        // it asks for the next frame on every refresh, so the glide runs at
        // the screen's rate instead of only when input happens to arrive.
        #[cfg(target_os = "macos")]
        let period = self.display_link.as_mut().and_then(|link| {
            if moving {
                link.start();
                link.is_running().then(|| link.refresh_period())
            } else {
                link.stop();
                None
            }
        });
        #[cfg(not(target_os = "macos"))]
        let period: Option<f32> = None;

        // With the link driving the frames, measure time in screen refreshes.
        // Each frame then moves the page the same amount as the last one, even
        // when the system starts two frames close together in one refresh.
        let dt = period.map_or(wall_dt, |seconds| seconds.clamp(1.0 / 240.0, 1.0 / 30.0));

        if direct || self.scroll_residual != egui::Vec2::ZERO {
            let step = if self.scroll_residual == egui::Vec2::ZERO {
                egui::Vec2::ZERO
            } else {
                let t = -(-dt / TAU).exp_m1();
                let mut step = self.scroll_residual * t;
                self.scroll_residual -= step;
                if self.scroll_residual.length() < 0.05 {
                    step += self.scroll_residual;
                    self.scroll_residual = egui::Vec2::ZERO;
                }
                step
            };
            ctx.input_mut(|input| input.smooth_scroll_delta = step);
        }

        // Without a display link the app has to ask for its own frames.
        if (moving || scrolling) && period.is_none() {
            ctx.request_repaint();
        }
    }

    /// Loading, playback state mirroring and the occasional config write.
    fn tick(&mut self, ctx: &egui::Context) {
        self.smooth_scroll(ctx);
        // The players of a tab that was stopped or closed, and of a tile that
        // was reloaded, are let go here: the frame that was on screen when they
        // were asked for has been painted by now, so nothing is still holding a
        // paint callback for them.
        self.retired.clear();
        self.chatterino.reap();
        let went_live = self.twitch_ui.tick(ctx, &self.config.favorites);
        if self.config.live_alerts {
            for channel in went_live {
                self.toasts.push(channel, self.config.live_sound);
            }
        }
        self.toasts.tick(ctx, self.config.live_sound);

        self.remember_window(ctx);

        if let Some(channel) = self.autoplay.take() {
            self.open_tab(channel);
        }

        if let Some((index, receiver)) = self.resolving.take() {
            match receiver.try_recv() {
                Ok((channel, result)) => self.arrived(index, channel, result),
                Err(TryRecvError::Empty) => {
                    self.resolving = Some((index, receiver));
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
                Err(TryRecvError::Disconnected) => {
                    if let Some(tab) = self.tabs.get_mut(index) {
                        tab.pending = None;
                        tab.queue.clear();
                        tab.error = Some("the stream lookup stopped unexpectedly".to_string());
                    }
                    self.message("the stream lookup stopped unexpectedly");
                }
            }
        }

        if let Some((index, receiver)) = self.vod_resolving.take() {
            match receiver.try_recv() {
                Ok(result) => self.vod_arrived(index, result),
                Err(TryRecvError::Empty) => {
                    self.vod_resolving = Some((index, receiver));
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
                Err(TryRecvError::Disconnected) => {
                    if let Some(tab) = self.tabs.get_mut(index) {
                        tab.pending = None;
                        tab.error = Some("the video lookup stopped unexpectedly".to_string());
                    }
                    self.message("the video lookup stopped unexpectedly");
                }
            }
        }

        if let Some(receiver) = self.update_rx.take() {
            match receiver.try_recv() {
                Ok(Ok(release)) => {
                    let newer = update::newer(&release.version, update::current());
                    self.update_status = if newer {
                        format!(
                            "{} is out; this build is {}",
                            release.version,
                            update::current()
                        )
                    } else {
                        format!("up to date ({})", update::current())
                    };
                    if newer {
                        self.message(format!(
                            "Rustich {} is available — click Update to install",
                            release.version
                        ));
                    }
                    self.release = Some(release);
                }
                Ok(Err(err)) => self.update_status = format!("update check failed: {err}"),
                Err(TryRecvError::Empty) => {
                    self.update_rx = Some(receiver);
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
                Err(TryRecvError::Disconnected) => {
                    self.update_status = "update check failed".to_string();
                }
            }
        }

        if let Some(receiver) = self.download_rx.take() {
            match receiver.try_recv() {
                Ok(Ok(path)) => {
                    self.download_progress.store(0, Ordering::Relaxed);
                    match update::install(&path) {
                        Ok(()) => {
                            // The unpacking script waits for this process to go.
                            self.stats.save();
                            self.config.save();
                            std::process::exit(0);
                        }
                        Err(err) => self.update_status = err,
                    }
                }
                Ok(Err(err)) => {
                    self.download_progress.store(0, Ordering::Relaxed);
                    self.update_status = err;
                }
                Err(TryRecvError::Empty) => {
                    self.download_rx = Some(receiver);
                    ctx.request_repaint_after(Duration::from_millis(120));
                }
                Err(TryRecvError::Disconnected) => {
                    self.download_progress.store(0, Ordering::Relaxed);
                    self.update_status = "download failed".to_string();
                }
            }
        }

        self.stats.save_if_due();
        self.tick_sync(ctx);
        self.tick_wifi(ctx);

        if self.dirty {
            let wait = Duration::from_millis(700).saturating_sub(self.last_save.elapsed());
            if wait.is_zero() {
                self.config.save();
                self.dirty = false;
                self.last_save = Instant::now();
            } else {
                ctx.request_repaint_after(wait);
            }
        }

        // Every chat runs, drawn or not, so a tab you come back to has its
        // lines already there.
        for chat in &mut self.chats {
            chat.set_animation(self.config.animate_emotes, self.config.animate_messages);
            chat.poll(ctx);
        }

        self.tick_previews(ctx);
        self.tick_vods(ctx);

        let Some(active) = self.active else {
            self.awake.set(false);
            return;
        };
        if self
            .tabs
            .get(active)
            .map(|tab| tab.tiles.is_empty())
            .unwrap_or(true)
        {
            self.awake.set(false);
            return;
        }

        // Ask for the next frame only when the last one was really painted.
        // eframe runs no pass for a hidden or minimised window, so requesting
        // a repaint unconditionally leaves the app spinning at 100% CPU while
        // it sits in the background.
        // A player that could not embed falls back to its own window and never
        // bumps the counter, so keep repainting the controls at full rate.
        let mut embedded = true;
        let mut painted = 0u64;
        for tab in &self.tabs {
            for tile in &tab.tiles {
                if tile.player.render_error().is_some() {
                    embedded = false;
                }
                painted += tile.player.rendered_frames();
            }
        }
        if painted != self.last_painted || !embedded {
            self.last_painted = painted;
            // A stream has sixty frames a second at most. Asking for the next
            // pass just before the next sixtieth lands it on a display
            // refresh, and on a 120 Hz screen it draws sixty times a second
            // rather than a hundred and twenty: the UI and the picture were
            // both being redrawn for frames that were not there.
            ctx.request_repaint_after(VIDEO_FRAME);
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // Each tile loads as soon as its own render context exists.
        let mut notes: Vec<String> = Vec::new();
        let mut failed: Vec<(usize, usize)> = Vec::new();
        for (tab_index, tab) in self.tabs.iter_mut().enumerate() {
            let single = !tab.grid && tab.tiles.len() == 1;
            for (tile_index, tile) in tab.tiles.iter_mut().enumerate() {
                if tile.loaded {
                    continue;
                }

                if let Some(err) = tile.player.render_error() {
                    if single {
                        // Could not embed the video: let mpv open its own window.
                        tile.player.use_own_window();
                        let _ = tile.player.load(&tile.url);
                        tile.loaded = true;
                        notes.push(format!("the video is playing in mpv's own window ({err})"));
                    } else {
                        failed.push((tab_index, tile_index));
                    }
                } else if tile.player.render_ready() {
                    if let Err(err) = tile.player.load(&tile.url) {
                        notes.push(format!("{}: {err}", tile.channel));
                    }
                    tile.loaded = true;
                }
            }
        }

        if !failed.is_empty() {
            let mut collapsed: Vec<usize> = Vec::new();
            for (tab_index, tile_index) in failed.into_iter().rev() {
                let mut gone_channel: Option<String> = None;

                if let Some(tab) = self.tabs.get_mut(tab_index) {
                    if tile_index < tab.tiles.len() {
                        let gone = tab.tiles.remove(tile_index);
                        gone_channel = Some(gone.channel.clone());
                        tab.channels.retain(|channel| channel != &gone.channel);
                        tab.queue.retain(|channel| channel != &gone.channel);
                        if tab.pending.as_deref() == Some(gone.channel.as_str()) {
                            tab.pending = None;
                        }
                        self.retired.push(gone);
                    }
                    if tab.focus == tile_index {
                        tab.focus = tile_index.saturating_sub(1);
                    }
                    tab.focus = tab.focus.min(tab.tiles.len().saturating_sub(1));
                    if tab.grid && tab.tiles.len() <= 1 {
                        if let Some(channel) = tab.tiles.first().map(|tile| tile.channel.clone())
                        {
                            tab.grid = false;
                            tab.channels = vec![channel];
                            tab.tiles[0].position = None;
                        } else if let Some(channel) = gone_channel
                            .clone()
                            .or_else(|| tab.channels.first().cloned())
                        {
                            tab.grid = false;
                            tab.channels = vec![channel];
                        }
                        collapsed.push(tab_index);
                    }
                }
                if let Some(channel) = gone_channel {
                    self.config.multi.retain(|name| name != &channel);
                    self.dirty = true;
                    notes.push(format!("{channel} could not be drawn here"));
                }
            }
            if !collapsed.is_empty() {
                for tab_index in collapsed {
                    self.restart(tab_index, 0, Reopen::Default);
                }
                self.write_tabs();
            }
            self.sync_sound();
        }

        for note in notes {
            self.message(note);
        }

        // Four times a second is plenty for a status line, and it keeps mpv's
        // core lock out of the frame path.
        if self.poll_at.elapsed() >= Duration::from_millis(250) {
            self.poll_at = Instant::now();
            let mut reopen_live: Vec<(usize, usize)> = Vec::new();
            for (tab_index, tab) in self.tabs.iter_mut().enumerate() {
                for (tile_index, tile) in tab.tiles.iter_mut().enumerate() {
                    tile.paused = tile.player.flag("pause").unwrap_or(tile.paused);
                    tile.stalled = tile.player.flag("paused-for-cache").unwrap_or(false);
                    tile.buffering = tile.stalled || tile.player.flag("core-idle").unwrap_or(false);
                    tile.ended = tile.player.flag("eof-reached").unwrap_or(false);

                    // A live picture that is playing but no longer near the
                    // real stream — after a rebuffer or a pause — reconnects
                    // to the next live boundary. A pause is left alone until
                    // playback resumes.
                    if !tile.vod
                        && tile.loaded
                        && !tile.paused
                        && !tile.ended
                        && !tile.buffering
                        && tile
                            .live_seek_at
                            .is_none_or(|at| at.elapsed() >= Duration::from_secs(3))
                    {
                        if matches!(live_cue(tile, LIVE_DRIFT), Some(LiveCue::Reopen)) {
                            if tile.player.load(&tile.url).is_ok() {
                                tile.live_seek_at = Some(Instant::now());
                            } else {
                                reopen_live.push((tab_index, tile_index));
                            }
                        }
                    }

                    if tile.vod {
                        if let Some(duration) = tile.player.number("duration") {
                            if duration > 0.0 {
                                tile.duration = duration;
                            }
                        }
                        if let Some(target) = tile.pending_seek.take() {
                            if tile.loaded && tile.player.number("time-pos").is_some() {
                                if tile
                                    .player
                                    .command(&["seek", &format!("{target:.3}"), "absolute"])
                                    .is_ok()
                                {
                                    tile.position = None;
                                }
                            } else {
                                tile.pending_seek = Some(target);
                            }
                        }
                    }
                }
            }

            for (tab_index, tile_index) in reopen_live {
                let exists = self
                    .tabs
                    .get(tab_index)
                    .and_then(|tab| tab.tiles.get(tile_index))
                    .is_some();
                if exists {
                    self.restart(tab_index, tile_index, Reopen::Keep);
                }
            }

            // A rebuffer on the picture that is showing, and only while it is
            // playing: a paused picture fetches nothing, so it is not the
            // buffer's fault. One sample is not a rebuffer either — mpv drops
            // `paused-for-cache` while it tops up between segments — so the
            // stall has to last, and a player still filling its first buffer
            // is not read at all.
            if let Some(tile) = self.tabs[active].tiles.first() {
                let started = tile.started;
                let playing = tile.loaded && !tile.paused && !tile.ended;
                let stalled = tile.stalled;
                self.tabs[active]
                    .auto
                    .observe(self.poll_at, started, playing, stalled);
            }
        }

        // Watch time is what mpv actually played: if the position does not
        // advance, nothing is counted, so a pause, a rebuffer or a stall drops
        // out by itself instead of depending on the flags we happen to have
        // sampled.
        //
        // The cap per step is not the tick interval: mpv moves `time-pos` once
        // per decoded frame, so at 60 fps with a window painting faster than
        // that, a step can be larger than the time since the last tick and
        // clamping to it would throw half of every frame away. A couple of
        // seconds leaves room for that and for a tick that arrives late, while
        // a jump to the live edge after an ad break still cannot count as more
        // than that.
        //
        // The tile in focus is the one with the sound, so it is the one being
        // watched; a grid counts for the channel whose name is on the bar.
        let now = Instant::now();
        let wall = now.duration_since(self.watch_at).as_secs_f64();
        self.watch_at = now;

        if let Some(tab) = self.tabs.get_mut(active) {
            let focus = tab.focus;
            if let Some(tile) = tab.tiles.get_mut(focus) {
                let position = tile.player.number("time-pos");
                if let (Some(position), Some(previous)) = (position, tile.position) {
                    let advanced = (position - previous).clamp(0.0, wall.max(2.0));
                    let millis = (advanced * 1000.0) as u64;
                    if millis > 0 {
                        let channel = tile.channel.clone();
                        self.stats.add(&channel, millis);
                    }
                }
                tile.position = position;
            }
        }
        self.awake.set(true);

        self.adapt_quality();

        if self.debug {
            self.frames += 1;
            if self.frames.is_multiple_of(60) {
                if let Some(tab) = self.tabs.get(active) {
                    if let Some(tile) = tab.tiles.get(tab.focus) {
                        let watched: u64 = self
                            .stats
                            .rows(stats::Range::All)
                            .into_iter()
                            .find(|(channel, _)| channel == &tile.channel)
                            .map(|(_, millis)| millis)
                            .unwrap_or(0);
                        let window = ctx.input(|i| i.viewport().inner_rect).map(|rect| {
                            (rect.width().round() as i32, rect.height().round() as i32)
                        });
                        eprintln!(
                            "[rustich] window={window:?} memory={} tabs={} active={} tiles={} watch={}ms frames={} size={:?}x{:?} time={:?} idle={:?} buffering={:?} loaded={} variant={} speed={} render_error={:?}",
                            crate::mem::text(crate::mem::resident()),
                            self.tabs.len(),
                            active,
                            tab.tiles.len(),
                            watched,
                            tile.player.rendered_frames(),
                            tile.player.number("width").map(|v| v as u32),
                            tile.player.number("height").map(|v| v as u32),
                            tile.player.number("time-pos"),
                            tile.player.flag("core-idle"),
                            tile.buffering,
                            tile.loaded,
                            tile.variants
                                .get(tile.index)
                                .map(|v| v.label.clone())
                                .unwrap_or_default(),
                            tile.proxy.speed_bps() as u64,
                            tile.player.render_error(),
                        );
                    }
                }
            }
        }
    }

    /// Starts a lookup for a channel's past broadcasts.
    fn load_vods(&mut self, input: String) {
        let Some(channel) = normalize_channel(&input) else {
            self.vod_ui.error = Some("Enter a Twitch channel name or link.".into());
            return;
        };
        self.vod_ui.channel = Some(channel.clone());
        self.vod_ui.loading = Some(channel.clone());
        self.vod_ui.vods.clear();
        self.vod_ui.error = None;

        let (sender, receiver) = mpsc::channel();
        self.vod_ui.rx = Some(receiver);
        let auth = self.config.auth.clone();
        std::thread::spawn(move || {
            let token = if auth.trim().is_empty() {
                None
            } else {
                Some(auth.as_str())
            };
            let _ = sender.send(twitch::vods(&channel, token));
        });
    }

    /// Moves the past broadcast that is showing to a new place.
    fn seek_vod(&mut self, position: f64) {
        let Some(index) = self.active else {
            return;
        };
        let mut problem: Option<String> = None;
        let mut sought = false;
        if let Some(tab) = self.tabs.get_mut(index) {
            let focus = tab.focus;
            if let Some(tile) = tab.tiles.get_mut(focus) {
                if tile.vod && tile.loaded {
                    let target = position.clamp(0.0, tile.duration.max(0.0));
                    if tile.ended {
                        tile.player.set_paused(false);
                        tile.paused = false;
                    }
                    if let Err(err) = tile
                        .player
                        .command(&["seek", &format!("{target:.3}"), "absolute"])
                    {
                        problem = Some(format!("could not seek: {err}"));
                    } else {
                        tile.position = None;
                        tile.started = Instant::now();
                        tab.auto.reopened(Instant::now());
                        sought = true;
                    }
                }
            }
        }
        self.seek_drag = None;
        if sought {
            self.watch_at = Instant::now();
        }
        if let Some(problem) = problem {
            self.message(problem);
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Open(input) => self.open_tab(input),
            Action::OpenVod(channel, vod) => self.open_vod(channel, vod),
            Action::LoadVods(input) => self.load_vods(input),
            Action::Seek(position) => self.seek_vod(position),
            Action::OpenGrid(channels) => self.open_grid(channels),
            Action::Activate(index) => self.activate(index),
            Action::Home => {
                self.view = View::Watch;
                self.active = None;
                self.add_open = false;
                self.watch_at = Instant::now();
                self.sync_sound();
            }
            Action::CloseTab(index) => self.close_tab(index),
            Action::Start(index) => self.start_tab(index),
            Action::Add => {
                self.add_open = !self.add_open;
                if self.add_open {
                    self.focus_add = true;
                    self.add_input.clear();
                }
            }
            Action::Stop => {
                if let Some(index) = self.active {
                    self.stop_tab(index);
                    self.message("stopped; pick the tab to start it again");
                }
            }
            Action::GoLive => self.go_live(),
            Action::TogglePause => {
                if let Some(index) = self.active {
                    if let Some(tab) = self.tabs.get_mut(index) {
                        let focus = tab.focus;
                        if let Some(tile) = tab.tiles.get_mut(focus) {
                            let paused = !tile.paused;
                            tile.player.set_paused(paused);
                            tile.paused = paused;
                        }
                    }
                }
            }
            Action::ToggleMute => {
                self.config.muted = !self.config.muted;
                self.dirty = true;
                self.sync_sound();
            }
            Action::Volume(volume) => {
                self.config.volume = volume;
                self.dirty = true;
                self.sync_sound();
            }
            Action::Fullscreen(on) => {
                // Fullscreen and the small picture window do not mix.
                if on && self.pip {
                    return;
                }
                if on && !self.fullscreen {
                    let info = ctx.input(|i| i.viewport().clone());
                    self.window_before_full = Some(WindowState {
                        size: info.inner_rect.map(|rect| rect.size()),
                        position: info.outer_rect.map(|rect| rect.min),
                        maximized: info.maximized == Some(true),
                    });
                }
                self.fullscreen = on;
                #[cfg(windows)]
                self.windows_fullscreen(ctx, on);
                #[cfg(not(windows))]
                {
                    if !on {
                        self.window_before_full = None;
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
                }
            }
            Action::SwitchVariant(variant) => {
                if let Some(index) = self.active {
                    let focus = self.tabs.get(index).map(|tab| tab.focus).unwrap_or(0);
                    self.restart(index, focus, Reopen::Pin(variant));
                }
            }
            Action::Next(forward) => {
                if self.tabs.is_empty() {
                    return;
                }
                let count = self.tabs.len();
                let next = match (self.active, forward) {
                    (Some(current), true) => (current + 1) % count,
                    (Some(current), false) => (current + count - 1) % count,
                    (None, true) => 0,
                    (None, false) => count - 1,
                };
                self.activate(next);
            }
            Action::Panel(panel) => {
                if panel == Panel::Chat && self.config.browser_chat {
                    if self.active_is_vod() {
                        self.message("Past broadcasts do not include chat replay.");
                    } else if let Some(channel) = self.shown_channel() {
                        ctx.open_url(egui::OpenUrl::new_tab(format!(
                            "https://www.twitch.tv/popout/{channel}/chat"
                        )));
                    }
                    return;
                }
                if panel == Panel::Chat && self.config.chatterino {
                    // Chatterino is the chat, so the button opens its window
                    // rather than a column this app would never draw.
                    self.show_chat();
                    return;
                }
                // Picking the column that is already open closes it.
                self.panel = if self.panel == panel {
                    Panel::None
                } else {
                    panel
                };
            }
            Action::Chatterino => self.use_chatterino(),
            Action::TogglePip => {
                let tiles = self
                    .active
                    .and_then(|index| self.tabs.get(index))
                    .map(|tab| tab.tiles.len())
                    .unwrap_or(0);
                if !self.pip && tiles > 1 {
                    self.message("Picture-in-picture is for one channel.");
                    return;
                }

                self.pip = !self.pip;
                if self.pip {
                    // Fullscreen and a small window do not mix. Remember the
                    // geometry from before fullscreen, not the fullscreen
                    // window, so shrinking and expanding come back to where
                    // the normal window used to be.
                    if self.fullscreen {
                        self.fullscreen = false;
                        if let Some(saved) = self.window_before_full {
                            self.window_before_pip = Some((
                                saved.size.unwrap_or(egui::vec2(1040.0, 660.0)),
                                saved.position,
                                saved.maximized,
                            ));
                            #[cfg(windows)]
                            {
                                // Do not re-maximize on the way into PiP; it
                                // would ignore the small window size.
                                self.window_before_full = Some(WindowState {
                                    maximized: false,
                                    ..saved
                                });
                            }
                        }
                        #[cfg(windows)]
                        self.windows_fullscreen(ctx, false);
                        #[cfg(not(windows))]
                        {
                            self.window_before_full = None;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                        }
                    }

                    if self.window_before_pip.is_none() {
                        let info = ctx.input(|i| i.viewport().clone());
                        self.window_before_pip = Some((
                            info.inner_rect
                                .map(|rect| rect.size())
                                .unwrap_or(egui::vec2(1040.0, 660.0)),
                            info.outer_rect.map(|rect| rect.min),
                            info.maximized == Some(true),
                        ));
                    }
                    if self
                        .window_before_pip
                        .is_some_and(|(_, _, maximized)| maximized)
                    {
                        // A maximized window ignores the small size below.
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                    }

                    // The small window keeps its title bar: it is the one
                    // part of the window that is a handle, and the only way
                    // to drag it somewhere else. macOS and Windows keep their
                    // own frame throughout, so nothing is asked of them.
                    #[cfg(not(any(target_os = "macos", windows)))]
                    ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
                    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(PIP_MIN));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(PIP_SIZE));
                } else {
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::Normal,
                    ));
                    // Back to the normal window, which elsewhere has no
                    // frame; macOS and Windows keep their own.
                    #[cfg(not(any(target_os = "macos", windows)))]
                    ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                    if let Some((size, position, maximized)) = self.window_before_pip.take() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(WINDOW_MIN));
                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                        if let Some(position) = position {
                            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
                        }
                        if maximized {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                        }
                    }
                }
            }
            Action::CheckUpdates => self.check_updates(),
            Action::DownloadUpdate => self.download_update(),
            Action::OpenRelease => {
                if let Some(release) = &self.release {
                    ctx.open_url(egui::OpenUrl::new_tab(&release.page));
                }
            }
            Action::PreviewToast(channel) => {
                let channel = channel
                    .or_else(|| self.config.favorites.first().cloned())
                    .or_else(|| {
                        self.active
                            .and_then(|index| self.tabs.get(index))
                            .and_then(|tab| tab.focused().map(str::to_owned))
                    })
                    .or_else(|| self.config.recents.first().cloned())
                    .unwrap_or_else(|| "Preview".to_string());
                self.toasts.preview(channel, self.config.live_sound);
                ctx.request_repaint();
            }
            Action::PreviewSound => toast::chime(),
            Action::ClearToasts => self.toasts.clear(),
            Action::RefreshLive => {
                self.twitch_ui.refresh_at = None;
                ctx.request_repaint();
            }
            Action::ResetStats => self.stats.clear(),
            Action::Forget(channel) => {
                self.config.forget(&channel);
                self.sync_forgotten.push(channel);
                self.dirty = true;
            }
            Action::Quality(quality) => {
                self.config.quality = quality;
                self.dirty = true;
                // A different quality is a different playlist for every tile,
                // so each is brought back on the new variant, and a variant
                // picked by hand gives way to the choice just made.
                for tab_index in 0..self.tabs.len() {
                    for tile_index in 0..self.tabs[tab_index].tiles.len() {
                        if let Some(tile) = self.tabs[tab_index].tiles.get_mut(tile_index) {
                            tile.pinned = None;
                        }
                        self.restart(tab_index, tile_index, Reopen::Default);
                    }
                }
            }
            Action::BlockAds(strip) => {
                self.config.block_ads = strip;
                self.dirty = true;
                for tab in &self.tabs {
                    for tile in &tab.tiles {
                        tile.proxy.set_strip_ads(strip);
                    }
                }
            }
            Action::ToggleFavorite(input) => {
                if let Some(channel) = normalize_channel(&input).filter(|name| name.len() <= 25) {
                    if self.config.favorites.contains(&channel) {
                        self.config.favorites.retain(|name| name != &channel);
                    } else {
                        self.config.favorites.push(channel);
                    }
                    self.twitch_ui.refresh_at = None;
                    self.dirty = true;
                } else {
                    self.message("Enter a Twitch channel name or link.");
                }
            }
            Action::ForgetEverything => {
                self.sync_forgotten
                    .extend(self.config.recents.drain(..));
                self.dirty = true;
            }
            Action::AddTile(input) => {
                let Some(channel) = normalize_channel(&input) else {
                    self.message("That does not look like a channel name.");
                    return;
                };
                let Some(index) = self.active else {
                    return;
                };
                let mut added = false;
                if let Some(tab) = self.tabs.get_mut(index) {
                    if tab.grid
                        && tab.channels.len() < MAX_TILES
                        && !tab.channels.contains(&channel)
                    {
                        tab.channels.push(channel.clone());
                        tab.queue.push_back(channel);
                        self.config.multi = tab.channels.clone();
                        self.dirty = true;
                        added = true;
                    }
                }
                if added {
                    self.lookup_next(index);
                } else {
                    self.message("That grid is full, or already has it.");
                }
            }
            Action::Focus(tile) => {
                if let Some(index) = self.active {
                    if let Some(tab) = self.tabs.get_mut(index) {
                        if tile < tab.tiles.len() && tile != tab.focus {
                            tab.focus = tile;
                            if let Some(tile) = tab.tiles.get_mut(tile) {
                                tile.position = None;
                            }
                        }
                    }
                    self.sync_sound();
                    self.watch_at = Instant::now();
                }
            }
            Action::RemoveTile(tile) => {
                let Some(index) = self.active else {
                    return;
                };
                let mut one_left = false;
                let mut gone_channel: Option<String> = None;

                if let Some(tab) = self.tabs.get_mut(index) {
                    if tile < tab.tiles.len() && tab.tiles.len() > 1 {
                        let gone = tab.tiles.remove(tile);
                        gone_channel = Some(gone.channel.clone());
                        tab.channels.retain(|channel| channel != &gone.channel);
                        tab.queue.retain(|channel| channel != &gone.channel);
                        if tab.pending.as_deref() == Some(gone.channel.as_str()) {
                            tab.pending = None;
                        }
                        self.retired.push(gone);
                        // The sound goes to the neighbour, not to whatever
                        // slides into the slot.
                        if tab.focus == tile {
                            tab.focus = tile.saturating_sub(1);
                        }
                        tab.focus = tab.focus.min(tab.tiles.len() - 1);
                        one_left = tab.tiles.len() == 1;
                    }
                }
                if let Some(channel) = &gone_channel {
                    self.config.multi.retain(|name| name != channel);
                    self.dirty = true;
                }

                self.sync_sound();
                self.watch_at = Instant::now();

                if one_left {
                    if let Some(tab) = self.tabs.get_mut(index) {
                        let channel = tab
                            .tiles
                            .first()
                            .map(|tile| tile.channel.clone())
                            .unwrap_or_default();
                        tab.grid = false;
                        tab.channels = vec![channel];
                        if let Some(tile) = tab.tiles.first_mut() {
                            tile.position = None;
                        }
                    }
                    // A grid of one is a channel again: back to the full quality.
                    self.restart(index, 0, Reopen::Default);
                    self.write_tabs();
                }
            }
            Action::ReloadTile(tile) => {
                if let Some(index) = self.active {
                    self.restart(index, tile, Reopen::Keep);
                }
            }
        }
    }

    /// A short fingerprint of what is shared as settings and lists. Watch time
    /// is left out on purpose: it changes every second of playback and is sent
    /// on the interval instead of on every change.
    fn sync_prompt(&self) -> String {
        let mut out = String::new();
        for (key, value) in self.config.sync_snapshot() {
            out.push_str(&key);
            out.push('=');
            out.push_str(&value);
            out.push('\n');
        }
        for name in &self.config.favorites {
            out.push_str("favorite=");
            out.push_str(name);
            out.push('\n');
        }
        for name in &self.config.recents {
            out.push_str("recent=");
            out.push_str(name);
            out.push('\n');
        }
        for name in &self.sync_forgotten {
            out.push_str("forget=");
            out.push_str(name);
            out.push('\n');
        }
        out
    }

    /// Keeps the sync worker in step with the settings, sends a snapshot when
    /// something changed or the interval is up, and applies what comes back.
    fn tick_sync(&mut self, ctx: &egui::Context) {
        let folder = self.config.sync_folder.trim().to_string();
        if !self.config.sync_enabled || folder.is_empty() {
            self.sync.worker = None;
            self.sync.busy = false;
            self.sync.folder.clear();
            self.sync.due = None;
            self.sync.prompt.clear();
            self.sync.error = None;
            self.sync.ok_at = None;
            self.sync_forgotten.clear();
            return;
        }
        if self.sync.worker.is_none()
            || self.sync.folder != folder
            || self.sync.device != self.config.device_id
        {
            self.sync.worker = Some(sync::Worker::start(
                sync::expand_folder(&folder),
                self.config.device_id.clone(),
            ));
            self.sync.folder = folder;
            self.sync.device = self.config.device_id.clone();
            self.sync.busy = false;
            self.sync.due = None;
            self.sync.prompt.clear();
            self.sync.error = None;
            self.sync.ok_at = None;
        }

        if let Some(worker) = &self.sync.worker {
            match worker.poll() {
                Ok(Some(result)) => {
                    self.sync.busy = false;
                    self.sync.due = Some(Instant::now() + sync::INTERVAL);
                    match result {
                        Ok(outcome) => self.apply_sync(outcome),
                        Err(error) => self.sync.error = Some(error),
                    }
                }
                Ok(None) => {}
                Err(()) => {
                    self.sync.worker = None;
                    self.sync.busy = false;
                    self.sync.error = Some("Sync stopped. It will start again.".into());
                }
            }
        }
        if self.sync.worker.is_none() {
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }
        if self.sync.busy {
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }

        let prompt = self.sync_prompt();
        let local_changed = prompt != self.sync.prompt;
        let due = self
            .sync
            .due
            .is_none_or(|at| Instant::now() >= at);
        if !local_changed && !due {
            let wait = self
                .sync
                .due
                .map(|at| at.saturating_duration_since(Instant::now()))
                .unwrap_or(Duration::ZERO);
            // Wake at least once a second so the status line stays true while
            // the window is otherwise idle.
            ctx.request_repaint_after(wait.min(Duration::from_secs(1)));
            return;
        }

        let snapshot = self.local_snapshot();
        let sent = self
            .sync
            .worker
            .as_ref()
            .is_some_and(|worker| worker.send(snapshot));
        if sent {
            self.sync.busy = true;
            self.sync.prompt = prompt;
            self.sync_forgotten.clear();
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            self.sync.worker = None;
        }
    }

    fn local_snapshot(&self) -> sync::Snapshot {
        sync::Snapshot {
            settings: self.config.sync_snapshot(),
            favorites: self.config.favorites.clone(),
            recents: self.config.recents.clone(),
            forgotten: self.sync_forgotten.clone(),
            stats: self.stats.export(),
        }
    }

    /// Keeps Wi-Fi sync in step: loads a saved pairing, turns the shared
    /// document into this device's settings, and applies pairing results.
    fn tick_wifi(&mut self, ctx: &egui::Context) {
        if !self.config.sync_wifi {
            self.wifi.node = None;
            self.wifi.error = None;
            self.wifi.pair_rx = None;
            self.wifi.prompt.clear();
            self.wifi.confirm_leave = false;
            return;
        }
        if let Some(receiver) = &self.wifi.pair_rx {
            match receiver.try_recv() {
                Ok(Ok(paired)) => {
                    self.wifi.pair_rx = None;
                    self.wifi.error = None;
                    self.wifi.prompt.clear();
                    self.wifi.link_code.clear();
                    if let Some(dir) = crate::config::directory() {
                        self.wifi.node = Some(wifi::Node::paired(
                            dir,
                            self.config.device_id.clone(),
                            wifi::device_name(),
                            wifi::PORT,
                            paired,
                        ));
                    }
                }
                Ok(Err(error)) => {
                    self.wifi.pair_rx = None;
                    self.wifi.error = Some(error);
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.wifi.pair_rx = None;
                    self.wifi.error = Some("The pairing stopped unexpectedly.".into());
                }
            }
        }
        if self.wifi.node.is_none() && self.wifi.pair_rx.is_none() {
            if let Some(dir) = crate::config::directory() {
                self.wifi.node = wifi::Node::load(
                    dir,
                    self.config.device_id.clone(),
                    wifi::device_name(),
                    wifi::PORT,
                );
            }
        }
        if self.wifi.node.is_some() {
            let snapshot = self.local_snapshot();
            let outcome = self
                .wifi
                .node
                .as_ref()
                .map(|node| node.pump(&snapshot))
                .unwrap_or_default();
            self.apply_sync_outcome(outcome);
            let prompt = self.sync_prompt();
            if prompt != self.wifi.prompt {
                self.wifi.prompt = prompt;
                if let Some(node) = &self.wifi.node {
                    node.wake();
                }
            }
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// Puts the merged settings, favorites, recents and watch time in place.
    fn apply_sync(&mut self, outcome: sync::Outcome) {
        self.apply_sync_outcome(outcome);
        self.sync.error = None;
        self.sync.ok_at = Some(Instant::now());
    }

    /// Puts the merged settings, favorites, recents and watch time in place.
    fn apply_sync_outcome(&mut self, outcome: sync::Outcome) {
        let mut changed = false;
        let mut quality_changed = false;
        let mut ads_changed = None;
        let mut sound_changed = false;
        for (key, value) in &outcome.settings {
            if self.config.apply_sync(key, value) {
                changed = true;
                match key.as_str() {
                    "quality" => quality_changed = true,
                    "block_ads" => ads_changed = Some(self.config.block_ads),
                    "volume" | "muted" => sound_changed = true,
                    _ => {}
                }
            }
        }
        if let Some(strip) = ads_changed {
            for tab in &self.tabs {
                for tile in &tab.tiles {
                    tile.proxy.set_strip_ads(strip);
                }
            }
        }
        if sound_changed {
            self.sync_sound();
        }
        if quality_changed {
            // The same as picking the quality here: every tile comes back on
            // the new variant.
            for tab_index in 0..self.tabs.len() {
                for tile_index in 0..self.tabs[tab_index].tiles.len() {
                    if let Some(tile) = self.tabs[tab_index].tiles.get_mut(tile_index) {
                        tile.pinned = None;
                    }
                    self.restart(tab_index, tile_index, Reopen::Default);
                }
            }
        }
        if self.config.favorites != outcome.favorites {
            self.config.favorites = outcome.favorites;
            self.twitch_ui.refresh_at = None;
            changed = true;
        }
        if self.config.recents != outcome.recents {
            self.config.recents = outcome.recents;
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
        self.stats.set_remote(&outcome.remote_stats);
    }

    /// The Wi-Fi pairing controls under Settings · Sync.
    fn wifi_controls(&mut self, ui: &mut egui::Ui) {
        if self.wifi.pair_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    egui::RichText::new("Looking for the other device…").color(theme::MUTED),
                );
                if ui.small_button("Cancel").clicked() {
                    self.wifi.pair_rx = None;
                    self.wifi.error = None;
                }
            });
            return;
        }

        let info = self.wifi.node.as_ref().map(|node| node.info());
        match &info {
            None => {
                if ui
                    .add(theme::primary("Show a 6-digit code"))
                    .on_hover_text("This device waits for the other one with the code")
                    .clicked()
                {
                    match crate::config::directory() {
                        Some(dir) => {
                            let node = wifi::Node::host(
                                dir,
                                self.config.device_id.clone(),
                                wifi::device_name(),
                                wifi::PORT,
                            );
                            match node.show_code() {
                                Ok(_) => {
                                    self.wifi.node = Some(node);
                                    self.wifi.error = None;
                                    self.wifi.prompt.clear();
                                }
                                Err(error) => self.wifi.error = Some(error),
                            }
                        }
                        None => {
                            self.wifi.error =
                                Some("Rustich has no settings folder to keep a pairing in.".into())
                        }
                    }
                }
                ui.add_space(6.0);
                self.link_code_field(ui);
            }
            Some(info) => match &info.role {
                wifi::RoleInfo::Host { in_group } => {
                    if let Some((code, seconds)) = &info.code {
                        ui.label(
                            egui::RichText::new("Type this code on the other device")
                                .color(theme::MUTED),
                        );
                        ui.label(
                            egui::RichText::new(format!("{} {}", &code[..3], &code[3..]))
                                .size(30.0)
                                .strong()
                                .monospace()
                                .color(theme::TEXT),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "Works once, for {seconds} s more. Keep it private: anyone on this Wi-Fi who types it can sync with this device."
                            ))
                            .small()
                            .color(theme::FAINT),
                        );
                        if ui.small_button("Cancel code").clicked() {
                            if let Some(node) = &self.wifi.node {
                                node.cancel_code();
                            }
                        }
                    } else {
                        if *in_group && !info.peers.is_empty() {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Paired devices: {}",
                                    info.peers.join(", ")
                                ))
                                .small()
                                .color(theme::MUTED),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new("No device is paired with this one yet.")
                                    .small()
                                    .color(theme::MUTED),
                            );
                        }
                        if ui.button("Pair another device").clicked() {
                            if let Some(node) = &self.wifi.node {
                                match node.show_code() {
                                    Ok(_) => self.wifi.error = None,
                                    Err(error) => self.wifi.error = Some(error),
                                }
                            }
                        }
                    }
                    if let Some(at) = info.ok_at {
                        ui.label(
                            egui::RichText::new(format!("Synced {}.", elapsed_label(at.elapsed())))
                                .small()
                                .color(theme::MUTED),
                        );
                    }
                }
                wifi::RoleInfo::Peer { host, host_name } => {
                    ui.label(
                        egui::RichText::new(format!("Paired with {host_name} ({host})"))
                            .small()
                            .color(theme::MUTED),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                !info.syncing,
                                egui::Button::new(if info.syncing { "Syncing…" } else { "Sync now" }),
                            )
                            .clicked()
                        {
                            if let Some(node) = &self.wifi.node {
                                node.wake();
                            }
                        }
                        if let Some(at) = info.ok_at {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Synced {}.",
                                    elapsed_label(at.elapsed())
                                ))
                                .small()
                                .color(theme::MUTED),
                            );
                        }
                    });
                }
            },
        }
        let error = self
            .wifi
            .error
            .clone()
            .or_else(|| info.as_ref().and_then(|info| info.error.clone()));
        if let Some(error) = error {
            ui.colored_label(theme::WARN, error);
        }
        ui.label(
            egui::RichText::new(
                "Both devices stay open on the same Wi-Fi. Rustich keeps settings, favorites, recent channels and watch time the same; the Twitch token stays on each device. The sync traffic is encrypted with a key made at pairing.",
            )
            .small()
            .color(theme::FAINT),
        );
        if self.wifi.node.is_some() {
            if self.wifi.confirm_leave {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Stop syncing with this device?").color(theme::DANGER),
                    );
                    if ui.small_button("Leave").clicked() {
                        if let Some(dir) = crate::config::directory() {
                            wifi::forget(&dir);
                        }
                        self.wifi.node = None;
                        self.wifi.confirm_leave = false;
                        self.wifi.error = None;
                        self.wifi.prompt.clear();
                    }
                    if ui.small_button("Cancel").clicked() {
                        self.wifi.confirm_leave = false;
                    }
                });
            } else if ui
                .small_button("Leave")
                .on_hover_text("Forget the pairing on this device")
                .clicked()
            {
                self.wifi.confirm_leave = true;
            }
        }
    }

    /// The field for the code shown on the other device.
    fn link_code_field(&mut self, ui: &mut egui::Ui) {
        ui.label(
            egui::RichText::new("Or type the code the other device shows:")
                .small()
                .color(theme::MUTED),
        );
        let mut link = false;
        ui.horizontal_wrapped(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.wifi.link_code)
                    .hint_text("123 456")
                    .char_limit(7)
                    .desired_width(110.0),
            );
            if edit.changed() {
                self.wifi.error = None;
            }
            let code: String = self
                .wifi
                .link_code
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect();
            let ready = code.len() == 6;
            let clicked = ui
                .add_enabled(ready, theme::primary("Link"))
                .on_disabled_hover_text("Type the 6-digit code the other device shows")
                .clicked();
            let enter = ready && edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if clicked || enter {
                link = true;
            }
        });
        if link {
            let code: String = self
                .wifi
                .link_code
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect();
            let Some(dir) = crate::config::directory() else {
                self.wifi.error = Some("Rustich has no settings folder to keep a pairing in.".into());
                return;
            };
            let snapshot = self.local_snapshot();
            let (sender, receiver) = mpsc::channel();
            self.wifi.pair_rx = Some(receiver);
            self.wifi.error = None;
            let device = self.config.device_id.clone();
            let name = wifi::device_name();
            std::thread::spawn(move || {
                let result = wifi::pair(&code, &device, &name, &dir, &snapshot, wifi::PORT);
                let _ = sender.send(result);
            });
            ui.ctx().request_repaint();
        }
    }

    /// Watch time: a range, a bar chart of it, and the channels in it. Shown in
    /// the right column, on the player or on the home screen.
    fn stats_panel(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let labels: Vec<&str> = stats::Range::ALL.iter().map(|range| range.label()).collect();
        let selected = stats::Range::ALL
            .iter()
            .position(|range| *range == self.stats_range)
            .unwrap_or(0);
        if let Some(index) = theme::segmented(ui, "stats-range", &labels, selected) {
            self.stats_range = stats::Range::ALL[index];
        }

        ui.add_space(10.0);
        let buckets = self.stats.buckets(self.stats_range);
        stats_chart(ui, self.stats_range.unit(), &buckets);
        ui.collapsing("Watch time by period", |ui| {
            for (period, millis) in &buckets {
                ui.label(format!("{period}: {}", stats::format_duration(*millis)));
            }
        });

        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(format!(
                "{} watched — {}",
                stats::format_duration(self.stats.total(self.stats_range)),
                self.stats_range.hint()
            ))
            .color(theme::MUTED),
        );
        ui.add_space(6.0);

        let rows = self.stats.rows(self.stats_range);
        if rows.is_empty() {
            ui.label(egui::RichText::new("Nothing watched in this range.").color(theme::MUTED));
        } else {
            for (channel, millis) in &rows {
                egui::Sides::new().shrink_left().spacing(10.0).show(
                    ui,
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(channel).strong().color(theme::TEXT),
                            )
                            .truncate(),
                        );
                    },
                    |ui| {
                        if ui
                            .small_button("Open")
                            .on_hover_text("Open this channel as a tab")
                            .clicked()
                        {
                            *action = Some(Action::Open(channel.clone()));
                        }
                        ui.label(
                            egui::RichText::new(stats::format_duration(*millis))
                                .small()
                                .color(theme::MUTED),
                        );
                    },
                );
            }
        }

        // Deleting a record that cannot be rebuilt asks twice.
        ui.add_space(10.0);
        if self.confirm_reset {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("Delete all watch time on this device?")
                        .color(theme::DANGER),
                );
                if ui.small_button("Delete").clicked() {
                    self.confirm_reset = false;
                    *action = Some(Action::ResetStats);
                }
                if ui.small_button("Cancel").clicked() {
                    self.confirm_reset = false;
                }
            });
        } else if ui
            .small_button("Reset all")
            .on_hover_text("clear every recorded hour and day on this device")
            .clicked()
        {
            self.confirm_reset = true;
        }
        ui.label(
            egui::RichText::new(
                "Time counts while mpv plays; a pause or a rebuffer adds nothing. Hours are kept \
                 for two weeks, days for good.",
            )
            .small()
            .color(theme::FAINT),
        );
    }

    /// The debug tools, shared by the Settings button and the strip's menu
    /// that the setting turns on while a tab is watching.
    fn debug_menu(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        ui.set_min_width(220.0);
        ui.label(
            egui::RichText::new("Channel for a test alert")
                .small()
                .color(theme::MUTED),
        );
        ui.add(
            egui::TextEdit::singleline(&mut self.debug_channel)
                .hint_text("first favorite or current channel")
                .desired_width(200.0),
        );
        let channel = normalize_channel(&self.debug_channel);
        if ui.button("Show test alert").clicked() {
            *action = Some(Action::PreviewToast(channel));
            ui.close();
        }
        if ui.button("Play alert sound").clicked() {
            *action = Some(Action::PreviewSound);
            ui.close();
        }
        ui.separator();
        if ui.button("Clear alerts on screen").clicked() {
            *action = Some(Action::ClearToasts);
            ui.close();
        }
        if ui.button("Refresh live status").clicked() {
            *action = Some(Action::RefreshLive);
            ui.close();
        }
    }

    /// Shared settings form for Home and the narrow player sidebar.
    fn settings_panel(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        theme::section(ui, "PLAYBACK");
        ui.scope(|ui| {
            theme::setting(ui, "Quality", |ui| {
                let mut chosen = self.config.quality;
                egui::ComboBox::from_id_salt("settings-quality")
                    .selected_text(chosen.label())
                    .width(140.0)
                    .show_ui(ui, |ui| {
                        for quality in Quality::ALL {
                            ui.selectable_value(&mut chosen, quality, quality.label());
                        }
                    });
                if chosen != self.config.quality {
                    *action = Some(Action::Quality(chosen));
                }
            });

            theme::setting(ui, "Ads", |ui| {
                if ui
                    .checkbox(&mut self.config.block_ads, "Skip ad breaks")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("Takes effect when the stream reloads")
                    .changed()
                {
                    *action = Some(Action::BlockAds(self.config.block_ads));
                }
            });

            theme::setting(ui, "Volume", |ui| {
                ui.spacing_mut().slider_width = 130.0;
                if ui
                    .add(egui::Slider::new(&mut self.config.volume, 0.0..=100.0).suffix("%"))
                    .changed()
                {
                    self.dirty = true;
                    self.sync_sound();
                }
            });
        });

        theme::section(ui, "WINDOW");
        ui.scope(|ui| {
            theme::setting(ui, "Tabs", |ui| {
                if ui
                    .checkbox(&mut self.config.hide_tabs, "Hide tabs in fullscreen")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(
                        "Only hides tabs in fullscreen. Move the pointer to the top to show them.",
                    )
                    .changed()
                {
                    self.dirty = true;
                }
            });
        });

        theme::section(ui, "CHAT");
        ui.scope(|ui| {
            theme::setting(ui, "Chat destination", |ui| {
                if ui.checkbox(&mut self.config.browser_chat, "Official Twitch chat in browser").changed() {
                    self.dirty = true;
                    if self.config.browser_chat {
                        self.config.chatterino = false;
                        self.chats.clear();
                    }
                }
                if self.config.browser_chat {
                    ui.label("Press C to open Twitch. Sign in and enable 7TV in your default browser.");
                    return;
                }
                if ui
                    .checkbox(&mut self.config.chatterino, "Use Chatterino")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("C opens the chat in its own window instead of this column")
                    .changed()
                {
                    self.dirty = true;
                    *action = Some(Action::Chatterino);
                }
            });

            theme::setting(ui, "Path", |ui| {
                let (hint, hover) = if cfg!(target_os = "macos") {
                    (
                        "Chatterino.app, if it is elsewhere",
                        "Leave empty to use the Chatterino app installed in Applications",
                    )
                } else if cfg!(windows) {
                    (
                        "chatterino.exe, if it is elsewhere",
                        "Its installer puts nothing on the PATH; leave this empty unless it was installed somewhere else",
                    )
                } else {
                    (
                        "path to chatterino, if it is elsewhere",
                        "Leave this empty to use chatterino from the PATH",
                    )
                };
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.config.chatterino_path)
                            .hint_text(hint)
                            .desired_width(180.0),
                    )
                    .on_hover_text(hover)
                    .changed()
                {
                    self.dirty = true;
                }
            });

            theme::setting(ui, "Emotes", |ui| {
                if ui
                    .checkbox(&mut self.config.animate_emotes, "Animate them")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("7TV and BTTV emotes move instead of holding still")
                    .changed()
                {
                    self.dirty = true;
                }
            });

            theme::setting(ui, "New lines", |ui| {
                if ui
                    .checkbox(&mut self.config.animate_messages, "Fade in")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .changed()
                {
                    self.dirty = true;
                }
            });
        });

        theme::section(ui, "SYNC");
        ui.scope(|ui| {
            theme::setting(ui, "Wi-Fi", |ui| {
                let mut on = self.config.sync_wifi;
                if ui
                    .checkbox(&mut on, "Sync over Wi-Fi on this network")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(
                        "Pairs this device with another one on the same Wi-Fi. No account and no server.",
                    )
                    .changed()
                {
                    self.config.sync_wifi = on;
                    if on {
                        self.config.sync_enabled = false;
                    } else {
                        self.wifi.node = None;
                        self.wifi.pair_rx = None;
                        self.wifi.error = None;
                    }
                    self.dirty = true;
                }
            });
            if self.config.sync_wifi {
                self.wifi_controls(ui);
            }

            theme::setting(ui, "Folder sync", |ui| {
                let mut on = self.config.sync_enabled;
                if ui
                    .checkbox(&mut on, "Sync through a shared folder")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(
                        "Keeps settings, favorites, recent channels and watch time the same through a folder your devices already share",
                    )
                    .changed()
                {
                    self.config.sync_enabled = on;
                    if on {
                        self.config.sync_wifi = false;
                        self.wifi.node = None;
                        self.wifi.pair_rx = None;
                    }
                    self.dirty = true;
                }
            });
            if self.config.sync_enabled {
                theme::setting(ui, "Folder", |ui| {
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.config.sync_folder)
                                .hint_text("path to a folder every device can see")
                                .desired_width(180.0),
                        )
                        .changed()
                    {
                        self.dirty = true;
                    }
                });
                if self.config.sync_folder.trim().is_empty() {
                    ui.label(
                        egui::RichText::new("Enter the shared folder's path to start syncing.")
                            .small()
                            .color(theme::MUTED),
                    );
                }
                ui.label(
                    egui::RichText::new(
                        "Point every device at the same folder in OneDrive, Dropbox, Google Drive, a network share or any folder that copies between computers. The Twitch token and the window size stay on each device.",
                    )
                    .small()
                    .color(theme::FAINT),
                );
                if let Some(error) = &self.sync.error {
                    ui.colored_label(theme::WARN, error);
                } else if let Some(at) = self.sync.ok_at {
                    ui.label(
                        egui::RichText::new(format!("Synced {}.", elapsed_label(at.elapsed())))
                            .small()
                            .color(theme::MUTED),
                    );
                } else if !self.config.sync_folder.trim().is_empty() {
                    ui.label(
                        egui::RichText::new(if self.sync.busy {
                            "Syncing…"
                        } else {
                            "Waiting for the first sync…"
                        })
                        .small()
                        .color(theme::MUTED),
                    );
                }
            }
        });

        theme::section(ui, "ACCOUNT");
        self.twitch_ui.account_controls(ui, true);
        ui.scope(|ui| {
            theme::setting(ui, "Playback token", |ui| {
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.config.auth)
                            .password(true)
                            .hint_text("Twitch OAuth token, optional")
                            .desired_width(180.0),
                    )
                    .on_hover_text("Turbo and subscribers are served fewer ads by Twitch itself")
                    .changed()
                {
                    self.dirty = true;
                }
            });
        });
        if let Some(notice) = self.config.auth_storage_notice() {
            ui.label(egui::RichText::new(notice).color(theme::WARN));
        }

        theme::section(ui, "LIVE ALERTS");
        ui.scope(|ui| {
            theme::setting(ui, "Alerts", |ui| {
                if ui
                    .checkbox(
                        &mut self.config.live_alerts,
                        "Toast when a channel goes live",
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("Your Twitch follows and Rustich favorites, while signed in")
                    .changed()
                {
                    self.dirty = true;
                }
            });

            theme::setting(ui, "Position", |ui| {
                let mut position = self.config.toast_position;
                egui::ComboBox::from_id_salt("settings-toast-position")
                    .selected_text(position.label())
                    .width(140.0)
                    .show_ui(ui, |ui| {
                        for option in toast::Position::ALL {
                            ui.selectable_value(&mut position, option, option.label());
                        }
                    });
                if position != self.config.toast_position {
                    self.config.toast_position = position;
                    self.dirty = true;
                }
            });

            theme::setting(ui, "Sound", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(&mut self.config.live_sound, "Play a sound")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .changed()
                    {
                        self.dirty = true;
                    }
                    if ui.small_button("Test alert").clicked() {
                        *action = Some(Action::PreviewToast(None));
                    }
                });
            });
        });

        theme::section(ui, "UPDATES");
        ui.scope(|ui| {
            theme::setting(ui, "Updates", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(&mut self.config.auto_update, "Check for updates")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .changed()
                    {
                        self.dirty = true;
                    }
                    let checking = self.update_rx.is_some();
                    if ui
                        .add_enabled(
                            !checking,
                            egui::Button::new(if checking { "Checking…" } else { "Check now" })
                                .small(),
                        )
                        .on_disabled_hover_text("Checking for a newer version…")
                        .clicked()
                    {
                        *action = Some(Action::CheckUpdates);
                    }
                });
            });
        });

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(&self.update_status)
                .small()
                .color(theme::MUTED),
        );

        let newer = self
            .release
            .as_ref()
            .map(|release| update::newer(&release.version, update::current()))
            .unwrap_or(false);
        if newer {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let downloading = self.download_rx.is_some();
                let label = if downloading {
                    let done = self.download_progress.load(Ordering::Relaxed);
                    if self.download_total > 0 {
                        format!(
                            "Downloading… {}%",
                            (done.min(self.download_total) * 100 / self.download_total)
                        )
                    } else {
                        "Downloading…".to_string()
                    }
                } else {
                    "Download and install".to_string()
                };
                if self
                    .release
                    .as_ref()
                    .map(|release| release.asset.is_some())
                    .unwrap_or(false)
                    && ui
                        .add_enabled(!downloading, theme::primary(&label))
                        .on_disabled_hover_text("Downloading the new build…")
                        .clicked()
                {
                    *action = Some(Action::DownloadUpdate);
                }
                if ui.button("Release page").clicked() {
                    *action = Some(Action::OpenRelease);
                }
            });
        }

        // Debug is for when something is wrong, so it sits last.
        theme::section(ui, "DEBUG");
        ui.scope(|ui| {
            theme::setting(ui, "Menu", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(&mut self.config.debug_menu, "Show while watching")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(
                            "Puts a Debug menu in the tab strip while a tab is watching; kept next time",
                        )
                        .changed()
                    {
                        self.dirty = true;
                    }
                    ui.menu_button("Debug menu", |ui| self.debug_menu(ui, action))
                        .response
                        .on_hover_text("Test alerts, the sound, and the live check");
                });
            });
        });
        ui.add_space(12.0);
        ui.label(
            egui::RichText::new(format!("Settings are kept in {}", config_hint()))
                .small()
                .color(theme::FAINT),
        );
    }

    // ------------------------------------------------------------ the strip

    /// The tab strip, the plus, and the line under them. It is above everything,
    /// on the home screen too, the way a browser has it.
    fn ui_strip(&mut self, ctx: &egui::Context, action: &mut Option<Action>) {
        let message = self
            .message
            .as_ref()
            .filter(|_| self.message_at.elapsed() < MESSAGE_FOR)
            .cloned();

        // The strip floats over the picture instead of taking a row of its own,
        // and slides away when the pointer is elsewhere: a strip of channel
        // names is the one thing here that never changes, and a picture that
        // never changes is what burns into a screen.
        let content = ctx.content_rect();
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        let near_top = pointer
            .map(|pos| pos.y <= content.top() + STRIP_REACH)
            .unwrap_or(false);
        let holding = pointer
            .map(|pos| {
                self.strip_rect
                    .is_some_and(|rect| rect.expand(8.0).contains(pos))
            })
            .unwrap_or(false);
        let recently = self.strip_at.elapsed() < STRIP_HOLD;

        let target = if !self.config.hide_tabs
            || !self.fullscreen
            || self.active.is_none()
            || ctx.egui_wants_keyboard_input()
            || egui::Popup::is_any_open(ctx)
            || near_top
            || holding
            || recently
            || self.add_open
            || message.is_some()
        {
            1.0
        } else {
            0.0
        };

        let step = ctx.input(|i| i.stable_dt).clamp(0.0, 0.1) / CHROME_FADE;
        self.strip = if self.strip < target {
            (self.strip + step).min(target)
        } else {
            (self.strip - step).max(target)
        };
        if self.strip != target {
            ctx.request_repaint();
        } else if recently {
            // Nothing else will ask for a frame once the moment is over, and
            // that frame is what puts the strip away again.
            ctx.request_repaint_after(STRIP_HOLD.saturating_sub(self.strip_at.elapsed()));
        }

        if self.strip <= 0.001 {
            self.strip_rect = None;
            self.ui_add(ctx, action);
            return;
        }

        let slide = (1.0 - self.strip) * STRIP_SLIDE;
        let mut start_update = false;
        let update_version = self
            .release
            .as_ref()
            .filter(|release| update::newer(&release.version, update::current()))
            .map(|release| release.version.clone());
        let update_downloading = self.download_rx.is_some();
        let update_percent = if update_downloading && self.download_total > 0 {
            let done = self.download_progress.load(Ordering::Relaxed);
            Some((done.min(self.download_total) * 100 / self.download_total).to_string())
        } else {
            None
        };

        egui::Area::new(egui::Id::unique("rustich-strip"))
            .fixed_pos(egui::pos2(content.left(), content.top() - slide))
            .order(egui::Order::Foreground)
            .interactable(self.strip > 0.4)
            .show(ctx, |ui| {
                ui.set_width(content.width());
                ui.multiply_opacity(self.strip);

                // The strip's own empty space is the title bar: pressing
                // there and dragging moves the window, which has no frame of
                // its own to be dragged by. A button or a tab under the
                // pointer is added after this and takes its own press.
                let drag_rect = self.strip_rect.unwrap_or_else(|| ui.max_rect());
                let drag = ui.interact(
                    drag_rect,
                    egui::Id::unique("rustich-strip-drag"),
                    egui::Sense::click_and_drag(),
                );
                if drag.hovered() && ui.input(|i| i.pointer.primary_pressed()) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }

                // On macOS the window's buttons float over the top-left of the
                // content and are centred 16 points down; every control in the
                // strip is 28 high with 2 points above and below, so the strip
                // is 32 high and they line up with the window's own buttons.
                let margin = if self.fullscreen {
                    egui::Margin::symmetric(8, 2)
                } else {
                    egui::Margin {
                        left: 8 + WINDOW_BUTTONS,
                        right: 8,
                        top: 2,
                        bottom: 2,
                    }
                };

                let panel = egui::Frame::NONE
                    .fill(theme::BACKGROUND)
                    .inner_margin(margin)
                    .show(ui, |ui| {
                        let message_max = (content.width() * 0.35).clamp(120.0, 280.0);
                        egui::Sides::new()
                            .height(STRIP_CONTROL)
                            .spacing(10.0)
                            .shrink_left()
                            .show(
                                ui,
                                |ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                                    let home_selected =
                                        self.active.is_none() && self.view == View::Watch;
                                    if Self::strip_icon_button(
                                        ui,
                                        home_selected,
                                        "Home",
                                        |painter, rect, color| {
                                            icons::paint(
                                                painter,
                                                egui::Rect::from_center_size(
                                                    rect.center(),
                                                    egui::vec2(16.0, 16.0),
                                                ),
                                                Icon::Home,
                                                color,
                                            );
                                        },
                                    )
                                    .clicked()
                                    {
                                        *action = Some(Action::Home);
                                    }
                                    if Self::strip_icon_button(
                                        ui,
                                        self.add_open,
                                        "Open a new channel tab",
                                        |painter, rect, color| {
                                            icons::paint(
                                                painter,
                                                egui::Rect::from_center_size(
                                                    rect.center(),
                                                    egui::vec2(16.0, 16.0),
                                                ),
                                                Icon::Plus,
                                                color,
                                            );
                                        },
                                    )
                                    .clicked()
                                    {
                                        *action = Some(Action::Add);
                                    }
                                    if self.config.debug_menu && self.active.is_some() {
                                        let debug = Self::strip_text_button(ui, "Debug", false)
                                            .on_hover_text(
                                                "Test alerts, the sound, and the live check",
                                            );
                                        let _ = egui::Popup::menu(&debug)
                                            .show(|ui| self.debug_menu(ui, action));
                                    }
                                    if !self.tabs.is_empty() {
                                        ui.add_space(4.0);
                                        let (divider, _) = ui.allocate_exact_size(
                                            egui::vec2(1.0, 16.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            divider,
                                            egui::CornerRadius::same(1),
                                            theme::HAIRLINE,
                                        );
                                        ui.add_space(2.0);
                                    }
                                    let room = ui.available_width().max(1.0);
                                    egui::ScrollArea::horizontal()
                                        .id_salt("rustich-tab-scroll")
                                        .max_width(room)
                                        .max_height(STRIP_CONTROL)
                                        .scroll_bar_visibility(
                                            egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                        )
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing =
                                                    egui::vec2(4.0, 0.0);
                                                for index in 0..self.tabs.len() {
                                                    self.tab_button(ui, index, action);
                                                }
                                            });
                                        });
                                },
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if let Some(version) = update_version.as_deref() {
                                        let label = if update_downloading {
                                            match update_percent {
                                                Some(pct) => format!("Updating… {pct}%"),
                                                None => "Updating…".to_string(),
                                            }
                                        } else {
                                            format!("Update {version}")
                                        };
                                        if ui
                                            .add_enabled(
                                                !update_downloading,
                                                theme::primary(&label),
                                            )
                                            .on_hover_text(format!(
                                                "Download Rustich {version}, restart and update"
                                            ))
                                            .clicked()
                                        {
                                            start_update = true;
                                        }
                                    }
                                    if let Some(message) = &message {
                                        ui.ctx()
                                            .request_repaint_after(Duration::from_millis(500));
                                        ui.set_max_width(message_max);
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(message)
                                                    .small()
                                                    .color(theme::MUTED),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(message);
                                        let (dot, _) = ui.allocate_exact_size(
                                            egui::vec2(7.0, 7.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().circle_filled(
                                            dot.center(),
                                            3.5,
                                            theme::WARN,
                                        );
                                    }
                                },
                            );
                    });

                let strip_rect = panel.response.rect;
                ui.painter().hline(
                    strip_rect.x_range(),
                    strip_rect.bottom(),
                    egui::Stroke::new(1.0, theme::HAIRLINE),
                );
                self.strip_rect = Some(strip_rect);
            });
        if start_update {
            *action = Some(Action::DownloadUpdate);
        }

        self.ui_add(ctx, action);
    }

    /// A quiet icon button for the tab strip: 28 square, like every other strip
    /// control, with a soft fill on hover and the selected card treatment.
    fn strip_icon_button(
        ui: &mut egui::Ui,
        selected: bool,
        tooltip: &str,
        paint: impl FnOnce(&egui::Painter, egui::Rect, egui::Color32),
    ) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(STRIP_CONTROL, STRIP_CONTROL),
            egui::Sense::click(),
        );
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tooltip);
        let hovered = response.hovered();
        let radius = egui::CornerRadius::same(8);
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, radius, theme::CARD);
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.0, theme::HAIRLINE),
                egui::StrokeKind::Inside,
            );
        } else if hovered {
            painter.rect_filled(rect, radius, theme::CONTROL);
        }
        paint(
            painter,
            rect,
            if selected || hovered {
                theme::TEXT
            } else {
                theme::MUTED
            },
        );
        response
    }

    /// A quiet pill button for the top bar and the home header, the same
    /// height as a tab.
    fn strip_text_button(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
        let font = egui::FontId::proportional(13.0);
        let text_width = ui
            .painter()
            .layout_no_wrap(label.to_owned(), font.clone(), theme::MUTED)
            .size()
            .x;
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(text_width + 20.0, STRIP_CONTROL),
            egui::Sense::click(),
        );
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let hovered = response.hovered();
        let radius = egui::CornerRadius::same(8);
        if selected {
            ui.painter().rect_filled(rect, radius, theme::CARD);
            ui.painter().rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.0, theme::HAIRLINE),
                egui::StrokeKind::Inside,
            );
        } else if hovered {
            ui.painter().rect_filled(rect, radius, theme::CONTROL);
        }
        let color = if selected || hovered {
            theme::TEXT
        } else {
            theme::MUTED
        };
        let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, color);
        response
    }

    /// One tab: a pill the same height as every other strip control, with a
    /// dot for what it is doing, its name, and a way to close it.
    fn tab_button(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        action: &mut Option<Action>,
    ) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let title = tab.title();
        let tooltip = if let Some(vod) = &tab.vod {
            vod.title.clone()
        } else if tab.grid {
            tab.channels.join(", ")
        } else {
            title.clone()
        };
        let state = tab.state();
        let selected = self.active == Some(index);

        let font = egui::FontId::proportional(13.0);
        let natural = ui
            .painter()
            .layout_no_wrap(title.clone(), font.clone(), theme::MUTED)
            .size()
            .x;
        let max_title = 148.0;
        let title_width = natural.min(max_title);
        let pad_left = 10.0;
        let dot = 6.0;
        let gap = 6.0;
        let close_size = 18.0;
        let pad_right = 4.0;
        let width = pad_left + dot + gap + title_width + gap + close_size + pad_right;
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(width, STRIP_CONTROL),
            egui::Sense::click(),
        );
        let close_rect = egui::Rect::from_center_size(
            egui::pos2(rect.right() - pad_right - close_size * 0.5, rect.center().y),
            egui::vec2(close_size, close_size),
        );
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let hovered = ui.rect_contains_pointer(rect);
        let over_close = pointer.is_some_and(|pos| close_rect.contains(pos));
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let response = if over_close {
            response
        } else {
            response.on_hover_text(tooltip)
        };

        let radius = egui::CornerRadius::same(8);
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, radius, theme::CARD);
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.0, theme::HAIRLINE),
                egui::StrokeKind::Inside,
            );
            let bar = (rect.width() - 24.0).clamp(16.0, 36.0);
            painter.rect_filled(
                egui::Rect::from_center_size(
                    egui::pos2(rect.center().x, rect.bottom() - 3.0),
                    egui::vec2(bar, 2.0),
                ),
                egui::CornerRadius::same(1),
                theme::ACCENT,
            );
        } else if hovered {
            painter.rect_filled(rect, radius, theme::CONTROL);
        }

        let dot_center = egui::pos2(rect.left() + pad_left + dot * 0.5, rect.center().y);
        painter.circle_filled(dot_center, dot * 0.5, state);

        let text_color = if selected || hovered {
            theme::TEXT
        } else {
            theme::MUTED
        };
        let mut job = egui::text::LayoutJob::single_section(
            title,
            egui::TextFormat {
                font_id: font,
                color: text_color,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: max_title,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = painter.layout_job(job);
        painter.galley(
            egui::pos2(
                rect.left() + pad_left + dot + gap,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            text_color,
        );

        // The close button sits at the right, inside the pill; it is always
        // there so a tab's width does not jump when the pointer arrives.
        let close_response = ui
            .interact(
                close_rect,
                egui::Id::unique(("rustich-tab-close", index)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Close tab");
        let close_hovered = close_response.hovered();
        let close_color = if close_hovered {
            theme::TEXT
        } else if selected || hovered {
            theme::MUTED
        } else {
            theme::FAINT
        };
        if close_hovered {
            ui.painter().rect_filled(
                close_rect,
                egui::CornerRadius::same(5),
                theme::CONTROL_HOVER,
            );
        }
        let center = close_rect.center();
        let arm = 3.0;
        let stroke = egui::Stroke::new(1.4, close_color);
        ui.painter().line_segment(
            [
                egui::pos2(center.x - arm, center.y - arm),
                egui::pos2(center.x + arm, center.y + arm),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                egui::pos2(center.x - arm, center.y + arm),
                egui::pos2(center.x + arm, center.y - arm),
            ],
            stroke,
        );

        if selected && self.scroll_strip == Some(index) {
            response.scroll_to_me(Some(egui::Align::Center));
            self.scroll_strip = None;
        }

        if close_response.clicked() {
            *action = Some(Action::CloseTab(index));
        } else if response.clicked() {
            *action = Some(Action::Activate(index));
        }
    }

    /// The plus's field: a channel as a new tab, or one more picture in the
    /// grid that is showing.
    fn ui_add(&mut self, ctx: &egui::Context, action: &mut Option<Action>) {
        if !self.add_open {
            return;
        }

        let grid = self
            .active
            .and_then(|index| self.tabs.get(index))
            .map(|tab| tab.grid && tab.channels.len() < MAX_TILES)
            .unwrap_or(false);

        let mut close = false;
        let mut open = false;
        let mut add = false;

        // Under the strip, aligned after the macOS window buttons so it does
        // not pop up directly over the traffic lights.
        let top = self.strip_rect.map_or(TAB_HEIGHT, |rect| rect.bottom()) + 4.0;
        let left = 8.0 + if self.fullscreen {
            0.0
        } else {
            WINDOW_BUTTONS as f32
        };
        let popup = egui::Area::new(egui::Id::unique("rustich-add"))
            .fixed_pos(egui::pos2(left, top))
            .order(egui::Order::Foreground)
            .constrain_to(ctx.content_rect())
            .show(ctx, |ui| {
                let card = theme::card().shadow(ui.style().visuals.window_shadow);
                card.show(ui, |ui| {
                    ui.set_width(320.0);
                    theme::card_title(
                        ui,
                        if grid {
                            "Open a channel, or add it to the grid"
                        } else {
                            "Open a channel"
                        },
                    );

                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.add_input)
                            .hint_text("channel or twitch.tv/channel")
                            .desired_width(f32::INFINITY),
                    );
                    if std::mem::take(&mut self.focus_add) {
                        edit.request_focus();
                    }
                    let ready = normalize_channel(&self.add_input).is_some();
                    let enter =
                        ready && edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(ready, theme::primary("Open"))
                            .on_disabled_hover_text("Enter a Twitch channel name or link")
                            .clicked()
                            || enter
                        {
                            open = true;
                        }
                        if grid
                            && ui
                                .add_enabled(ready, egui::Button::new("Add to grid"))
                                .on_disabled_hover_text("Enter a Twitch channel name or link")
                                .clicked()
                        {
                            add = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                });
            });

        if open || add {
            if let Some(name) = normalize_channel(&self.add_input) {
                *action = Some(if open {
                    Action::Open(name)
                } else {
                    Action::AddTile(name)
                });
                close = true;
            } else {
                self.message("Enter a Twitch channel name or link.");
            }
        }
        close |= ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if ctx.input(|i| i.pointer.primary_clicked()) {
            if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                let in_strip = self
                    .strip_rect
                    .is_some_and(|rect| rect.contains(pos));
                if !popup.response.rect.contains(pos) && !in_strip {
                    close = true;
                }
            }
        }
        if close {
            self.add_open = false;
        }
    }

    /// The row at the top of the Watch screen: the last few channels watched,
    /// each a small player, muted. A click opens the channel.
    fn preview_screen(&self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        if self.previews.is_empty() {
            return;
        }

        theme::card().show(ui, |ui| {
            theme::card_title(ui, "Recently watched");
            ui.add_space(10.0);

            let gap = 12.0;
            let count = self.previews.len() as f32;
            let room = ui.available_width().max(1.0);
            let max_w = if self.previews.len() == 1 {
                420.0
            } else {
                320.0
            };
            let width = ((room - gap * (count - 1.0)) / count.max(1.0))
                .min(max_w)
                .max(96.0);
            let height = (width * 9.0 / 16.0).round();
            let label_height = 44.0;

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for preview in &self.previews {
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(width, height + label_height),
                        egui::Sense::click(),
                    );
                    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if response.clicked() {
                        *action = Some(Action::Open(preview.channel.clone()));
                    }

                    let thumb = egui::Rect::from_min_size(rect.min, egui::vec2(width, height));
                    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                    painter.rect_filled(thumb, egui::CornerRadius::ZERO, theme::BACKGROUND);
                    if let Some(tile) = &preview.tile {
                        painter.add(egui::PaintCallback {
                            rect: thumb,
                            callback: tile.callback.clone(),
                        });
                    }
                    let stroke = if response.hovered() {
                        egui::Stroke::new(1.5, theme::ACCENT_LIGHT)
                    } else {
                        egui::Stroke::new(1.0, theme::HAIRLINE)
                    };
                    painter.rect_stroke(
                        thumb,
                        egui::CornerRadius::ZERO,
                        stroke,
                        egui::StrokeKind::Inside,
                    );

                    let name_color = if response.hovered() {
                        theme::ACCENT_LIGHT
                    } else {
                        theme::TEXT
                    };
                    let mut name = egui::text::LayoutJob::single_section(
                        preview.channel.clone(),
                        egui::TextFormat {
                            font_id: egui::FontId::proportional(13.5),
                            color: name_color,
                            ..Default::default()
                        },
                    );
                    name.wrap = egui::text::TextWrapping {
                        max_width: (width - 2.0).max(1.0),
                        max_rows: 1,
                        break_anywhere: true,
                        overflow_character: Some('…'),
                    };
                    let name = painter.layout_job(name);
                    painter.galley(
                        egui::pos2(rect.left(), thumb.bottom() + 8.0),
                        name,
                        name_color,
                    );

                    let state = match (&preview.tile, &preview.note) {
                        (_, Some(note)) => Some(note.as_str()),
                        (Some(tile), None) if !tile.loaded => Some("loading…"),
                        (None, None) => Some("loading…"),
                        _ => None,
                    };
                    if let Some(state) = state {
                        let mut note = egui::text::LayoutJob::single_section(
                            state.to_string(),
                            egui::TextFormat {
                                font_id: egui::FontId::proportional(12.0),
                                color: theme::FAINT,
                                ..Default::default()
                            },
                        );
                        note.wrap = egui::text::TextWrapping {
                            max_width: (width - 2.0).max(1.0),
                            max_rows: 1,
                            break_anywhere: true,
                            overflow_character: Some('…'),
                        };
                        let note = painter.layout_job(note);
                        painter.galley(
                            egui::pos2(rect.left(), thumb.bottom() + 26.0),
                            note,
                            theme::FAINT,
                        );
                    }
                }
            });
        });
        ui.add_space(14.0);
    }

    // ------------------------------------------------------------- the home

    fn ui_home(&mut self, root: &mut egui::Ui, action: &mut Option<Action>) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::BACKGROUND))
            .show(root, |ui| {
                // A short window scrolls, rather than cutting the column off.
                egui::ScrollArea::vertical()
                    .id_salt("rustich-home")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // The strip floats over the top of the window, so the
                        // heading steps down while it is there rather than
                        // sitting behind it.
                        ui.add_space(self.strip_rect.map_or(28.0, |rect| rect.height() + 16.0));

                        // Keep the main actions in one centered column.
                        let available = ui.available_width();
                        let wide = available >= 960.0;
                        let width = if wide {
                            860.0
                        } else {
                            (available - 36.0).clamp(300.0, 680.0)
                        };
                        let margin = ((available - width) / 2.0).max(18.0);

                        ui.horizontal(|ui| {
                            ui.add_space(margin);
                            ui.vertical(|ui| {
                                ui.set_width(width);
                                self.header(ui);
                                ui.add_space(20.0);

                                match self.view {
                                    View::Stats => {
                                        theme::card().show(ui, |ui| {
                                            theme::card_title(ui, "Watch time");
                                            ui.add_space(6.0);
                                            self.stats_panel(ui, action);
                                        });
                                    }
                                    View::Settings => self.settings_card(ui, action),
                                    View::Watch => {
                                        self.watch_open_card(ui, action);
                                        ui.add_space(14.0);
                                        self.preview_screen(ui, action);
                                        self.following_screen(ui, action);
                                        ui.add_space(14.0);
                                        if ui.available_width() >= 660.0 {
                                            ui.columns(2, |columns| {
                                                self.recents_card(&mut columns[0], action);
                                                self.multi_card(&mut columns[1], action);
                                            });
                                        } else {
                                            self.recents_card(ui, action);
                                            ui.add_space(14.0);
                                            self.multi_card(ui, action);
                                        }
                                    }
                                }
                            });
                        });
                        ui.add_space(32.0);
                    });
            });
    }

    /// The top of the home column: the name and the three views.
    fn header(&mut self, ui: &mut egui::Ui) {
        let mut chosen: Option<View> = None;
        egui::Sides::new().height(34.0).spacing(12.0).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (mark, _) =
                    ui.allocate_exact_size(egui::vec2(30.0, 30.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(mark, egui::CornerRadius::same(9), theme::ACCENT);
                icons::paint(
                    ui.painter(),
                    egui::Rect::from_center_size(mark.center(), egui::vec2(13.0, 13.0)),
                    Icon::Play,
                    theme::ON_ACCENT,
                );
                ui.label(
                    egui::RichText::new("Rustich")
                        .size(theme::TITLE)
                        .strong()
                        .color(theme::TEXT),
                );
            },
            |ui| {
                let labels = ["Watch", "Stats", "Settings"];
                let selected = match self.view {
                    View::Watch => 0,
                    View::Stats => 1,
                    View::Settings => 2,
                };
                if let Some(index) = theme::segmented(ui, "home-nav", &labels, selected) {
                    chosen = Some(match index {
                        0 => View::Watch,
                        1 => View::Stats,
                        _ => View::Settings,
                    });
                }
            },
        );
        if let Some(view) = chosen {
            self.view = view;
        }
    }

    /// The home screen's open card: one field for a live channel, and the same
    /// card switched to past broadcasts instead of a second field below it.
    fn watch_open_card(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let mut chosen: Option<OpenTab> = None;
        theme::card().show(ui, |ui| {
            egui::Sides::new().show(
                ui,
                |ui| {
                    theme::card_title(
                        ui,
                        if self.open_tab == OpenTab::Vods {
                            "Past broadcasts"
                        } else {
                            "Watch a channel"
                        },
                    );
                },
                |ui| {
                    let labels = ["Live", "Past broadcasts"];
                    let selected = if self.open_tab == OpenTab::Vods { 1 } else { 0 };
                    if let Some(index) = theme::segmented(ui, "open-tab", &labels, selected) {
                        chosen = Some(if index == 0 {
                            OpenTab::Live
                        } else {
                            OpenTab::Vods
                        });
                    }
                },
            );
            ui.add_space(10.0);

            match self.open_tab {
                OpenTab::Live => self.open_live_field(ui, action),
                OpenTab::Vods => self.open_vod_field(ui, action),
            }
        });
        if let Some(tab) = chosen {
            self.open_tab = tab;
        }
    }

    fn open_live_field(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let mut submit = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ready = normalize_channel(&self.channel_input).is_some();
            if ui
                .add_enabled(ready, theme::primary("Open"))
                .on_disabled_hover_text("Enter a channel name or twitch.tv link")
                .clicked()
            {
                submit = true;
            }
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.channel_input)
                    .hint_text("Channel name or twitch.tv/channel")
                    .desired_width(f32::INFINITY),
            );
            if ready && edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
        });
        if submit {
            *action = Some(Action::Open(self.channel_input.clone()));
        }
    }

    fn open_vod_field(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let mut submit = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ready = normalize_channel(&self.vod_ui.channel_input).is_some()
                && self.vod_ui.loading.is_none();
            let clicked = ui
                .add_enabled(ready, egui::Button::new("Show VODs"))
                .on_disabled_hover_text(if self.vod_ui.loading.is_some() {
                    "Loading past broadcasts…"
                } else {
                    "Enter a channel name or twitch.tv link"
                })
                .clicked();
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.vod_ui.channel_input)
                    .hint_text("Channel name or twitch.tv/channel")
                    .desired_width(f32::INFINITY),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if clicked || (ready && enter) {
                submit = true;
            }
        });
        if submit {
            *action = Some(Action::LoadVods(self.vod_ui.channel_input.clone()));
        }

        if let Some(channel) = &self.vod_ui.loading {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    egui::RichText::new(format!("Loading past broadcasts for {channel}…"))
                        .color(theme::MUTED),
                );
            });
        }
        if let Some(error) = &self.vod_ui.error {
            ui.add_space(8.0);
            ui.colored_label(theme::WARN, error);
        } else if self.vod_ui.loading.is_none() {
            if let Some(channel) = &self.vod_ui.channel {
                if self.vod_ui.vods.is_empty() {
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(format!("No past broadcasts found for {channel}."))
                            .small()
                            .color(theme::FAINT),
                    );
                } else {
                    ui.add_space(12.0);
                    let total = self.vod_ui.vods.len();
                    egui::ScrollArea::vertical()
                        .id_salt("rustich-home-vods")
                        .max_height(360.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (index, vod) in self.vod_ui.vods.iter().enumerate() {
                                let meta = format!(
                                    "{} · {} · {} views",
                                    vod_date_text(&vod.published_at),
                                    vod_length_text(vod.duration_secs),
                                    group_digits(vod.views)
                                );
                                egui::Frame::NONE
                                    .fill(theme::SURFACE)
                                    .corner_radius(egui::CornerRadius::same(
                                        theme::RADIUS_MEDIUM,
                                    ))
                                    .inner_margin(egui::Margin::symmetric(12, 10))
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        egui::Sides::new().shrink_left().spacing(12.0).show(
                                            ui,
                                            |ui| {
                                                ui.vertical(|ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(&vod.title)
                                                                .strong()
                                                                .color(theme::TEXT),
                                                        )
                                                        .wrap(),
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(meta)
                                                            .small()
                                                            .color(theme::FAINT),
                                                    );
                                                });
                                            },
                                            |ui| {
                                                if ui
                                                    .button("Watch")
                                                    .on_hover_text("Play this past broadcast")
                                                    .clicked()
                                                {
                                                    *action = Some(Action::OpenVod(
                                                        channel.clone(),
                                                        vod.clone(),
                                                    ));
                                                }
                                            },
                                        );
                                    });
                                if index + 1 < total {
                                    ui.add_space(8.0);
                                }
                            }
                        });
                }
            }
        }
    }

    fn recents_card(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let recents = self.config.recents.clone();
        theme::card().show(ui, |ui| {
            let mut ask_clear = false;
            egui::Sides::new().show(
                ui,
                |ui| {
                    theme::card_title(ui, "Recent channels");
                },
                |ui| {
                    if !recents.is_empty() && !self.confirm_recents
                        && ui
                            .small_button("Clear")
                            .on_hover_text("Clear every recent channel")
                            .clicked()
                    {
                        ask_clear = true;
                    }
                },
            );
            if ask_clear {
                self.confirm_recents = true;
            }
            if self.confirm_recents {
                ui.add_space(8.0);
                egui::Frame::NONE
                    .fill(theme::DANGER_SOFT)
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            egui::RichText::new("Clear every recent channel?")
                                .small()
                                .color(theme::TEXT),
                        );
                        ui.horizontal(|ui| {
                            if ui.small_button("Clear history").clicked() {
                                *action = Some(Action::ForgetEverything);
                                self.confirm_recents = false;
                            }
                            if ui.small_button("Cancel").clicked() {
                                self.confirm_recents = false;
                            }
                        });
                    });
            }
            ui.add_space(10.0);
            if recents.is_empty() {
                ui.label(
                    egui::RichText::new("Channels you open will be listed here.")
                        .small()
                        .color(theme::FAINT),
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for name in &recents {
                        let (open, remove) = recent_chip(ui, name);
                        if open {
                            *action = Some(Action::Open(name.clone()));
                        } else if remove {
                            *action = Some(Action::Forget(name.clone()));
                        }
                    }
                });
            }
        });
    }

    /// The channels a grid would open, four at most: picked from the recents in
    /// a click each, or typed in, and started with one button.
    fn following_screen(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        theme::card().show(ui, |ui| {
            theme::card_title(ui, "Live now");
            ui.label(
                egui::RichText::new("Your Twitch follows and Rustich favorites")
                    .color(theme::MUTED),
            );
            if self.twitch_ui.account.is_none() {
                self.twitch_ui.account_controls(ui, false);
            }
            let favorite = &mut self.twitch_ui.favorite_input;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let name = normalize_channel(favorite);
                let ready = name
                    .as_ref()
                    .is_some_and(|name| name.len() <= 25 && !self.config.favorites.contains(name));
                let why = if name.is_none() {
                    "Enter a channel name or Twitch link"
                } else if name.as_ref().is_some_and(|name| name.len() > 25) {
                    "Channel names are 25 characters or fewer"
                } else {
                    "Already a favorite"
                };
                let clicked = ui
                    .add_enabled(ready, egui::Button::new("Add favorite"))
                    .on_disabled_hover_text(why)
                    .clicked();
                let edit = ui.add(
                    egui::TextEdit::singleline(favorite)
                        .hint_text("Channel name or Twitch link")
                        .desired_width(f32::INFINITY),
                );
                if clicked
                    || (ready && edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                {
                    *action = Some(Action::ToggleFavorite(std::mem::take(favorite)));
                }
            });

            if let Some(err) = &self.twitch_ui.channels_error {
                ui.colored_label(theme::WARN, err);
                if !self.twitch_ui.channels.is_empty() {
                    ui.label("Showing the last known status.");
                }
            }
            if self.twitch_ui.account.is_some() {
                let checking = self.twitch_ui.channels_rx.is_some();
                if ui
                    .add_enabled(
                        !checking,
                        egui::Button::new(if checking {
                            "Checking…"
                        } else {
                            "Refresh status"
                        }),
                    )
                    .on_disabled_hover_text("Checking live status…")
                    .clicked()
                {
                    self.twitch_ui.refresh_at = None;
                    ui.ctx().request_repaint();
                }
            } else {
                ui.label("Sign in to see who's live.");
            }

            let mut rows = Vec::new();
            for channel in &self.twitch_ui.channels {
                let pinned = self.config.favorites.contains(&channel.login);
                if pinned || channel.followed {
                    let live = channel.live;
                    rows.push((channel.login.as_str(), live, pinned));
                }
            }
            for favorite in &self.config.favorites {
                if !rows.iter().any(|(name, _, _)| name == favorite) {
                    rows.push((favorite.as_str(), None, true));
                }
            }
            rows.sort_by_key(|(name, live, pinned)| (*live != Some(true), !pinned, *name));
            let live_count = rows
                .iter()
                .take_while(|(_, live, _)| *live == Some(true))
                .count();
            if live_count == 0
                && self.twitch_ui.account.is_some()
                && self.twitch_ui.channels_rx.is_none()
                && self.twitch_ui.channels_error.is_none()
            {
                ui.label("None of your channels are live.");
            }
            let mut draw_row =
                |ui: &mut egui::Ui, (name, live, pinned): (&str, Option<bool>, bool)| {
                    let mut open = false;
                    let mut toggle = false;
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            let (status, color) = match live {
                                Some(true) => ("Live", theme::LIVE),
                                Some(false) => ("Offline", theme::MUTED),
                                None => ("Unknown", theme::FAINT),
                            };
                            if ui.button(name).clicked() {
                                open = true;
                            }
                            let (dot, _) =
                                ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.5, color);
                            ui.colored_label(color, status);
                        },
                        |ui| {
                            ui.menu_button("Actions", |ui| {
                                if ui
                                    .button(if pinned {
                                        "Remove favorite"
                                    } else {
                                        "Save as favorite"
                                    })
                                    .clicked()
                                {
                                    toggle = true;
                                    ui.close();
                                }
                                ui.hyperlink_to(
                                    "Follow or unfollow on Twitch",
                                    format!("https://www.twitch.tv/{name}"),
                                );
                            });
                        },
                    );
                    if open {
                        *action = Some(Action::Open(name.to_owned()));
                    } else if toggle {
                        *action = Some(Action::ToggleFavorite(name.to_owned()));
                    }
                };
            for &row in &rows[..live_count] {
                draw_row(ui, row);
            }
            if live_count < rows.len() {
                ui.collapsing(
                    format!("Other channels ({})", rows.len() - live_count),
                    |ui| {
                        for &row in &rows[live_count..] {
                            draw_row(ui, row);
                        }
                    },
                );
            }
        });
    }

    fn multi_card(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let full = self.config.multi.len() >= MAX_TILES;
        let picked = self.config.multi.clone();
        let recents = self.config.recents.clone();

        theme::card().show(ui, |ui| {
            egui::Sides::new().show(
                ui,
                |ui| {
                    theme::card_title(ui, "Grid");
                },
                |ui| {
                    ui.label(
                        egui::RichText::new(format!("{}/{}", picked.len(), MAX_TILES))
                            .small()
                            .color(theme::FAINT),
                    );
                },
            );
            ui.label(
                egui::RichText::new(
                    "Up to four channels in one tab, a step down in quality each, and silent until you pick one.",
                )
                .small()
                .color(theme::FAINT),
            );
            ui.add_space(6.0);

            let mut add = false;
            let name = normalize_channel(&self.multi_input);
            let duplicate = name
                .as_ref()
                .is_some_and(|channel| picked.contains(channel));
            let ready = !full && name.is_some() && !duplicate;
            let why = if full {
                "The grid is full"
            } else if duplicate {
                "That channel is already in the grid"
            } else {
                "Enter a Twitch channel name or link"
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(ready, theme::primary("Add"))
                    .on_disabled_hover_text(why)
                    .clicked()
                {
                    add = true;
                }
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.multi_input)
                        .hint_text("channel to add")
                        .desired_width(f32::INFINITY),
                );
                if ready && edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    add = true;
                }
            });
            if add {
                match normalize_channel(&self.multi_input) {
                    Some(channel) if picked.contains(&channel) => self.message("That channel is already in the grid."),
                    Some(channel) if !full => {
                        self.config.remember_multi(&channel);
                        self.config.save();
                        self.multi_input.clear();
                    }
                    _ => self.message("Enter a Twitch channel name or link and leave a free spot in the grid."),
                }
            }

            if picked.is_empty() {
                ui.add_space(4.0);
                ui.label(egui::RichText::new("Nothing picked yet.").color(theme::MUTED));
            } else {
                ui.add_space(4.0);
                let mut remove = None;
                for name in &picked {
                    egui::Sides::new().show(
                        ui,
                        |ui| {
                            ui.label(egui::RichText::new(name).strong());
                        },
                        |ui| {
                            if ui
                                .small_button("Remove")
                                .on_hover_text("take it out of the grid")
                                .clicked()
                            {
                                remove = Some(name.clone());
                            }
                        },
                    );
                }
                if let Some(name) = remove {
                    self.config.forget_multi(&name);
                    self.config.save();
                }
            }

            // The recents are how most channels get in here, so they are one
            // click each rather than a second field to type them into.
            let spare: Vec<String> = recents
                .into_iter()
                .filter(|name| !picked.contains(name))
                .collect();
            if !spare.is_empty() && !full {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("From recent")
                        .small()
                        .color(theme::FAINT),
                );
                let mut chosen = None;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    for name in &spare {
                        if chip_button(ui, name).on_hover_text("Add to the grid").clicked() {
                            chosen = Some(name.clone());
                        }
                    }
                });
                if let Some(name) = chosen {
                    self.config.remember_multi(&name);
                    self.config.save();
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        picked.len() >= 2,
                        theme::primary(if picked.len() >= 2 {
                            if self.tabs.iter().any(|tab| tab.grid) { "Replace current grid" } else { "Watch grid" }
                        } else {
                            "Pick two"
                        }),
                    )
                    .on_hover_text("opens the grid as one tab, two channels at least")
                    .on_disabled_hover_text("Pick at least two channels")
                    .clicked()
                {
                    *action = Some(Action::OpenGrid(self.config.multi.clone()));
                }

                // Clearing the list asks once, like every other thing that
                // throws work away.
                if !picked.is_empty() {
                    if self.confirm_clear {
                        ui.label(
                            egui::RichText::new("Clear the grid list?").color(theme::DANGER),
                        );
                        if ui.button("Confirm clear").clicked() {
                            self.config.multi.clear();
                            self.config.save();
                            self.confirm_clear = false;
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_clear = false;
                        }
                    } else if ui.button("Clear grid").clicked() {
                        self.confirm_clear = true;
                    }
                }
            });
        });
    }

    /// Settings on the home screen, in their own card.
    fn settings_card(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        theme::card().show(ui, |ui| {
            theme::card_title(ui, "Settings");
            ui.add_space(2.0);
            self.settings_panel(ui, action);
        });
    }

    // ------------------------------------------------------------- a tab

    /// A tab: its picture, its column, its controls, or the reason it has none.
    fn ui_tab(&mut self, root: &mut egui::Ui, index: usize, action: &mut Option<Action>) {
        if self
            .tabs
            .get(index)
            .map(|tab| tab.tiles.is_empty())
            .unwrap_or(true)
        {
            self.ui_cold(root, index, action);
            return;
        }

        let ctx = root.ctx().clone();
        // On Windows fullscreen is this app's own window covering the monitor,
        // so the window manager reports nothing about it.
        #[cfg(not(windows))]
        {
            self.fullscreen = ctx
                .input(|i| i.viewport().fullscreen)
                .unwrap_or(self.fullscreen);
        }
        let fullscreen = self.fullscreen;

        // The shortcuts, but never while a field has the keyboard: typing a
        // token should not mute, pause or enter fullscreen. Tab is left to the
        // focus ring, so moving between controls still works.
        if !ctx.egui_wants_keyboard_input() && !egui::Popup::is_any_open(&ctx) {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) {
                *action = Some(Action::TogglePause);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::L)) {
                *action = Some(Action::GoLive);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::M)) {
                *action = Some(Action::ToggleMute);
            }
            if !self.pip
                && (ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F)))
            {
                *action = Some(Action::Fullscreen(!fullscreen));
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::C)) {
                *action = Some(Action::Panel(Panel::Chat));
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::S)) {
                *action = Some(Action::Panel(Panel::Stats));
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Comma)) {
                *action = Some(Action::Panel(Panel::Settings));
            }

            // In a grid the digits hand a tile the sound, which is quicker than
            // finding its corner with the pointer. Outside one they mean nothing
            // and are left alone.
            if self.tabs[index].tiles.len() > 1 {
                for (digit, key) in [
                    (1, egui::Key::Num1),
                    (2, egui::Key::Num2),
                    (3, egui::Key::Num3),
                    (4, egui::Key::Num4),
                ] {
                    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key)) {
                        *action = Some(Action::Focus(digit - 1));
                    }
                }
            }
        }

        // The picture sits below the strip and beside the column. Taking the
        // window's own rect here would paint the video over the strip.
        let content = root.available_rect_before_wrap();
        let column = if self.pip {
            0.0
        } else {
            match self.panel {
                Panel::Chat => CHAT_WIDTH,
                Panel::Stats | Panel::Settings => PANEL_WIDTH,
                Panel::None => 0.0,
            }
            .min((content.width() * 0.45).max(260.0))
        };
        let top = if fullscreen || self.pip {
            content.top()
        } else {
            self.strip_rect.map_or(content.top(), |rect| rect.bottom())
        };
        let video = egui::Rect::from_min_max(
            egui::pos2(content.left(), top),
            egui::pos2(
                (content.right() - column).max(content.left() + 160.0),
                content.bottom(),
            ),
        );

        // One picture per tile, each into its own rectangle and at that
        // rectangle's size rather than the window's: four tiles cost a quarter
        // of the pixels each, and mpv scales the stream down to fit.
        let tiles = self.tabs[index].tiles.len();
        let rects = self.grid(tiles, video);
        let focus = self.tabs[index].focus;

        for (tile_index, rect) in rects.iter().copied().enumerate() {
            let Some(tile) = self.tabs[index].tiles.get(tile_index) else {
                continue;
            };

            root.painter().add(egui::PaintCallback {
                rect,
                callback: tile.callback.clone(),
            });

            if tile.paused {
                draw_paused(root.painter(), rect, tiles > 1);
            }
            if tile_index == focus && tiles > 1 {
                root.painter().rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0, theme::ACCENT),
                    egui::StrokeKind::Inside,
                );
            }
        }

        // A tab switch fades its picture in rather than snapping: one dark
        // rectangle for a sixth of a second, and nothing at all after that.
        let switched = self.switch_at.elapsed().as_secs_f32();
        if switched < SWITCH_FADE {
            let fade = 1.0 - (switched / SWITCH_FADE).clamp(0.0, 1.0);
            root.painter().rect_filled(
                video,
                egui::CornerRadius::ZERO,
                egui::Color32::from_black_alpha((fade * 110.0) as u8),
            );
            ctx.request_repaint();
        }

        // A click on the picture is not a pause: only the bar's own *Pause* and
        // *Play* are, and Space with them. A click meant for the window —
        // bringing it to the front, or landing beside the bar — used to stop the
        // stream, and a live stream picked up again is minutes behind. In a grid
        // a click still gives that tile the sound, which is what picking a
        // picture is for.
        if tiles > 1 {
            for (tile_index, rect) in rects.iter().copied().enumerate() {
                if tile_index >= tiles {
                    continue;
                }
                if root
                    .interact(
                        rect,
                        egui::Id::unique(("rustich-picture", index, tile_index)),
                        egui::Sense::click(),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    *action = Some(Action::Focus(tile_index));
                }
            }
        }

        // A grid names each tile and lets one be picked, closed or reloaded; one
        // channel needs none of that.
        if tiles > 1 {
            for (tile_index, rect) in rects.iter().copied().enumerate() {
                let Some(tile) = self.tabs[index].tiles.get(tile_index) else {
                    continue;
                };
                let channel = tile.channel.clone();
                let status = tile.status();
                let ended = tile.ended;
                let focused = tile_index == focus;
                let mut pick = false;
                let mut remove = false;
                let mut reload = false;

                egui::Area::new(egui::Id::unique(("rustich-tile", index, tile_index)))
                    .fixed_pos(rect.left_top() + egui::vec2(6.0, 6.0))
                    .pivot(egui::Align2::LEFT_TOP)
                    .constrain_to(rect)
                    .show(&ctx, |ui| {
                        ui.set_clip_rect(rect.intersect(ctx.content_rect()));
                        theme::overlay().show(ui, |ui| {
                            ui.set_max_width((rect.width() - 30.0).max(1.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;

                                // The dot says which tile has the sound.
                                let (dot, _) = ui.allocate_exact_size(
                                    egui::vec2(8.0, 8.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().circle_filled(
                                    dot.center(),
                                    4.0,
                                    if focused {
                                        theme::ACCENT_LIGHT
                                    } else {
                                        theme::FAINT
                                    },
                                );

                                if ui
                                    .add(
                                        egui::Label::new(egui::RichText::new(&channel))
                                            .truncate()
                                            .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text("give this tile the sound and the chat")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    pick = true;
                                }

                                if let Some((text, colour)) = status {
                                    ui.label(egui::RichText::new(text).small().color(colour));
                                }

                                if ended && ui.small_button("reload").clicked() {
                                    reload = true;
                                }
                                if ui
                                    .add(egui::Button::new("Remove").frame(false).small())
                                    .on_hover_text("Remove this channel from the grid")
                                    .clicked()
                                {
                                    remove = true;
                                }
                            });
                        });
                    });

                if pick {
                    *action = Some(Action::Focus(tile_index));
                }
                if reload {
                    *action = Some(Action::ReloadTile(tile_index));
                }
                if remove {
                    *action = Some(Action::RemoveTile(tile_index));
                }
            }

            // An empty cell in a three-channel grid is a place to put one more.
            if tiles < MAX_TILES {
                for (tile_index, rect) in rects.iter().copied().enumerate().skip(tiles) {
                    let _ = tile_index;
                    if root
                        .interact(
                            rect,
                            egui::Id::unique(("rustich-empty", index, tiles)),
                            egui::Sense::click(),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        *action = Some(Action::Add);
                    }
                    root.painter().rect_stroke(
                        rect.shrink(1.0),
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.0, theme::HAIRLINE),
                        egui::StrokeKind::Inside,
                    );
                    root.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "+ add a channel",
                        egui::FontId::proportional(13.0),
                        theme::FAINT,
                    );
                }
            }
        }

        // The column on the right: what it shows is the panel that is picked.
        if column > 0.0 {
            self.ui_column(root, index, column, action);
        }

        // The controls come and go in a window as much as in fullscreen: they
        // are there while the pointer is moving over the picture or resting in
        // the strip along its bottom where the bar lives, and they fade away
        // once it moves off the picture, rests, or goes to the column beside it
        // — reading chat is not asking for them.
        let pointer = ctx.input(|i| i.pointer.hover_pos());
        let moved = match (pointer, self.pointer_seen) {
            (Some(now), Some(then)) => now != then,
            (Some(_), None) => true,
            _ => false,
        };
        self.pointer_seen = pointer;
        if moved || ctx.input(|i| i.pointer.any_down()) {
            self.pointer_at = Instant::now();
        }

        let resting = self.pointer_at.elapsed() >= CHROME_IDLE;
        // Where the bar was last frame, so resting the pointer on it does not
        // fade it away from under the pointer. (Asking egui instead would say
        // yes to the whole window.)
        let holding = egui::Popup::is_any_open(&ctx)
            || pointer.is_some_and(|pos| self.bar_rect.is_some_and(|rect| rect.contains(pos)));
        let near_bottom = pointer
            .map(|pos| pos.y > video.bottom() - 120.0 && pos.x <= video.right())
            .unwrap_or(false);
        let over_picture = pointer.is_some_and(|pos| video.contains(pos));
        let paused = self.tabs[index]
            .tiles
            .get(focus)
            .map(|tile| tile.paused)
            .unwrap_or(false);

        // A column being open used to keep them up: the chat pinned the bar over
        // the picture for as long as it was there, and a bar that never goes
        // away is the stripe that burns into a screen. Only a paused picture,
        // the bar itself and the picture the pointer is on hold them now.
        let target = if paused
            || holding
            || near_bottom
            || (over_picture && !resting)
            || (fullscreen && ctx.egui_wants_keyboard_input())
        {
            1.0
        } else {
            0.0
        };

        let step = ctx.input(|i| i.stable_dt).clamp(0.0, 0.1) / CHROME_FADE;
        self.chrome = if self.chrome < target {
            (self.chrome + step).min(target)
        } else {
            (self.chrome - step).max(target)
        };
        if self.chrome != target {
            ctx.request_repaint();
        }

        // The badge says what the picture itself cannot: the channel, its
        // quality, and whether it is live. In a grid the tiles carry it. It is
        // not a control, so a window keeps it after the bar has faded;
        // fullscreen, where the picture is the whole screen, hides it too.
        let badge_opacity = if fullscreen { self.chrome } else { 1.0 };
        if tiles == 1 && !self.pip && badge_opacity > 0.02 {
            let Some(tile) = self.tabs[index].tiles.first() else {
                return;
            };
            let snapshot = tile.proxy.snapshot();
            let (status, colour) = status_text(tile, &snapshot);
            // In fullscreen the strip floats over the top of the picture, so
            // the badge steps down with it rather than disappearing behind it.
            let strip_over = if fullscreen {
                self.strip_rect.map_or(0.0, |rect| rect.height()) * self.strip
            } else {
                0.0
            };
            egui::Area::new(egui::Id::unique("rustich-badge"))
                .fixed_pos(video.left_top() + egui::vec2(16.0, 14.0 + strip_over))
                .pivot(egui::Align2::LEFT_TOP)
                .interactable(false)
                .constrain_to(video)
                .show(&ctx, |ui| {
                    ui.multiply_opacity(badge_opacity);
                    ui.set_max_width((video.width() - 32.0).max(1.0));
                    ui_badge(ui, tile, status, colour);
                });
        }

        if self.chrome > 0.02 {
            let mut volume = self.config.volume;
            let muted = self.config.muted;
            let chrome = self.chrome;
            let panel = self.panel;
            let pip = self.pip;
            let room = (video.width() - 28.0).max(1.0);
            let mut seek_drag = self.seek_drag;

            let bar = egui::Area::new(egui::Id::unique("rustich-bar"))
                .fixed_pos(egui::pos2(video.center().x, video.bottom() - 14.0))
                .pivot(egui::Align2::CENTER_BOTTOM)
                .constrain_to(video)
                .show(&ctx, |ui| {
                    ui.multiply_opacity(chrome);
                    if let Some(tab) = self.tabs.get(index) {
                        if let Some(tile) = tab.tiles.get(tab.focus) {
                            ui_bar(
                                ui,
                                tile,
                                &mut seek_drag,
                                self.config.quality,
                                tab.tiles.len(),
                                pip,
                                panel,
                                self.config.favorites.contains(&tile.channel),
                                &mut volume,
                                muted,
                                fullscreen,
                                room,
                                action,
                            );
                        }
                    }
                });
            self.bar_rect = Some(bar.response.rect);
            self.seek_drag = seek_drag;

            if (volume - self.config.volume).abs() > 0.5 {
                self.config.volume = volume;
            }
        } else {
            self.bar_rect = None;
        }
    }

    /// The column on the right of the picture: one of the chat, the watch time,
    /// the settings, or nothing.
    fn ui_column(
        &mut self,
        root: &mut egui::Ui,
        index: usize,
        width: f32,
        action: &mut Option<Action>,
    ) {
        let channel = self.tabs[index]
            .focused()
            .map(|channel| channel.to_string());
        let vod = self.tabs[index].vod.is_some();
        let live_chat = self.panel == Panel::Chat && !vod;
        // Chat draws its own header. A past broadcast has no chat replay, so
        // its chat panel gets an ordinary heading and a note instead.
        let heading = match self.panel {
            Panel::Chat if live_chat => None,
            Panel::Chat => Some("Chat"),
            Panel::Stats => Some("Watch time"),
            Panel::Settings => Some("Settings"),
            Panel::None => return,
        };
        let panel = self.panel;
        let mut close = false;

        let panel_resp = egui::Panel::right("rustich-column")
            .exact_size(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(theme::chat_column())
            .show(root, |ui| {
                // Under the strip while it is down: the column runs the height
                // of the window and the strip floats over its top. The space
                // follows the strip's slide so the column does not jump when
                // it hides in fullscreen.
                let strip_h = self
                    .strip_rect
                    .map_or(0.0, |rect| rect.height() * self.strip);
                if strip_h > 0.0 {
                    ui.add_space((strip_h - 6.0).max(0.0));
                }

                // Keep the composer and the chat header outside the log's scroll area.
                if live_chat {
                    if let Some(channel) = channel.as_deref() {
                        egui::Panel::bottom("rustich-chat-compose")
                            .resizable(false)
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                                left: 0,
                                right: 0,
                                top: 6,
                                bottom: 2,
                            }))
                            .show(ui, |ui| {
                                let (line, _) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), 1.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    line,
                                    egui::CornerRadius::ZERO,
                                    theme::HAIRLINE,
                                );
                                ui.add_space(6.0);
                                self.twitch_ui.compose(ui, channel);
                            });
                        if let Some(chat) = self.chat_for(channel) {
                            chat.ui(ui, &mut close);
                        }
                    }
                } else {
                    egui::Sides::new().show(
                        ui,
                        |ui| {
                            ui.label(egui::RichText::new(heading.unwrap_or_default()).strong());
                        },
                        |ui| {
                            if ui
                                .add(egui::Button::new("×").frame(false))
                                .on_hover_text("Close panel")
                                .clicked()
                            {
                                close = true;
                            }
                        },
                    );
                    ui.add_space(6.0);

                    egui::ScrollArea::vertical()
                        .id_salt("rustich-column-scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| match panel {
                            Panel::Chat => {
                                ui.label(
                                    egui::RichText::new(
                                        "Chat replay is not available for past broadcasts.",
                                    )
                                    .color(theme::MUTED),
                                );
                                if let Some(channel) = channel.as_deref() {
                                    ui.hyperlink_to(
                                        "Open the channel's live chat on Twitch",
                                        format!("https://www.twitch.tv/{channel}"),
                                    );
                                }
                            }
                            Panel::Stats => self.stats_panel(ui, action),
                            Panel::Settings => self.settings_panel(ui, action),
                            Panel::None => {}
                        });
                }
            });

        let panel_rect = panel_resp.response.rect;
        root.painter().vline(
            panel_rect.left(),
            panel_rect.y_range(),
            egui::Stroke::new(1.0, theme::HAIRLINE),
        );

        if close {
            self.panel = Panel::None;
        }
    }

    /// A tab with no players: it says what it is, and starts when asked.
    fn ui_cold(&mut self, root: &mut egui::Ui, index: usize, action: &mut Option<Action>) {
        let tab = &self.tabs[index];
        let title = tab.title();
        let error = tab.error.clone();
        let pending = tab.pending.clone();
        let pip = self.pip;

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::BACKGROUND))
            .show(root, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(if pip { 8.0 } else { 60.0 });
                    if pip && ui.button("Expand window").clicked() {
                        *action = Some(Action::TogglePip);
                    } else if self.fullscreen && ui.button("Exit fullscreen").clicked() {
                        *action = Some(Action::Fullscreen(false));
                    }
                    ui.label(egui::RichText::new(title).size(theme::TITLE).strong());
                    ui.add_space(6.0);

                    if let Some(channel) = pending {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                egui::RichText::new(format!("opening {channel}…"))
                                    .color(theme::MUTED),
                            );
                        });
                    } else if let Some(error) = error {
                        ui.colored_label(theme::DANGER, error);
                        ui.add_space(8.0);
                        if ui.add(theme::primary("Try again")).clicked() {
                            *action = Some(Action::Start(index));
                        }
                    } else {
                        ui.label(
                            egui::RichText::new(
                                "This tab is stopped; it keeps its place in the strip.",
                            )
                            .color(theme::MUTED),
                        );
                        ui.add_space(10.0);
                        if ui.add(theme::primary("Watch")).clicked() {
                            *action = Some(Action::Start(index));
                        }
                    }
                });
            });
    }

    /// Where the tiles of a grid go. Every stream is 16:9, so the arrangement
    /// that wastes the least picture is the one taken; the columns are kept
    /// between frames, so dragging the window does not flip it back and forth
    /// around the threshold.
    fn grid(&mut self, count: usize, video: egui::Rect) -> Vec<egui::Rect> {
        const GAP: f32 = 4.0;
        const ASPECT: f32 = 16.0 / 9.0;

        if count == 0 {
            return Vec::new();
        }
        if count == 1 {
            return vec![video];
        }

        // The picture one cell of a given column count would show: a 16:9
        // stream letterboxed into it.
        let area_of = |columns: usize| {
            let rows = count.div_ceil(columns);
            let width = (video.width() - GAP * (columns - 1) as f32) / columns as f32;
            let height = (video.height() - GAP * (rows - 1) as f32) / rows as f32;
            if width <= 0.0 || height <= 0.0 {
                return 0.0;
            }
            let shown = width.min(height * ASPECT);
            shown * (shown / ASPECT)
        };

        let mut best = (
            self.columns.clamp(1, count).max(1),
            area_of(self.columns.max(1)),
        );
        for columns in 1..=count {
            let area = area_of(columns);
            // A tenth more picture has to be on offer before the arrangement
            // changes, which keeps it steady while the window is dragged.
            if area > best.1 * 1.1 {
                best = (columns, area);
            }
        }

        self.columns = best.0;
        let columns = best.0;
        let rows = count.div_ceil(columns);
        let width = (video.width() - GAP * (columns - 1) as f32) / columns as f32;
        let height = (video.height() - GAP * (rows - 1) as f32) / rows as f32;

        // Every cell, not only the ones with a picture: the empty one is where
        // a fourth channel goes.
        (0..columns * rows)
            .map(|index| {
                let column = (index % columns) as f32;
                let row = (index / columns) as f32;
                egui::Rect::from_min_size(
                    video.left_top() + egui::vec2(column * (width + GAP), row * (height + GAP)),
                    egui::vec2(width, height),
                )
            })
            .collect()
    }
}

impl eframe::App for App {
    /// The window is cleared in this app's own dark, corner to corner, before
    /// anything is laid on it. eframe's clear leaves 70 of 255 alpha free, and a
    /// borderless window in fullscreen is composited with that alpha: the bright
    /// desktop behind it shows through as a bar along the top of the screen.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BACKGROUND.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&glow::Context>) {
        self.stats.save();
        self.config.save();
        // The players are let go here, while the GL context their render
        // contexts belong to is still alive, rather than whenever the app is
        // finally dropped.
        self.retired.clear();
        self.tabs.clear();
        self.previews.clear();
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut action: Option<Action> = None;
        let ctx = ui.ctx().clone();
        // Walk tabs from anywhere, including Home and a tab with no player,
        // but never while a field has the keyboard.
        if !ctx.egui_wants_keyboard_input() {
            for (modifiers, forward) in [
                (egui::Modifiers::CTRL | egui::Modifiers::SHIFT, false),
                (egui::Modifiers::CTRL, true),
            ] {
                if !self.pip && ctx.input_mut(|i| i.consume_key(modifiers, egui::Key::Tab)) {
                    action = Some(Action::Next(forward));
                    break;
                }
            }
        }
        if !ctx.egui_wants_keyboard_input()
            && (self.pip
                || self
                    .active
                    .is_some_and(|i| self.tabs.get(i).is_some_and(|tab| !tab.tiles.is_empty())))
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::P))
        {
            action = Some(Action::TogglePip);
        }

        // Fullscreen works anywhere in the window, including Home and a stopped
        // tab. Escape only leaves fullscreen when nothing else wants it: no open
        // menu, no add field, and no text field with the keyboard.
        if !ctx.egui_wants_keyboard_input()
            && !self.pip
            && !self.add_open
            && !egui::Popup::is_any_open(&ctx)
        {
            let fullscreen = self.fullscreen;
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F))
                || (fullscreen
                    && ctx.input_mut(|i| {
                        i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                    }))
            {
                action = Some(Action::Fullscreen(!fullscreen));
            }
        }

        // The whole window is the app's dark before a panel paints anything:
        // a band along the top that no panel covers, after a fullscreen switch
        // or a resize, would otherwise be whatever the surface was left with.
        ui.painter()
            .rect_filled(ui.max_rect(), egui::CornerRadius::ZERO, theme::BACKGROUND);

        if !self.pip {
            self.ui_strip(ui.ctx(), &mut action);
        }

        match self.active {
            Some(index) if index < self.tabs.len() => self.ui_tab(ui, index, &mut action),
            _ => self.ui_home(ui, &mut action),
        }

        // The toast sits above everything, on the home screen too. Its top
        // clears the tab strip when that is down, and the bottom of the middle
        // clears the player bar rather than landing on its controls.
        let screen = ctx.content_rect();
        let top = if self.pip || self.strip_rect.is_none() {
            screen.top() + 14.0
        } else {
            self.strip_rect.map_or(screen.top(), |rect| rect.bottom()) + 12.0
        };
        let bottom = screen.bottom() - 14.0;
        let bar_top = if self.active.is_some() && self.chrome > 0.02 {
            self.bar_rect.map(|rect| rect.top() - 12.0)
        } else {
            None
        };
        if let Some(channel) = self.toasts.show(
            &ctx,
            self.config.toast_position,
            screen,
            top,
            bottom,
            bar_top,
        ) {
            action = Some(Action::Open(channel));
        }

        let client_id = self.twitch_ui.client_id_input.trim();
        if client_id.bytes().all(|b| b.is_ascii_alphanumeric())
            && client_id != self.config.twitch_client_id
        {
            self.config.twitch_client_id = client_id.to_owned();
            self.dirty = true;
        }
        if let Some(action) = action {
            self.apply(ui.ctx(), action);
        }
    }
}

/// One recent channel as a compact chip: click the name to open it, or the
/// cross beside it to forget it.
fn recent_chip(ui: &mut egui::Ui, name: &str) -> (bool, bool) {
    let font = egui::FontId::proportional(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(name.to_owned(), font.clone(), theme::TEXT);
    let text_width = galley.size().x;
    let pad = 9.0;
    let gap = 2.0;
    let cross = 18.0;
    let width = pad + text_width + gap + cross + 4.0;
    let height = 26.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let name_rect = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(rect.left() + pad + text_width + gap, rect.max.y),
    );
    let cross_rect = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 4.0 - cross * 0.5, rect.center().y),
        egui::vec2(cross, cross),
    );
    let open = ui
        .interact(
            name_rect,
            ui.scope_id().with(("recent-chip-open", name)),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Open this channel");
    let remove = ui
        .interact(
            cross_rect,
            ui.scope_id().with(("recent-chip-remove", name)),
            egui::Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Remove from recents");
    let hovered = open.hovered() || remove.hovered();
    let radius = egui::CornerRadius::same(theme::RADIUS_MEDIUM);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        radius,
        if hovered { theme::CONTROL_HOVER } else { theme::CONTROL },
    );
    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, if hovered { theme::CONTROL_BORDER } else { theme::HAIRLINE }),
        egui::StrokeKind::Inside,
    );
    let name_color = if open.hovered() {
        theme::ACCENT_LIGHT
    } else {
        theme::TEXT
    };
    painter.galley(
        egui::pos2(
            rect.left() + pad,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        name_color,
    );
    if remove.hovered() {
        painter.rect_filled(
            cross_rect,
            egui::CornerRadius::same(5),
            theme::CONTROL_HOVER,
        );
    }
    let cross_color = if remove.hovered() {
        theme::DANGER
    } else {
        theme::FAINT
    };
    let c = cross_rect.center();
    let arm = 3.2;
    let stroke = egui::Stroke::new(1.4, cross_color);
    painter.line_segment(
        [
            egui::pos2(c.x - arm, c.y - arm),
            egui::pos2(c.x + arm, c.y + arm),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(c.x - arm, c.y + arm),
            egui::pos2(c.x + arm, c.y - arm),
        ],
        stroke,
    );
    (open.clicked(), remove.clicked())
}

/// A channel name as a clickable chip, for the grid's "From recent" list.
fn chip_button(ui: &mut egui::Ui, name: &str) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let text_width = ui
        .painter()
        .layout_no_wrap(name.to_owned(), font.clone(), theme::TEXT)
        .size()
        .x;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(text_width + 20.0, 26.0),
        egui::Sense::click(),
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = response.hovered();
    let radius = egui::CornerRadius::same(theme::RADIUS_MEDIUM);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        radius,
        if hovered { theme::CONTROL_HOVER } else { theme::CONTROL },
    );
    painter.rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0, if hovered { theme::CONTROL_BORDER } else { theme::HAIRLINE }),
        egui::StrokeKind::Inside,
    );
    let color = if hovered { theme::ACCENT_LIGHT } else { theme::TEXT };
    let galley = painter.layout_no_wrap(name.to_owned(), font, color);
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
    response
}

/// A grid means one decoder per tile, so every tile sits a step down: two go at
/// 720p, three or four at 480p, and a lower setting of the user's is kept. The
/// quality of the grid is decided when it opens, so adding a tile never reloads
/// the ones already up.
fn multi_quality(quality: Quality, tiles: usize) -> Quality {
    if tiles <= 1 {
        return quality;
    }

    let cap = if tiles <= 2 {
        Quality::P720
    } else {
        Quality::P480
    };

    if quality.height() <= cap.height() {
        quality
    } else {
        cap
    }
}

/// A paused picture says what it is: a scrim and a play glyph, instead of a
/// frozen frame that looks like a stall. A tile gets a smaller one.
fn draw_paused(painter: &egui::Painter, video: egui::Rect, tile: bool) {
    painter.rect_filled(
        video,
        egui::CornerRadius::ZERO,
        egui::Color32::from_black_alpha(if tile { 60 } else { 70 }),
    );

    let center = video.center();
    let radius = if tile { 22.0 } else { 34.0 };
    let scale = radius / 34.0;

    painter.circle_filled(center, radius, egui::Color32::from_black_alpha(170));
    painter.circle_stroke(
        center,
        radius,
        egui::Stroke::new(1.0, egui::Color32::from_white_alpha(50)),
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            center + egui::vec2(-8.0, -13.0) * scale,
            center + egui::vec2(-8.0, 13.0) * scale,
            center + egui::vec2(14.0, 0.0) * scale,
        ],
        theme::ON_ACCENT,
        egui::Stroke::NONE,
    ));
}

fn ui_badge(ui: &mut egui::Ui, tile: &Tile, status: String, colour: egui::Color32) {
    theme::overlay().show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;

            let (dot, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.5, colour);

            ui.label(egui::RichText::new(&tile.channel).strong());
            if let Some(variant) = tile.variants.get(tile.index) {
                ui.label(
                    egui::RichText::new(variant.label.as_str())
                        .small()
                        .color(theme::FAINT),
                );
            }
            if !status.is_empty() {
                ui.label(egui::RichText::new(status).small().color(colour));
            }
        });
    });
}

fn status_text(tile: &Tile, snapshot: &Snapshot) -> (String, egui::Color32) {
    if let Some(error) = &snapshot.error {
        return (error.clone(), theme::DANGER);
    }
    if tile.vod {
        if tile.ended {
            return ("finished".to_string(), theme::MUTED);
        }
        if tile.paused {
            return ("paused".to_string(), theme::MUTED);
        }
        if tile.buffering {
            return ("buffering…".to_string(), theme::MUTED);
        }
        return ("past broadcast".to_string(), theme::ACCENT_LIGHT);
    }
    if snapshot.ad_break {
        return ("skipping ads".to_string(), theme::WARN);
    }
    if tile.ended {
        return ("stream ended".to_string(), theme::DANGER);
    }
    if tile.paused {
        return ("paused".to_string(), theme::MUTED);
    }
    if tile.buffering {
        return ("buffering…".to_string(), theme::MUTED);
    }
    ("live".to_string(), theme::LIVE)
}

/// The controls at the bottom of the picture. Narrow windows put more in the menu.
#[allow(clippy::too_many_arguments)]
fn ui_bar(
    ui: &mut egui::Ui,
    tile: &Tile,
    seek_drag: &mut Option<f64>,
    quality: Quality,
    tiles: usize,
    pip: bool,
    panel: Panel,
    favorite: bool,
    volume: &mut f32,
    muted: bool,
    fullscreen: bool,
    room: f32,
    action: &mut Option<Action>,
) {
    theme::overlay().show(ui, |ui| {
        ui.set_max_width(room);
        if tile.vod {
            vod_seek_row(ui, tile, seek_drag, action);
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.spacing_mut().item_spacing.y = 6.0;

            if pip {
                play_pause_button(ui, tile, action);
                if tile.vod {
                    vod_step_buttons(ui, tile, action);
                } else {
                    live_button(ui, action);
                }
                mute_button(ui, muted, action);
                if icons::button(ui, Icon::Expand, false, "Expand (P)").clicked() {
                    *action = Some(Action::TogglePip);
                }
                if icons::button(ui, Icon::Stop, false, "Stop playback").clicked() {
                    *action = Some(Action::Stop);
                }
                return;
            }

            play_pause_button(ui, tile, action);
            if tile.vod {
                vod_step_buttons(ui, tile, action);
            } else {
                live_button(ui, action);
            }

            let wide = room >= 510.0;
            if wide {
                volume_controls(ui, volume, muted, action);
            } else {
                mute_button(ui, muted, action);
            }
            if icons::button(ui, Icon::Chat, panel == Panel::Chat, "Chat (C)").clicked() {
                *action = Some(Action::Panel(Panel::Chat));
            }
            if icons::button(ui, Icon::Stats, panel == Panel::Stats, "Watch time (S)").clicked() {
                *action = Some(Action::Panel(Panel::Stats));
            }
            if icons::button(ui, Icon::Settings, panel == Panel::Settings, "Settings (,)").clicked()
            {
                *action = Some(Action::Panel(Panel::Settings));
            }
            let full_icon = if fullscreen {
                Icon::FullscreenExit
            } else {
                Icon::Fullscreen
            };
            let full_tip = if fullscreen {
                "Exit fullscreen (F)"
            } else {
                "Fullscreen (F)"
            };
            if icons::button(ui, full_icon, fullscreen, full_tip).clicked() {
                *action = Some(Action::Fullscreen(!fullscreen));
            }

            let more = icons::button(ui, Icon::More, false, "More");
            let _ = egui::Popup::menu(&more).show(|ui| {
                if !wide {
                    volume_slider(ui, volume, action);
                    ui.separator();
                }
                let playing = tile
                    .variants
                    .get(tile.index)
                    .map_or("–", |variant| variant.label.as_str());
                let auto = quality == Quality::Auto && tile.pinned.is_none();
                ui.menu_button(
                    format!("Quality · {}{playing}", if auto { "Auto · " } else { "" }),
                    |ui| {
                        ui.label("Quality");
                        if ui.selectable_label(auto, "Auto").clicked() {
                            if !auto {
                                *action = Some(Action::Quality(Quality::Auto));
                            }
                            ui.close();
                        }
                        for (index, variant) in tile.variants.iter().enumerate() {
                            if ui
                                .selectable_label(!auto && index == tile.index, &variant.label)
                                .clicked()
                            {
                                if auto || index != tile.index {
                                    *action = Some(Action::SwitchVariant(index));
                                }
                                ui.close();
                            }
                        }
                    },
                );
                for (label, item) in [("Watch time", Panel::Stats), ("Settings", Panel::Settings)] {
                    if ui.selectable_label(panel == item, label).clicked() {
                        *action = Some(Action::Panel(item));
                        ui.close();
                    }
                }
                if tiles > 1 && tiles < MAX_TILES && ui.button("Add a channel").clicked() {
                    *action = Some(Action::Add);
                    ui.close();
                }
                if tiles == 1 && ui.button("Picture-in-picture").clicked() {
                    *action = Some(Action::TogglePip);
                    ui.close();
                }
                ui.separator();
                if ui
                    .button(if favorite {
                        "Remove favorite"
                    } else {
                        "Save as favorite"
                    })
                    .clicked()
                {
                    *action = Some(Action::ToggleFavorite(tile.channel.clone()));
                    ui.close();
                }
                ui.hyperlink_to(
                    "Open on Twitch",
                    format!("https://www.twitch.tv/{}", tile.channel),
                )
                .on_hover_text("Follow or unfollow this channel on Twitch");
                if ui.button("Stop playback").clicked() {
                    *action = Some(Action::Stop);
                    ui.close();
                }
            });
        });
    });
}

fn play_pause_button(ui: &mut egui::Ui, tile: &Tile, action: &mut Option<Action>) {
    let replay = tile.vod && tile.ended;
    let (icon, tooltip) = if replay {
        (Icon::Replay, "Replay (Space)")
    } else if tile.paused {
        (Icon::Play, "Play (Space)")
    } else {
        (Icon::Pause, "Pause (Space)")
    };
    if icons::button(ui, icon, false, tooltip).clicked() {
        *action = Some(if replay {
            Action::Seek(0.0)
        } else {
            Action::TogglePause
        });
    }
}

/// Ten seconds either way, for a past broadcast. The live edge button has no
/// meaning on a video that already ended.
fn vod_step_buttons(ui: &mut egui::Ui, tile: &Tile, action: &mut Option<Action>) {
    let position = tile.position.unwrap_or(0.0);
    if ui
        .button("-10 s")
        .on_hover_text("Back 10 seconds")
        .clicked()
    {
        *action = Some(Action::Seek((position - 10.0).max(0.0)));
    }
    if ui
        .button("+10 s")
        .on_hover_text("Forward 10 seconds")
        .clicked()
    {
        *action = Some(Action::Seek((position + 10.0).min(tile.duration.max(0.0))));
    }
}

/// The seek bar of a past broadcast. It seeks when the pointer is let go, not
/// on every frame of the drag: each seek flushes mpv's buffer.
fn vod_seek_row(
    ui: &mut egui::Ui,
    tile: &Tile,
    seek_drag: &mut Option<f64>,
    action: &mut Option<Action>,
) {
    let duration = tile.duration.max(0.0);
    let shown = seek_drag
        .unwrap_or_else(|| tile.position.unwrap_or(0.0))
        .clamp(0.0, duration.max(0.001));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(
            egui::RichText::new(format_clock_text(shown))
                .small()
                .monospace()
                .color(theme::TEXT),
        );
        let total = format!("/ {}", format_clock_text(duration));
        let total_width = ui
            .painter()
            .layout_no_wrap(total.clone(), egui::FontId::monospace(12.0), theme::MUTED)
            .size()
            .x;
        let width = (ui.available_width() - total_width - 8.0).max(40.0);
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 18.0), egui::Sense::click_and_drag());
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let rail = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 4.0, rect.center().y - 2.0),
            egui::pos2(rect.right() - 4.0, rect.center().y + 2.0),
        );
        let fraction = if duration > 0.0 {
            (shown / duration) as f32
        } else {
            0.0
        };
        let painter = ui.painter();
        painter.rect_filled(rail, egui::CornerRadius::same(2), theme::HAIRLINE);
        let knob_x = rail.left() + rail.width() * fraction.clamp(0.0, 1.0);
        painter.rect_filled(
            egui::Rect::from_min_max(rail.min, egui::pos2(knob_x, rail.max.y)),
            egui::CornerRadius::same(2),
            theme::ACCENT,
        );
        painter.circle_filled(
            egui::pos2(knob_x, rail.center().y),
            5.0,
            theme::ACCENT_LIGHT,
        );

        let time_at = |x: f32| -> f64 {
            let ratio = ((x - rail.left()) / rail.width().max(1.0)).clamp(0.0, 1.0);
            ratio as f64 * duration
        };
        if response.dragged() {
            if let Some(pointer) = response.interact_pointer_pos() {
                *seek_drag = Some(time_at(pointer.x));
            }
        }
        if response.drag_stopped() {
            if let Some(target) = seek_drag.take() {
                *action = Some(Action::Seek(target));
            }
        } else if response.clicked() {
            if let Some(pointer) = response.interact_pointer_pos() {
                *action = Some(Action::Seek(time_at(pointer.x)));
            }
        }
        ui.label(
            egui::RichText::new(total)
                .small()
                .monospace()
                .color(theme::MUTED),
        );
    });
}

fn format_clock_text(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

fn vod_length_text(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours} h {minutes} min")
    } else if minutes > 0 {
        format!("{minutes} min")
    } else {
        format!("{seconds} s")
    }
}

fn vod_date_text(iso: &str) -> String {
    let Some((date, time)) = iso.split_once('T') else {
        return iso.to_string();
    };
    let mut parts = date.split('-');
    let (Some(year), Some(month), Some(day)) = (parts.next(), parts.next(), parts.next()) else {
        return iso.to_string();
    };
    let month = match month {
        "01" => "Jan",
        "02" => "Feb",
        "03" => "Mar",
        "04" => "Apr",
        "05" => "May",
        "06" => "Jun",
        "07" => "Jul",
        "08" => "Aug",
        "09" => "Sep",
        "10" => "Oct",
        "11" => "Nov",
        "12" => "Dec",
        _ => return iso.to_string(),
    };
    let day = day.trim_start_matches('0');
    let time = time.get(..5).unwrap_or("");
    if time.is_empty() {
        format!("{month} {day}, {year}")
    } else {
        format!("{month} {day}, {year} · {time} UTC")
    }
}

fn group_digits(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn volume_controls(ui: &mut egui::Ui, volume: &mut f32, muted: bool, action: &mut Option<Action>) {
    ui.horizontal(|ui| {
        mute_button(ui, muted, action);
        volume_slider(ui, volume, action);
    });
}

fn mute_button(ui: &mut egui::Ui, muted: bool, action: &mut Option<Action>) {
    let (icon, tooltip) = if muted {
        (Icon::Mute, "Unmute (M)")
    } else {
        (Icon::Volume, "Mute (M)")
    };
    if icons::button(ui, icon, muted, tooltip).clicked() {
        *action = Some(Action::ToggleMute);
    }
}

fn volume_slider(ui: &mut egui::Ui, volume: &mut f32, action: &mut Option<Action>) {
    ui.scope(|ui| {
        ui.spacing_mut().slider_width = 72.0;
        if ui
            .add(
                egui::Slider::new(volume, 0.0..=100.0)
                    .suffix("%")
                    .fixed_decimals(0),
            )
            .changed()
        {
            *action = Some(Action::Volume(*volume));
        }
    });
}

/// The one control that answers a picture that came back behind: the live
/// catch-up in the poll loop handles it by itself, and this does it on demand.
fn live_button(ui: &mut egui::Ui, action: &mut Option<Action>) {
    if ui
        .button("Go live")
        .on_hover_text("Skip to the live edge (L)")
        .clicked()
    {
        *action = Some(Action::GoLive);
    }
}

/// A bar for each bucket: hours of today, days of a week or a month, months of
/// a year or of everything. The scale line says which, because the bar changes
/// unit with the range.
fn stats_chart(ui: &mut egui::Ui, unit: &str, buckets: &[(String, u64)]) {
    let height = 132.0;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );

    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(10), theme::CARD);

    let max = buckets.iter().map(|(_, millis)| *millis).max().unwrap_or(0);
    if max == 0 {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "nothing watched in this range yet",
            egui::FontId::proportional(12.5),
            theme::FAINT,
        );
        return;
    }

    let floor = rect.bottom() - 20.0;
    let span = (floor - (rect.top() + 20.0)).max(1.0);

    // What the tallest bar comes to, so a bar is a figure and not a mood.
    painter.text(
        egui::pos2(rect.left() + 10.0, rect.top() + 9.0),
        egui::Align2::LEFT_CENTER,
        format!("{} {unit}", stats::format_duration(max)),
        egui::FontId::proportional(theme::CAPTION),
        theme::FAINT,
    );
    painter.line_segment(
        [
            egui::pos2(rect.left() + 8.0, floor),
            egui::pos2(rect.right() - 8.0, floor),
        ],
        egui::Stroke::new(1.0, theme::HAIRLINE),
    );

    let count = buckets.len().max(1);
    let slot = (rect.width() - 16.0) / count as f32;
    let width = (slot * 0.6).clamp(2.0, 26.0);
    // As many labels as fit, rather than a fixed six that collide on a narrow
    // panel and thin out on a wide one.
    let fit = ((rect.width() / 46.0) as usize).max(2);
    let step = count.div_ceil(fit).max(1);

    for (index, (label, millis)) in buckets.iter().enumerate() {
        let fraction = *millis as f32 / max as f32;
        let bar_height = (span * fraction).max(if *millis > 0 { 2.0 } else { 0.0 });
        let center = rect.left() + 8.0 + slot * (index as f32 + 0.5);

        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(center - width * 0.5, floor - bar_height),
                egui::pos2(center + width * 0.5, floor),
            ),
            egui::CornerRadius::same(3),
            theme::ACCENT,
        );

        if index % step == 0 {
            painter.text(
                egui::pos2(center, rect.bottom() - 10.0),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(theme::CAPTION),
                theme::FAINT,
            );
        }
    }

    if let Some(pos) = response.hover_pos() {
        let index = (((pos.x - (rect.left() + 8.0)) / slot) as usize).min(count - 1);
        if let Some((label, millis)) = buckets.get(index) {
            response.on_hover_text(format!("{label} · {}", stats::format_duration(*millis)));
        }
    }
}

/// How long ago the last sync happened, in words.
fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 5 {
        "just now".into()
    } else if seconds < 60 {
        format!("{seconds} s ago")
    } else if seconds < 3600 {
        format!("{} min ago", seconds / 60)
    } else {
        format!("{} h ago", seconds / 3600)
    }
}

/// Where the settings live, for the line at the bottom of the panel.
fn config_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "~/Library/Application Support/Rustich/config.conf"
    } else if cfg!(windows) {
        "%APPDATA%\\Rustich\\config.conf"
    } else {
        "~/.config/rustich/config.conf"
    }
}

#[cfg(test)]
mod playback_tests {
    use super::*;

    #[test]
    fn past_broadcast_labels() {
        assert_eq!(format_clock_text(75.4), "1:15");
        assert_eq!(format_clock_text(5436.0), "1:30:36");
        assert_eq!(vod_length_text(5436), "1 h 30 min");
        assert_eq!(vod_length_text(300), "5 min");
        assert_eq!(
            vod_date_text("2026-12-16T18:55:20Z"),
            "Dec 16, 2026 · 18:55 UTC"
        );
        assert_eq!(group_digits(289625), "289,625");
    }

    #[test]
    fn strip_controls_fill_the_title_bar_height() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(560.0, 420.0));
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                let panel = egui::Frame::NONE
                    .fill(theme::BACKGROUND)
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 2,
                        bottom: 2,
                    })
                    .show(root, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                            let _ = ui.allocate_exact_size(
                                egui::vec2(STRIP_CONTROL, STRIP_CONTROL),
                                egui::Sense::click(),
                            );
                            egui::ScrollArea::horizontal()
                                .id_salt("test-strip-scroll")
                                .max_width(400.0)
                                .max_height(STRIP_CONTROL)
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                                        for _ in 0..2 {
                                            let _ = ui.allocate_exact_size(
                                                egui::vec2(120.0, STRIP_CONTROL),
                                                egui::Sense::click(),
                                            );
                                        }
                                    });
                                });
                        });
                    });
                assert_eq!(panel.response.rect.height(), TAB_HEIGHT);
            },
        );
        output.textures_delta.clear();
    }

    #[test]
    fn strip_message_keeps_height_and_sits_right() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(560.0, 100.0));
        let mut left_right = 0.0;
        let mut message_left = 0.0;
        let mut message_right = 0.0;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                let panel = egui::Frame::NONE
                    .fill(theme::BACKGROUND)
                    .inner_margin(egui::Margin {
                        left: 8,
                        right: 8,
                        top: 2,
                        bottom: 2,
                    })
                    .show(root, |ui| {
                        let message_max = (ui.available_width() * 0.35).clamp(120.0, 280.0);
                        egui::Sides::new()
                            .height(STRIP_CONTROL)
                            .spacing(10.0)
                            .shrink_left()
                            .show(
                                ui,
                                |ui| {
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(STRIP_CONTROL, STRIP_CONTROL),
                                        egui::Sense::click(),
                                    );
                                    left_right = rect.max.x;
                                },
                                |ui| {
                                    ui.set_max_width(message_max);
                                    let response = ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(
                                                "a message that is long enough to need truncating",
                                            )
                                            .small(),
                                        )
                                        .truncate(),
                                    );
                                    message_left = response.rect.min.x;
                                    message_right = response.rect.max.x;
                                },
                            );
                    });
                assert_eq!(panel.response.rect.height(), TAB_HEIGHT);
            },
        );
        output.textures_delta.clear();
        assert!(
            message_right <= screen.right() - 8.0 + 0.5,
            "message ends at {message_right}"
        );
        assert!(
            message_left >= left_right,
            "message starts at {message_left}, left ends at {left_right}"
        );
    }

    #[test]
    fn auto_reload_keeps_current_quality() {
        let variants = [720, 480].map(|height| Variant {
            label: height.to_string(),
            height: Some(height),
            bandwidth: height.into(),
            audio_only: false,
            url: String::new(),
        });
        assert_eq!(
            Reopen::Keep.variant(Quality::Auto, &variants, None, 1),
            Some(1)
        );
        assert_eq!(
            Reopen::Default.variant(Quality::Auto, &variants, None, 1),
            Some(0)
        );
    }
}
