use std::collections::{HashMap, VecDeque};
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
use crate::mpv::Player;
use crate::proxy::{Proxy, Snapshot};
use crate::stats::{self, Stats};
use crate::theme;
use crate::twitch::{self, Quality, Variant};
use crate::update::{self, Release};
use crate::util::normalize_channel;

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
/// The tab strip's height.
const TAB_HEIGHT: f32 = 40.0;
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
/// How long they take to fade, in seconds.
const CHROME_FADE: f32 = 0.18;
/// How long a tab switch takes to fade its picture in, in seconds.
const SWITCH_FADE: f32 = 0.16;
/// How far behind the end of its buffer a picture has to be before *Live*
/// counts it as lag: mpv tops the buffer up a segment at a time, so the end of
/// it is never exactly the picture.
const LIVE_GAP: f64 = 0.75;

/// How many channels a grid holds: each one is a decoder of its own.
const MAX_TILES: usize = 4;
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
}

impl Tile {
    fn open(
        channel: String,
        variants: Vec<Variant>,
        index: usize,
        block_ads: bool,
    ) -> Result<Tile, String> {
        let Some(variant) = variants.get(index).cloned() else {
            return Err(format!("{channel} has no playable stream"));
        };

        let headers = HEADERS
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let proxy = Proxy::start(variant.url.clone(), headers, block_ads)?;
        let player = Player::new()?;
        let url = proxy.url();
        let callback = player.render_callback();

        Ok(Tile {
            channel,
            variants,
            index,
            callback,
            url,
            proxy,
            player,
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

/// A warm tab has players. A cold tab keeps its place in the strip.
struct Tab {
    grid: bool,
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
            Some(_) => theme::LIVE,
            None => theme::FAINT,
        }
    }
}

enum LoginUpdate {
    Code { code: String, url: String },
    Finished(Result<Account, String>),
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
    refresh_at: Option<Instant>,
    drafts: HashMap<String, String>,
    send: Option<(String, Receiver<Result<(), String>>)>,
    send_error: Option<(String, String)>,
}

impl TwitchUi {
    fn tick(&mut self, ctx: &egui::Context, favorites: &[String]) {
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

        if let Some((channel, rx)) = &self.send {
            let result = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err(
                    "Could not confirm that Twitch posted your message.".into(),
                )),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                match result {
                    Ok(()) => {
                        self.drafts.remove(channel);
                    }
                    Err(err) if err == account::SIGN_IN_AGAIN => self.session_ended(err),
                    Err(err) => self.send_error = Some((channel.clone(), err)),
                }
                self.send = None;
            }
        }

        if self.login.is_some() || self.channels_rx.is_some() || self.send.is_some() {
            ctx.request_repaint_after(Duration::from_millis(125));
        } else if let Some(at) = self.refresh_at {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
    }

    fn session_ended(&mut self, message: String) {
        self.account = None;
        self.channels.clear();
        self.channels_rx = None;
        self.channels_error = None;
        self.refresh_at = None;
        self.login_error = Some(message);
    }

    fn account_controls(&mut self, ui: &mut egui::Ui, show_setup: bool) {
        let ctx = ui.ctx().clone();
        if let Some(account) = &self.account {
            let sign_out = ui
                .horizontal_wrapped(|ui| {
                    ui.label(format!("Signed in as {}", account.login));
                    ui.add_enabled(self.send.is_none(), egui::Button::new("Sign out"))
                        .clicked()
                })
                .inner;
            if sign_out {
                *self = Self {
                    client_id_input: std::mem::take(&mut self.client_id_input),
                    favorite_input: std::mem::take(&mut self.favorite_input),
                    ..Self::default()
                };
            }
        } else if self.login.is_some() {
            if let Some((code, url)) = &self.activation {
                ui.horizontal_wrapped(|ui| {
                    ui.hyperlink_to("Open Twitch to sign in", url);
                    ui.label(format!("Code: {code}"));
                    if ui.small_button("Copy").clicked() {
                        ctx.copy_text(code.clone());
                    }
                });
            } else {
                ui.label("Getting a sign-in code…");
            }
            if ui.small_button("Cancel").clicked() {
                self.login = None;
                self.login_cancel = None;
                self.activation = None;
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
            ui.label(
                egui::RichText::new("Sign in to send a message")
                    .small()
                    .color(theme::MUTED),
            );
            self.account_controls(ui, false);
            return;
        };
        ui.label(
            egui::RichText::new(format!("Chatting as {}", account.login))
                .small()
                .color(theme::MUTED),
        );
        let draft = self.drafts.entry(channel.to_owned()).or_default();
        let editable = !self
            .send
            .as_ref()
            .is_some_and(|(pending, _)| pending == channel);
        let submit = ui
            .horizontal(|ui| {
                let edit = ui.add_enabled(
                    editable,
                    egui::TextEdit::singleline(draft)
                        .id_salt(("twitch-chat-draft", channel))
                        .hint_text("Send a message")
                        .char_limit(500)
                        .desired_width((ui.available_width() - 90.0).max(80.0)),
                );
                let ready = self.send.is_none() && !draft.trim().is_empty();
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let send =
                    ui.add_enabled(ready, theme::primary("Send")).clicked() || (ready && enter);
                if send && enter {
                    edit.request_focus();
                }
                send
            })
            .inner;
        if submit {
            let text = draft.clone();
            let name = channel.to_owned();
            let (tx, rx) = mpsc::channel();
            self.send = Some((name.clone(), rx));
            self.send_error = None;
            std::thread::spawn(move || {
                let _ = tx.send(account.send(&name, &text));
            });
            ui.ctx().request_repaint();
        }
        if !editable {
            ui.label("Sending…");
        }
        if let Some((_, err)) = self.send_error.as_ref().filter(|(name, _)| name == channel) {
            ui.colored_label(theme::WARN, err);
        }
    }
}

pub struct App {
    config: Config,
    twitch_ui: TwitchUi,
    /// The field under the tab strip, and on the home screen.
    channel_input: String,
    /// What is typed into the grid card's field.
    multi_input: String,
    /// The open tabs, and which one is showing; none is the home screen.
    tabs: Vec<Tab>,
    active: Option<usize>,
    /// One lookup at a time, and the tab it belongs to.
    resolving: Option<(usize, StreamLookup)>,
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
    window_before_pip: Option<(egui::Vec2, Option<egui::Pos2>)>,
    /// The size and place the window had before it covered the monitor on
    /// Windows, where fullscreen is this app's own.
    #[cfg_attr(not(windows), allow(dead_code))]
    window_before_full: Option<(Option<egui::Vec2>, Option<egui::Pos2>)>,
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
    awake: KeepAwake,
    watch_at: Instant,
    update_rx: Option<Receiver<Result<Release, String>>>,
    download_rx: Option<Receiver<Result<PathBuf, String>>>,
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
    /// Where the accent line under the tab strip is, and how wide, which is
    /// what glides to the tab that is showing.
    glide_x: f32,
    glide_w: f32,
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
        let panel = if config.chatterino {
            Panel::None
        } else {
            Panel::Chat
        };

        let mut app = App {
            view: View::Watch,
            panel,
            stats_range: stats::Range::Week,
            stats: Stats::load(),
            awake: KeepAwake::new(),
            watch_at: Instant::now(),
            update_rx: None,
            download_rx: None,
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
            glide_x: 0.0,
            glide_w: 0.0,
            // The strip is there at launch, so the tabs are found without
            // hunting for the top edge.
            strip: 1.0,
            strip_at: Instant::now(),
            strip_rect: None,
            scroll_strip: None,
            retired: Vec::new(),
            twitch_ui: TwitchUi {
                client_id_input: config.twitch_client_id.clone(),
                ..TwitchUi::default()
            },
            config,
            channel_input,
            multi_input: String::new(),
            tabs,
            active: None,
            resolving: None,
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
        let Some(url) = self
            .release
            .as_ref()
            .and_then(|release| release.asset.clone())
        else {
            return;
        };
        let Some(dir) = crate::config::directory().map(|dir| dir.join("update")) else {
            return;
        };

        self.update_status = "downloading the new build…".to_string();

        let (sender, receiver) = mpsc::channel();
        self.download_rx = Some(receiver);
        std::thread::spawn(move || {
            let _ = sender.send(update::download(&url, &dir));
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
            .position(|tab| !tab.grid && tab.channels.first() == Some(&channel))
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
            .filter(|tab| !tab.grid)
            .filter_map(|tab| tab.channels.first().cloned())
            .collect();
        self.dirty = true;
    }

    /// Starts the lookups a cold tab needs, one channel at a time.
    fn start_tab(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if tab.pending.is_some() || !tab.queue.is_empty() || !tab.tiles.is_empty() {
            return;
        }

        tab.error = None;
        tab.queue = tab.channels.clone().into();
        tab.auto.reopened(Instant::now());
        self.chrome = 1.0;
        self.lookup_next(index);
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
            self.panel = Panel::Chat;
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
        match Tile::open(
            channel.clone(),
            tile.variants.clone(),
            index,
            self.config.block_ads,
        ) {
            Ok(mut fresh) => {
                fresh.pinned = if matches!(reopen, Reopen::Pin(_)) {
                    Some(index)
                } else {
                    tile.pinned
                };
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
    /// A stream that stalls for a second and plays on from where it stopped
    /// stays that second behind for as long as it is left alone, which is the
    /// sort of lag nobody notices until a goal is spoiled by chat. Where the
    /// edge is, mpv knows (`Player::seek_live`); this decides only whether the
    /// picture is far enough behind to be worth the jump.
    fn go_live(&mut self) {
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

        let at_edge = tile.player.live_lag().map(|lag| lag <= LIVE_GAP);
        if at_edge == Some(true) {
            self.message("already at the live edge");
            return;
        }

        if tile.player.seek_live() {
            // A jump is not smooth playing: Auto waits out its grace again
            // before it considers a step up.
            tab.auto.reopened(Instant::now());
            self.message("jumped to the live edge");
            return;
        }

        // mpv would not seek: reopening the stream is the other way to the
        // edge, at the cost of its buffer.
        if self.restart(index, focus, Reopen::Keep) {
            self.message("reopened at the live edge");
        }
    }

    /// Fullscreen on Windows, done here instead of by the window manager: the
    /// window has no frame, so fullscreen is this window covering the monitor
    /// and sitting above the taskbar.
    ///
    /// The system's own borderless fullscreen was leaving the top of the screen
    /// to whatever was behind it — a bar across the top of an otherwise
    /// fullscreen picture. This pins the window to the monitor's corner, gives
    /// it the monitor's size and puts the size and place it had back on the way
    /// out. A monitor to the right of the main one is not measured here, so a
    /// window on one falls back to the system's own fullscreen.
    #[cfg(windows)]
    fn windows_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        if !on {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
            if let Some((size, position)) = self.window_before_full.take() {
                if let Some(size) = size {
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                }
                if let Some(position) = position {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
                }
            }
            return;
        }

        let info = ctx.input(|i| i.viewport().clone());
        let Some(monitor) = info.monitor_size else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            return;
        };

        let position = info.outer_rect.map(|rect| rect.min);
        let beside = position
            .map(|position| {
                position.x < 0.0
                    || position.y < 0.0
                    || position.x >= monitor.x
                    || position.y >= monitor.y
            })
            .unwrap_or(false);
        if beside {
            // Another monitor: only the one whose corner is known is measured.
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
            return;
        }

        self.window_before_full = Some((info.inner_rect.map(|rect| rect.size()), position));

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

    /// Loading, playback state mirroring and the occasional config write.
    fn tick(&mut self, ctx: &egui::Context) {
        // The players of a tab that was stopped or closed, and of a tile that
        // was reloaded, are let go here: the frame that was on screen when they
        // were asked for has been painted by now, so nothing is still holding a
        // paint callback for them.
        self.retired.clear();
        self.chatterino.reap();
        self.twitch_ui.tick(ctx, &self.config.favorites);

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

        if let Some(receiver) = self.update_rx.take() {
            match receiver.try_recv() {
                Ok(Ok(release)) => {
                    self.update_status = if update::newer(&release.version, update::current()) {
                        format!(
                            "{} is out; this build is {}",
                            release.version,
                            update::current()
                        )
                    } else {
                        format!("up to date ({})", update::current())
                    };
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
                Ok(Ok(path)) => match update::install(&path) {
                    Ok(()) => {
                        // The unpacking script waits for this process to go.
                        self.stats.save();
                        self.config.save();
                        std::process::exit(0);
                    }
                    Err(err) => self.update_status = err,
                },
                Ok(Err(err)) => self.update_status = err,
                Err(TryRecvError::Empty) => {
                    self.download_rx = Some(receiver);
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
                Err(TryRecvError::Disconnected) => {
                    self.update_status = "download failed".to_string();
                }
            }
        }

        self.stats.save_if_due();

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
        let embedded = self
            .tabs
            .iter()
            .flat_map(|tab| tab.tiles.iter())
            .all(|tile| tile.player.render_error().is_none());
        let painted: u64 = self
            .tabs
            .iter()
            .flat_map(|tab| tab.tiles.iter())
            .map(|tile| tile.player.rendered_frames())
            .sum();
        if painted != self.last_painted || !embedded {
            self.last_painted = painted;
            ctx.request_repaint();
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
            for (tab_index, tile_index) in failed.into_iter().rev() {
                let channel = self
                    .tabs
                    .get(tab_index)
                    .and_then(|tab| tab.tiles.get(tile_index))
                    .map(|tile| tile.channel.clone());

                if let Some(tab) = self.tabs.get_mut(tab_index) {
                    if tile_index < tab.tiles.len() {
                        let gone = tab.tiles.remove(tile_index);
                        self.retired.push(gone);
                    }
                    if tab.focus == tile_index {
                        tab.focus = tile_index.saturating_sub(1);
                    }
                    tab.focus = tab.focus.min(tab.tiles.len().saturating_sub(1));
                }
                if let Some(channel) = channel {
                    notes.push(format!("{channel} could not be drawn here"));
                }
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
            for tab in self.tabs.iter_mut() {
                for tile in tab.tiles.iter_mut() {
                    tile.paused = tile.player.flag("pause").unwrap_or(tile.paused);
                    tile.stalled = tile.player.flag("paused-for-cache").unwrap_or(false);
                    tile.buffering = tile.stalled || tile.player.flag("core-idle").unwrap_or(false);
                    tile.ended = tile.player.flag("eof-reached").unwrap_or(false);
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

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Open(input) => self.open_tab(input),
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
                self.fullscreen = on;
                #[cfg(windows)]
                self.windows_fullscreen(ctx, on);
                #[cfg(not(windows))]
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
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
                    // Fullscreen and a small window do not mix.
                    if self.fullscreen {
                        self.fullscreen = false;
                        #[cfg(windows)]
                        self.windows_fullscreen(ctx, false);
                        #[cfg(not(windows))]
                        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                    }

                    let info = ctx.input(|i| i.viewport().clone());
                    let size = info
                        .inner_rect
                        .map(|rect| rect.size())
                        .unwrap_or(egui::vec2(1040.0, 660.0));
                    self.window_before_pip = Some((size, info.outer_rect.map(|rect| rect.min)));

                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
                    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(PIP_MIN));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(PIP_SIZE));
                } else {
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::Normal,
                    ));
                    if let Some((size, position)) = self.window_before_pip.take() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(WINDOW_MIN));
                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                        if let Some(position) = position {
                            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
                        }
                    }
                }
            }
            Action::CheckUpdates => self.check_updates(),
            Action::DownloadUpdate => self.download_update(),
            Action::OpenRelease => {
                if let Some(release) = &self.release {
                    update::open(&release.page);
                }
            }
            Action::ResetStats => self.stats.clear(),
            Action::Forget(channel) => {
                self.config.forget(&channel);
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
                self.config.recents.clear();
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
                        && tab.tiles.len() + tab.queue.len() < MAX_TILES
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

                if let Some(tab) = self.tabs.get_mut(index) {
                    if tile < tab.tiles.len() && tab.tiles.len() > 1 {
                        let gone = tab.tiles.remove(tile);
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

    /// Watch time: a range, a bar chart of it, and the channels in it. Shown in
    /// the right column, on the player or on the home screen.
    fn stats_panel(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for range in stats::Range::ALL {
                if ui
                    .selectable_label(self.stats_range == range, range.label())
                    .on_hover_text(range.hint())
                    .clicked()
                {
                    self.stats_range = range;
                }
            }
        });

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
                ui.horizontal_wrapped(|ui| {
                    if ui.button(channel).on_hover_text("Open channel").clicked() {
                        *action = Some(Action::Open(channel.clone()));
                    }
                    ui.label(stats::format_duration(*millis));
                });
            }
        }

        // Deleting a record that cannot be rebuilt asks twice.
        ui.add_space(10.0);
        if self.confirm_reset {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Delete all watch time?").color(theme::DANGER));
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
            .on_hover_text("clear every recorded hour and day")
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
            theme::setting(ui, "Chat", |ui| {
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
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.config.chatterino_path)
                            .hint_text("chatterino.exe, if it is elsewhere")
                            .desired_width(180.0),
                    )
                    .on_hover_text(
                        "Its installer puts nothing on the PATH; leave this empty \
                             unless it was installed somewhere else",
                    )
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
                    if ui.small_button("Check now").clicked() {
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
        )
        .on_hover_text(format!("Kept in {}", config_hint()));

        let newer = self
            .release
            .as_ref()
            .map(|release| update::newer(&release.version, update::current()))
            .unwrap_or(false);
        if newer {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if self
                    .release
                    .as_ref()
                    .map(|release| release.asset.is_some())
                    .unwrap_or(false)
                    && ui.add(theme::primary("Download and install")).clicked()
                {
                    *action = Some(Action::DownloadUpdate);
                }
                if ui.button("Release page").clicked() {
                    *action = Some(Action::OpenRelease);
                }
            });
        }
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

        egui::Area::new(egui::Id::unique("rustich-strip"))
            .fixed_pos(egui::pos2(content.left(), content.top() - slide))
            .order(egui::Order::Foreground)
            .interactable(self.strip > 0.4)
            .show(ctx, |ui| {
                ui.set_width(content.width());
                ui.multiply_opacity(self.strip);

                let panel = egui::Frame::NONE
                    .fill(theme::BACKGROUND)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        let mut showing: Option<egui::Rect> = None;

                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(self.active.is_some(), egui::Button::new("Home"))
                                .on_hover_text("Show Home without closing your tabs")
                                .clicked()
                            {
                                *action = Some(Action::Home);
                            }
                            if ui.button("New tab").clicked() {
                                *action = Some(Action::Add);
                            }
                            let room = ui.available_width().max(1.0);
                            egui::ScrollArea::horizontal()
                                .id_salt("rustich-tab-scroll")
                                .max_width(room)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for index in 0..self.tabs.len() {
                                            if let Some(rect) = self.tab_button(ui, index, action) {
                                                showing = Some(rect);
                                            }
                                        }
                                    });
                                });
                        });

                        // The accent line under the tab that is showing glides
                        // to whichever one is picked. One lerp a frame, and a
                        // repaint is only asked for while it is still moving.
                        if let Some(target) = showing {
                            if self.glide_w <= 0.0 {
                                self.glide_x = target.left();
                                self.glide_w = target.width();
                            }
                            let dt = ui.ctx().input(|i| i.stable_dt).clamp(0.0, 0.05);
                            let approach = (dt * 18.0).min(1.0);
                            self.glide_x += (target.left() - self.glide_x) * approach;
                            self.glide_w += (target.width() - self.glide_w) * approach;

                            if (target.left() - self.glide_x).abs() > 0.5
                                || (target.width() - self.glide_w).abs() > 0.5
                            {
                                ui.ctx().request_repaint();
                            }

                            ui.painter().with_clip_rect(ui.clip_rect()).rect_filled(
                                egui::Rect::from_min_size(
                                    egui::pos2(self.glide_x, target.bottom() + 1.0),
                                    egui::vec2(self.glide_w.max(8.0), 2.0),
                                ),
                                egui::CornerRadius::same(1),
                                theme::ACCENT,
                            );
                        }

                        if let Some(message) = message {
                            ui.ctx().request_repaint_after(Duration::from_millis(500));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(egui::RichText::new("·").color(theme::WARN));
                                ui.label(egui::RichText::new(message).small().color(theme::MUTED));
                            });
                        }
                    });

                self.strip_rect = Some(panel.response.rect);
            });

        self.ui_add(ctx, action);
    }

    /// One tab: a dot for what it is doing, its name, and a way to close it.
    /// Returns where it was drawn while it is the one showing, for the accent
    /// line that glides under it.
    fn tab_button(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        action: &mut Option<Action>,
    ) -> Option<egui::Rect> {
        let tab = self.tabs.get(index)?;
        let title = tab.title();
        let state = tab.state();
        let selected = self.active == Some(index);

        let mut pick = false;
        let mut close = false;

        let inner = egui::Frame::NONE
            .fill(if selected {
                theme::CARD
            } else {
                egui::Color32::TRANSPARENT
            })
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.0, state);

                    let label = ui.add(
                        egui::Label::new(egui::RichText::new(&title).color(if selected {
                            theme::TEXT
                        } else {
                            theme::MUTED
                        }))
                        .truncate()
                        .sense(egui::Sense::click()),
                    );
                    if label
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        pick = true;
                    }

                    if ui
                        .add(egui::Button::new("Close"))
                        .on_hover_text("close this tab")
                        .clicked()
                    {
                        close = true;
                    }
                });
            });

        // A tab picked with Ctrl+Tab may sit past the end of the strip.
        if selected && self.scroll_strip == Some(index) {
            inner.response.scroll_to_me(Some(egui::Align::Center));
            self.scroll_strip = None;
        }

        let rect = inner.response.rect;

        if pick {
            *action = Some(Action::Activate(index));
        }
        if close {
            *action = Some(Action::CloseTab(index));
        }

        if selected {
            Some(rect)
        } else {
            None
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
            .map(|tab| tab.grid && tab.tiles.len() < MAX_TILES)
            .unwrap_or(false);

        let mut close = false;
        let mut open = false;
        let mut add = false;

        // Under the strip, wherever it happens to be: it floats now.
        let top = self.strip_rect.map_or(TAB_HEIGHT, |rect| rect.bottom());
        egui::Area::new(egui::Id::unique("rustich-add"))
            .fixed_pos(egui::pos2(8.0, top))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                theme::card().show(ui, |ui| {
                    ui.set_width(300.0);
                    ui.label(
                        egui::RichText::new(if grid {
                            "Open a channel, or add it to the grid"
                        } else {
                            "Open a channel"
                        })
                        .strong(),
                    );

                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.add_input)
                            .hint_text("channel or twitch.tv/channel")
                            .desired_width(f32::INFINITY),
                    );
                    if std::mem::take(&mut self.focus_add) {
                        edit.request_focus();
                    }
                    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    ui.horizontal(|ui| {
                        if ui.add(theme::primary("Open")).clicked() || enter {
                            open = true;
                        }
                        if grid && ui.button("Add to grid").clicked() {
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
        if close {
            self.add_open = false;
        }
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
                        ui.add_space(self.strip_rect.map_or(24.0, |rect| rect.height() + 12.0));

                        // Keep the main actions in one centered column.
                        let available = ui.available_width();
                        let wide = available >= 900.0;
                        let width = if wide {
                            760.0
                        } else {
                            (available - 32.0).clamp(280.0, 560.0)
                        };
                        let margin = ((available - width) / 2.0).max(16.0);

                        ui.horizontal(|ui| {
                            ui.add_space(margin);
                            ui.vertical(|ui| {
                                ui.set_width(width);
                                self.header(ui);
                                ui.add_space(18.0);

                                match self.view {
                                    View::Stats => {
                                        theme::card().show(ui, |ui| self.stats_panel(ui, action));
                                    }
                                    View::Settings => self.settings_card(ui, action),
                                    View::Watch => {
                                        self.open_channel_field(ui, action);
                                        ui.add_space(12.0);
                                        self.following_screen(ui, action);
                                        self.channel_screen(ui, action);
                                    }
                                }
                            });
                        });
                        ui.add_space(24.0);
                    });
            });
    }

    /// The top of the home column: the name and the three views.
    fn header(&mut self, ui: &mut egui::Ui) {
        egui::Sides::new().show(
            ui,
            |ui| {
                ui.label(egui::RichText::new("Rustich").size(theme::TITLE).strong());
            },
            |ui| {
                for (view, title) in [
                    (View::Settings, "Settings"),
                    (View::Stats, "Stats"),
                    (View::Watch, "Watch"),
                ] {
                    if ui.selectable_label(self.view == view, title).clicked() {
                        self.view = view;
                    }
                }
            },
        );
    }

    fn open_channel_field(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let mut submit = false;
        theme::card().show(ui, |ui| {
            ui.label(egui::RichText::new("Open a channel").size(20.0).strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.channel_input)
                        .hint_text("channel or twitch.tv/channel")
                        .desired_width((ui.available_width() - 80.0).max(120.0)),
                );
                if edit.changed() {
                    self.dirty = true;
                }

                let ready = !self.channel_input.trim().is_empty();
                if ui.add_enabled(ready, theme::primary("Open")).clicked() {
                    submit = true;
                }
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
            });
        });
        if submit {
            *action = Some(Action::Open(self.channel_input.clone()));
        }
    }

    fn channel_screen(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let recents = self.config.recents.clone();
        if !recents.is_empty() {
            ui.add_space(18.0);
            ui.heading("Recent channels");
            ui.horizontal_wrapped(|ui| {
                for name in &recents {
                    if ui.button(name).clicked() {
                        *action = Some(Action::Open(name.clone()));
                    }
                }
            });
            ui.collapsing("Manage recent channels", |ui| {
                for name in &recents {
                    if ui.button(format!("Remove {name}")).clicked() {
                        *action = Some(Action::Forget(name.clone()));
                    }
                }
                if self.confirm_recents {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Confirm clear history").clicked() {
                            *action = Some(Action::ForgetEverything);
                            self.confirm_recents = false;
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_recents = false;
                        }
                    });
                } else if ui.button("Clear history").clicked() {
                    self.confirm_recents = true;
                }
            });
        }

        ui.add_space(16.0);
        self.multi_card(ui, action);
    }

    /// The channels a grid would open, four at most: picked from the recents in
    /// a click each, or typed in, and started with one button.
    fn following_screen(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        theme::card().show(ui, |ui| {
            ui.heading("Live now");
            ui.label(
                egui::RichText::new("Your Twitch follows and Rustich favorites")
                    .color(theme::MUTED),
            );
            if self.twitch_ui.account.is_none() {
                self.twitch_ui.account_controls(ui, true);
            }
            let favorite = &mut self.twitch_ui.favorite_input;
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(favorite)
                        .hint_text("Channel name or Twitch link")
                        .desired_width((ui.available_width() - 130.0).max(80.0)),
                );
                let ready = normalize_channel(favorite)
                    .is_some_and(|name| name.len() <= 25 && !self.config.favorites.contains(&name));
                if ui
                    .add_enabled(ready, egui::Button::new("Add favorite"))
                    .clicked()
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
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(name).clicked() {
                            *action = Some(Action::Open(name.to_owned()));
                        }
                        let (status, color) = match live {
                            Some(true) => ("Live", theme::LIVE),
                            Some(false) => ("Offline", theme::MUTED),
                            None => ("Status unknown", theme::MUTED),
                        };
                        ui.colored_label(color, status);
                        ui.menu_button("Channel actions", |ui| {
                            if ui
                                .button(if pinned {
                                    "Remove favorite"
                                } else {
                                    "Save as favorite"
                                })
                                .clicked()
                            {
                                *action = Some(Action::ToggleFavorite(name.to_owned()));
                                ui.close();
                            }
                            ui.hyperlink_to(
                                "Follow or unfollow on Twitch",
                                format!("https://www.twitch.tv/{name}"),
                            );
                        });
                    });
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
                    ui.label(egui::RichText::new("Grid").strong());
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
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.multi_input)
                        .hint_text("channel to add")
                        .desired_width((ui.available_width() - 84.0).max(120.0)),
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    add = true;
                }
                if ui
                    .add_enabled(
                        !full && !self.multi_input.trim().is_empty(),
                        theme::primary("Add"),
                    )
                    .clicked()
                {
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
                    for name in &spare {
                        if ui.small_button(name.as_str()).clicked() {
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
                    .clicked()
                {
                    *action = Some(Action::OpenGrid(self.config.multi.clone()));
                }

                // Clearing the list asks once, like every other thing that
                // throws work away.
                if !picked.is_empty() {
                    if self.confirm_clear {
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
            ui.label(egui::RichText::new("Settings").strong());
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
        if !ctx.egui_wants_keyboard_input() {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) {
                *action = Some(Action::TogglePause);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::L)) {
                *action = Some(Action::GoLive);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::M)) {
                *action = Some(Action::ToggleMute);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F))
                || (fullscreen
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)))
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

        // Keep controls visible in windowed mode. In fullscreen, reveal them
        // on pointer activity or when a control has keyboard focus.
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
        let paused = self.tabs[index]
            .tiles
            .get(focus)
            .map(|tile| tile.paused)
            .unwrap_or(false);

        // A column being open used to keep them up: the chat pinned the bar over
        // the picture for as long as it was there, and a bar that never goes
        // away is the stripe that burns into a screen. Only a paused picture,
        // the bar itself and the bottom of the picture hold them now, and the
        // bottom of the column beside it is reading chat, not asking for them.
        let target = if !fullscreen
            || ctx.egui_wants_keyboard_input()
            || paused
            || holding
            || near_bottom
            || !resting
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
        // quality, and whether it is live. In a grid the tiles carry it.
        if tiles == 1 && !self.pip && self.chrome > 0.02 {
            let Some(tile) = self.tabs[index].tiles.first() else {
                return;
            };
            let snapshot = tile.proxy.snapshot();
            let (status, colour) = status_text(tile, &snapshot);
            egui::Area::new(egui::Id::unique("rustich-badge"))
                .fixed_pos(video.left_top() + egui::vec2(16.0, 14.0))
                .pivot(egui::Align2::LEFT_TOP)
                .interactable(false)
                .constrain_to(video)
                .show(&ctx, |ui| {
                    ui.multiply_opacity(self.chrome);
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
        // Chat draws its own header.
        let heading = match self.panel {
            Panel::Chat => None,
            Panel::Stats => Some("Watch time"),
            Panel::Settings => Some("Settings"),
            Panel::None => return,
        };
        let panel = self.panel;
        let mut close = false;

        egui::Panel::right("rustich-column")
            .exact_size(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(theme::chat_column())
            .show(root, |ui| {
                // Under the strip while it is down: the column runs the height
                // of the window and the strip floats over its top.
                ui.add_space(self.strip_rect.map_or(0.0, |rect| rect.height()));

                // Keep the composer and the chat header outside the log's scroll area.
                if panel == Panel::Chat {
                    if let Some(channel) = channel.as_deref() {
                        egui::Panel::bottom("rustich-chat-compose")
                            .resizable(false)
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(0, 8)))
                            .show(ui, |ui| {
                                self.twitch_ui.compose(ui, channel);
                                ui.hyperlink_to(
                                    "Open chat on Twitch",
                                    format!("https://www.twitch.tv/popout/{channel}/chat"),
                                );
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
                                .add(egui::Button::new("Close panel"))
                                .on_hover_text("close this column")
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
                            Panel::Stats => self.stats_panel(ui, action),
                            Panel::Settings => self.settings_panel(ui, action),
                            _ => {}
                        });
                }
            });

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
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut action: Option<Action> = None;
        let ctx = ui.ctx();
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
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;

            let (dot, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.5, colour);

            ui.label(egui::RichText::new(&tile.channel).strong());
            if let Some(variant) = tile.variants.get(tile.index) {
                ui.label(
                    egui::RichText::new(variant.label.clone())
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
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.spacing_mut().item_spacing.y = 6.0;

            if pip {
                if ui
                    .button(if tile.paused { "Play" } else { "Pause" })
                    .on_hover_text("Space")
                    .clicked()
                {
                    *action = Some(Action::TogglePause);
                }
                live_button(ui, action);
                mute_button(ui, muted, action);
                if ui
                    .button("Expand")
                    .on_hover_text("P leaves picture-in-picture")
                    .clicked()
                {
                    *action = Some(Action::TogglePip);
                }
                if ui.button("Stop").clicked() {
                    *action = Some(Action::Stop);
                }
                return;
            }

            if ui
                .button(if tile.paused { "Play" } else { "Pause" })
                .on_hover_text("Space")
                .clicked()
            {
                *action = Some(Action::TogglePause);
            }

            live_button(ui, action);

            let wide = room >= 510.0;
            if wide {
                volume_controls(ui, volume, muted, action);
            } else {
                mute_button(ui, muted, action);
            }
            if ui
                .selectable_label(panel == Panel::Chat, "Chat")
                .on_hover_text("Toggle chat (C)")
                .clicked()
            {
                *action = Some(Action::Panel(Panel::Chat));
            }
            let full_label = if fullscreen {
                "Exit fullscreen"
            } else {
                "Fullscreen"
            };
            if ui
                .button(full_label)
                .on_hover_text("Toggle fullscreen (F)")
                .clicked()
            {
                *action = Some(Action::Fullscreen(!fullscreen));
            }

            ui.menu_button("More", |ui| {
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

fn volume_controls(ui: &mut egui::Ui, volume: &mut f32, muted: bool, action: &mut Option<Action>) {
    ui.horizontal(|ui| {
        mute_button(ui, muted, action);
        volume_slider(ui, volume, action);
    });
}

fn mute_button(ui: &mut egui::Ui, muted: bool, action: &mut Option<Action>) {
    if ui
        .button(if muted { "Unmute" } else { "Mute" })
        .on_hover_text("M")
        .clicked()
    {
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

/// The one control that answers a picture that came back behind: a rebuffer
/// plays on from where it stopped, and nothing brings it forward on its own.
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
