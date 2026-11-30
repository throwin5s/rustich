use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

use std::path::PathBuf;

use crate::awake::KeepAwake;
use crate::chat::Chat;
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Loading,
    Playing,
}

enum Action {
    Watch(String),
    Stop,
    TogglePause,
    ToggleMute,
    Fullscreen(bool),
    SwitchVariant(usize),
    Next(bool),
    ToggleChat,
    TogglePip,
    Volume(f32),
    Quality(Quality),
    BlockAds(bool),
    ToggleStats,
    ToggleSettings,
    CheckUpdates,
    DownloadUpdate,
    OpenRelease,
    ResetStats,
    ForgetEverything,
}

/// Which panels and modes are on, for the control bar.
#[derive(Clone, Copy, Default)]
struct Panels {
    chat: bool,
    stats: bool,
    settings: bool,
    pip: bool,
}

/// The size of the picture-in-picture window, 16:9.
const PIP_SIZE: egui::Vec2 = egui::vec2(420.0, 236.0);
/// How far from the right edge it sits.
const PIP_MARGIN: f32 = 24.0;
/// How far from the bottom, which clears a taskbar or a dock.
const PIP_BOTTOM: f32 = 72.0;
/// The smallest the window goes while it is in picture-in-picture; without
/// lowering this, Windows clamps the window back to the normal minimum size.
const PIP_MIN: egui::Vec2 = egui::vec2(240.0, 140.0);
/// The smallest size of a normal window, restored when leaving.
const WINDOW_MIN: egui::Vec2 = egui::vec2(560.0, 420.0);

struct Playing {
    channel: String,
    variants: Vec<Variant>,
    index: usize,
    callback: Arc<egui_glow::CallbackFn>,
    url: String,
    loaded: bool,
    paused: bool,
    buffering: bool,
    position: Option<f64>,
}

pub struct App {
    config: Config,
    channel_input: String,
    stage: Stage,
    player: Option<Player>,
    proxy: Option<Proxy>,
    playing: Option<Playing>,
    resolving: Option<Receiver<(String, Result<Vec<Variant>, String>)>>,
    error: Option<String>,
    notice: Option<String>,
    fullscreen: bool,
    pip: bool,
    window_before_pip: Option<(egui::Vec2, Option<egui::Pos2>)>,
    dirty: bool,
    last_save: Instant,
    autoplay: Option<String>,
    debug: bool,
    frames: u64,
    chat: Option<Chat>,
    chat_open: bool,
    poll_at: Instant,
    auto_at: Instant,
    margin: f32,
    last_painted: u64,
    view: View,
    stats_open: bool,
    stats_range: stats::Range,
    settings_open: bool,
    stats: Stats,
    awake: KeepAwake,
    watch_at: Instant,
    update_rx: Option<Receiver<Result<Release, String>>>,
    download_rx: Option<Receiver<Result<PathBuf, String>>>,
    release: Option<Release>,
    update_status: String,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, autoplay: Option<String>) -> App {
        crate::theme::apply(&cc.egui_ctx);

        if let Some(font) = crate::fonts::install(&cc.egui_ctx) {
            if std::env::var_os("RUSTICH_DEBUG").is_some() {
                eprintln!("[rustich] ui font: {font}");
            }
        }

        let config = Config::load();
        let channel_input = config.channel.clone();

        let mut app = App {
            view: View::Watch,
            stats_open: false,
            stats_range: stats::Range::Week,
            settings_open: false,
            stats: Stats::load(),
            awake: KeepAwake::new(),
            watch_at: Instant::now(),
            update_rx: None,
            download_rx: None,
            release: None,
            update_status: format!("Rustich {}", update::current()),
            config,
            channel_input,
            stage: Stage::Idle,
            player: None,
            proxy: None,
            playing: None,
            resolving: None,
            error: None,
            notice: None,
            fullscreen: false,
            pip: false,
            window_before_pip: None,
            dirty: false,
            last_save: Instant::now(),
            autoplay,
            debug: std::env::var_os("RUSTICH_DEBUG").is_some(),
            frames: 0,
            chat: None,
            chat_open: true,
            poll_at: Instant::now(),
            auto_at: Instant::now(),
            margin: -1.0,
            last_painted: 0,
        };

        if app.config.auto_update {
            app.check_updates();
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

    fn watch(&mut self, input: String) {
        let Some(channel) = normalize_channel(&input) else {
            self.error = Some("that does not look like a channel name".to_string());
            return;
        };
        if self.resolving.is_some() {
            return;
        }

        self.stop_playback();
        self.stage = Stage::Loading;
        self.error = None;
        self.notice = None;
        self.channel_input = channel.clone();

        let (sender, receiver) = mpsc::channel();
        self.resolving = Some(receiver);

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

    fn begin(&mut self, channel: String, variants: Vec<Variant>, index: Option<usize>) {
        // Whatever was watched on the previous channel is written now, so a
        // switch cannot lose it.
        self.stats.save();

        let Some(index) = index.or_else(|| self.config.quality.pick(&variants)) else {
            self.stage = Stage::Idle;
            self.error = Some("this channel has no playable stream".to_string());
            return;
        };
        let Some(variant) = variants.get(index).cloned() else {
            self.stage = Stage::Idle;
            return;
        };

        let headers = HEADERS
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();

        let proxy = match Proxy::start(variant.url.clone(), headers, self.config.block_ads) {
            Ok(proxy) => proxy,
            Err(err) => {
                self.stage = Stage::Idle;
                self.error = Some(err);
                return;
            }
        };

        if self.player.is_none() {
            match Player::new() {
                Ok(player) => self.player = Some(player),
                Err(err) => {
                    self.stage = Stage::Idle;
                    self.error = Some(err);
                    return;
                }
            }
        }

        let Some(player) = self.player.as_ref() else {
            return;
        };
        player.set_volume(self.config.volume as f64);
        player.set_mute(self.config.muted);

        let url = proxy.url();
        let callback = player.render_callback();

        self.proxy = Some(proxy);
        self.playing = Some(Playing {
            channel: channel.clone(),
            variants,
            index,
            callback,
            url,
            loaded: false,
            paused: false,
            buffering: true,
            position: None,
        });
        // Keep the chat when only the quality changed.
        if self
            .chat
            .as_ref()
            .map(|chat| chat.channel != channel)
            .unwrap_or(true)
        {
            self.chat = Some(Chat::new(
                &channel,
                self.config.animate_emotes,
                self.config.animate_messages,
            ));
        }

        self.stage = Stage::Playing;
        self.error = None;
        self.auto_at = Instant::now();
        self.watch_at = Instant::now();
        self.margin = -1.0;

        self.config.remember(&channel);
        self.config.channel = channel;
        self.config.save();
    }

    fn stop_playback(&mut self) {
        if let Some(player) = &self.player {
            player.stop();
        }
        self.proxy = None;
        self.playing = None;
        self.chat = None;
        self.awake.set(false);
        self.stats.save();
        self.stage = Stage::Idle;
    }

    fn stop(&mut self) {
        self.stop_playback();
        self.notice = None;
    }

    /// The next (or previous) channel in the recent list, for Tab.
    fn next_channel(&self, forward: bool) -> Option<String> {
        let list = &self.config.recents;
        if list.is_empty() {
            return None;
        }
        let current = self
            .playing
            .as_ref()
            .map(|playing| playing.channel.clone())
            .unwrap_or_else(|| self.config.channel.clone());

        match list.iter().position(|name| name == &current) {
            Some(index) if forward => list.get((index + 1) % list.len()).cloned(),
            Some(index) => list.get((index + list.len() - 1) % list.len()).cloned(),
            None if forward => list.first().cloned(),
            None => list.last().cloned(),
        }
    }

    /// Auto quality: follow what the stream is actually delivering. The proxy
    /// measures its own throughput, so a connection that cannot keep up steps
    /// the variant down, and one with room to spare steps it back up.
    fn adapt_quality(&mut self) {
        if self.config.quality != Quality::Auto || self.auto_at.elapsed() < Duration::from_secs(10)
        {
            return;
        }

        let (channel, variants, next) = {
            let (Some(playing), Some(proxy)) = (self.playing.as_ref(), self.proxy.as_ref()) else {
                return;
            };
            if !playing.loaded {
                return;
            }
            let bitrate = playing
                .variants
                .get(playing.index)
                .map(|variant| variant.bandwidth)
                .unwrap_or(0);
            let speed = proxy.speed_bps();
            if bitrate == 0 || speed <= 0.0 {
                return;
            }

            let current = playing.index;
            let next = if speed < bitrate as f64 * 1.3 {
                step_variant(&playing.variants, current, 1).filter(|index| {
                    playing.variants[*index]
                        .height
                        .unwrap_or(0)
                        .lt(&playing.variants[current].height.unwrap_or(0))
                })
            } else if speed > bitrate as f64 * 3.0 {
                step_variant(&playing.variants, current, -1)
            } else {
                None
            };

            (playing.channel.clone(), playing.variants.clone(), next)
        };

        self.auto_at = Instant::now();
        if let Some(index) = next {
            self.begin(channel, variants, Some(index));
        }
    }

    /// Loading, playback state mirroring and the occasional config write.
    fn tick(&mut self, ctx: &egui::Context) {
        if let Some(channel) = self.autoplay.take() {
            self.watch(channel);
        }

        if let Some(receiver) = self.resolving.take() {
            match receiver.try_recv() {
                Ok((channel, Ok(variants))) => self.begin(channel, variants, None),
                Ok((_, Err(err))) => {
                    self.stage = Stage::Idle;
                    self.error = Some(err);
                }
                Err(TryRecvError::Empty) => {
                    self.resolving = Some(receiver);
                    ctx.request_repaint_after(Duration::from_millis(80));
                }
                Err(TryRecvError::Disconnected) => {
                    self.stage = Stage::Idle;
                    self.error = Some("the stream lookup stopped unexpectedly".to_string());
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

        if self.dirty && self.last_save.elapsed() > Duration::from_millis(700) {
            self.config.save();
            self.dirty = false;
            self.last_save = Instant::now();
        }

        if self.stage != Stage::Playing {
            return;
        }

        // Ask for the next frame only when the last one was really painted.
        // eframe runs no pass for a hidden or minimised window, so requesting
        // a repaint unconditionally leaves the app spinning at 100% CPU while
        // it sits in the background.
        // A player that could not embed falls back to its own window and never
        // bumps the counter, so keep repainting the controls at full rate.
        let embedded = self
            .player
            .as_ref()
            .map(|player| player.render_error().is_none())
            .unwrap_or(false);
        let painted = self.player.as_ref().map(|p| p.rendered_frames()).unwrap_or(0);
        if painted != self.last_painted || !embedded {
            self.last_painted = painted;
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        let Some(player) = self.player.as_ref() else {
            return;
        };

        if let Some(playing) = self.playing.as_mut() {
            if !playing.loaded {
                if let Some(err) = player.render_error() {
                    // Could not embed the video: let mpv open its own window.
                    player.use_own_window();
                    let _ = player.load(&playing.url);
                    playing.loaded = true;
                    self.notice = Some(format!(
                        "the video is playing in mpv's own window ({err})"
                    ));
                } else if player.render_ready() {
                    if let Err(err) = player.load(&playing.url) {
                        self.error = Some(err);
                    }
                    playing.loaded = true;
                }
            }
        }

        if let Some(chat) = self.chat.as_mut() {
            chat.set_animation(self.config.animate_emotes, self.config.animate_messages);
            chat.poll(ctx);
        }

        // Four times a second is plenty for a status line, and it keeps mpv's
        // core lock out of the frame path.
        if self.poll_at.elapsed() >= Duration::from_millis(250) {
            self.poll_at = Instant::now();
            if let Some(playing) = self.playing.as_mut() {
                playing.paused = player.flag("pause").unwrap_or(playing.paused);
                playing.buffering = player.flag("paused-for-cache").unwrap_or(false)
                    || player.flag("core-idle").unwrap_or(false);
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
        let now = Instant::now();
        let wall = now.duration_since(self.watch_at).as_secs_f64();
        self.watch_at = now;

        let position = player.number("time-pos");
        if let Some(playing) = self.playing.as_mut() {
            if let (Some(position), Some(previous)) = (position, playing.position) {
                let advanced = (position - previous).clamp(0.0, wall.max(2.0));
                let millis = (advanced * 1000.0) as u64;
                if millis > 0 {
                    self.stats.add(&playing.channel, millis);
                }
            }
            playing.position = position;
        }
        self.awake.set(true);

        self.adapt_quality();

        if self.debug {
            self.frames += 1;
            if self.frames % 60 == 0 {
                if let (Some(player), Some(playing)) = (self.player.as_ref(), self.playing.as_ref())
                {
                    let watched: u64 = self
                        .stats
                        .rows(stats::Range::All)
                        .into_iter()
                        .find(|(channel, _)| channel == &playing.channel)
                        .map(|(_, millis)| millis)
                        .unwrap_or(0);
                    let window = ctx
                        .input(|i| i.viewport().inner_rect)
                        .map(|rect| (rect.width().round() as i32, rect.height().round() as i32));
                    eprintln!(
                        "[rustich] window={window:?} watch={}ms frames={} size={:?}x{:?} time={:?} idle={:?} buffering={:?} loaded={} variant={} margin={:?} render_error={:?}",
                        watched,
                        player.rendered_frames(),
                        player.number("width").map(|v| v as u32),
                        player.number("height").map(|v| v as u32),
                        player.number("time-pos"),
                        player.flag("core-idle"),
                        playing.buffering,
                        playing.loaded,
                        playing.variants.get(playing.index).map(|v| v.label.clone()).unwrap_or_default(),
                        player.number("video-margin-ratio-right"),
                        player.render_error(),
                    );
                }
            }
        }
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Watch(input) => self.watch(input),
            Action::Stop => self.stop(),
            Action::TogglePause => {
                if let (Some(player), Some(playing)) = (self.player.as_ref(), self.playing.as_mut()) {
                    let paused = !playing.paused;
                    player.set_paused(paused);
                    playing.paused = paused;
                }
            }
            Action::ToggleMute => {
                self.config.muted = !self.config.muted;
                if let Some(player) = &self.player {
                    player.set_mute(self.config.muted);
                }
                self.dirty = true;
            }
            Action::Fullscreen(on) => {
                self.fullscreen = on;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
            }
            Action::SwitchVariant(index) => {
                let next = self
                    .playing
                    .as_ref()
                    .map(|playing| (playing.channel.clone(), playing.variants.clone()));
                if let Some((channel, variants)) = next {
                    self.begin(channel, variants, Some(index));
                }
            }
            Action::Next(forward) => {
                if let Some(channel) = self.next_channel(forward) {
                    self.watch(channel);
                }
            }
            Action::TogglePip => {
                self.pip = !self.pip;
                if self.pip {
                    // Fullscreen and a small window do not mix.
                    if self.fullscreen {
                        self.fullscreen = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                    }

                    let info = ctx.input(|i| i.viewport().clone());
                    let size = info
                        .inner_rect
                        .map(|rect| rect.size())
                        .unwrap_or(egui::vec2(1040.0, 660.0));
                    self.window_before_pip = Some((size, info.outer_rect.map(|rect| rect.min)));

                    ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
                    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(PIP_MIN));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(PIP_SIZE));
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pip_corner(&info)));
                } else {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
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
            Action::ToggleChat => {
                self.chat_open = !self.chat_open;
                self.dirty = true;
            }
            Action::Volume(volume) => {
                self.config.volume = volume;
                if let Some(player) = &self.player {
                    player.set_volume(volume as f64);
                }
                self.dirty = true;
            }
            Action::CheckUpdates => self.check_updates(),
            Action::DownloadUpdate => self.download_update(),
            Action::OpenRelease => {
                if let Some(release) = &self.release {
                    update::open(&release.page);
                }
            }
            Action::ResetStats => self.stats.clear(),
            Action::ToggleStats => self.stats_open = !self.stats_open,
            Action::ToggleSettings => self.settings_open = !self.settings_open,
            Action::Quality(quality) => {
                self.config.quality = quality;
                self.dirty = true;
                // A different quality is a different playlist, so the stream is
                // brought back on the new variant rather than waiting.
                let restart = self
                    .playing
                    .as_ref()
                    .map(|playing| (playing.channel.clone(), playing.variants.clone()));
                if let Some((channel, variants)) = restart {
                    self.begin(channel, variants, None);
                }
            }
            Action::BlockAds(strip) => {
                self.config.block_ads = strip;
                self.dirty = true;
                if let Some(proxy) = &self.proxy {
                    proxy.set_strip_ads(strip);
                }
            }
            Action::ForgetEverything => {
                self.config.recents.clear();
                self.dirty = true;
            }
        }
    }

    /// Watch time: a range, a bar chart of it, and the channels in it. Shared by
    /// the Stats tab and the panel that opens over the stream.
    fn stats_panel(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        ui.horizontal(|ui| {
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

        ui.add_space(8.0);
        let buckets = self.stats.buckets(self.stats_range);
        stats_chart(ui, &buckets);

        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(format!(
                "{} watched — {}",
                stats::format_duration(self.stats.total(self.stats_range)),
                self.stats_range.hint()
            ))
            .color(theme::MUTED),
        );
        ui.add_space(8.0);

        let rows = self.stats.rows(self.stats_range);
        if rows.is_empty() {
            ui.label(egui::RichText::new("Nothing watched in this range.").color(theme::MUTED));
        } else {
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Grid::new("rustich-stats")
                        .num_columns(3)
                        .spacing([18.0, 6.0])
                        .striped(true)
                        .show(ui, |ui| {
                            for (channel, millis) in &rows {
                                ui.label(egui::RichText::new(channel).strong());
                                ui.label(stats::format_duration(*millis));
                                if ui.small_button("watch").clicked() {
                                    *action = Some(Action::Watch(channel.clone()));
                                }
                                ui.end_row();
                            }
                        });
                });
        }

        ui.add_space(8.0);
        if ui
            .small_button("reset all")
            .on_hover_text("clear every recorded hour and day")
            .clicked()
        {
            *action = Some(Action::ResetStats);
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

    /// Settings, shared by the home screen and the panel over a stream.
    fn settings_panel(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        theme::section(ui, "PLAYBACK");

        egui::Grid::new("rustich-settings-playback")
            .num_columns(2)
            .spacing([14.0, 9.0])
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Quality").color(theme::MUTED));
                let mut chosen = self.config.quality;
                egui::ComboBox::from_id_salt("settings-quality")
                    .selected_text(chosen.label())
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        for quality in Quality::ALL {
                            ui.selectable_value(&mut chosen, quality, quality.label());
                        }
                    });
                if chosen != self.config.quality {
                    *action = Some(Action::Quality(chosen));
                }
                ui.end_row();

                ui.label(egui::RichText::new("Ads").color(theme::MUTED));
                if ui
                    .checkbox(&mut self.config.block_ads, "Skip ad breaks")
                    .on_hover_text("applies on the next playlist reload")
                    .changed()
                {
                    *action = Some(Action::BlockAds(self.config.block_ads));
                }
                ui.end_row();
            });

        theme::section(ui, "CHAT");
        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut self.config.animate_emotes, "Animated emotes")
                .on_hover_text("7TV and BTTV emotes move instead of holding still")
                .changed()
            {
                self.dirty = true;
            }
            if ui
                .checkbox(&mut self.config.animate_messages, "Fade in new lines")
                .changed()
            {
                self.dirty = true;
            }
        });

        theme::section(ui, "SOUND");
        if ui
            .add(
                egui::Slider::new(&mut self.config.volume, 0.0..=100.0)
                    .suffix("%")
                    .show_value(true),
            )
            .changed()
        {
            self.dirty = true;
            if let Some(player) = &self.player {
                player.set_volume(self.config.volume as f64);
            }
        }

        theme::section(ui, "ACCOUNT");
        if ui
            .add(
                egui::TextEdit::singleline(&mut self.config.auth)
                    .password(true)
                    .hint_text("Twitch OAuth token (optional)")
                    .desired_width(f32::INFINITY),
            )
            .on_hover_text("Turbo and subscribers are served fewer ads by Twitch itself")
            .changed()
        {
            self.dirty = true;
        }

        theme::section(ui, "UPDATES");
        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut self.config.auto_update, "Check on launch")
                .changed()
            {
                self.dirty = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("check now").clicked() {
                    *action = Some(Action::CheckUpdates);
                }
            });
        });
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
            ui.horizontal(|ui| {
                if self
                    .release
                    .as_ref()
                    .map(|release| release.asset.is_some())
                    .unwrap_or(false)
                    && ui
                        .add(egui::Button::new("Download and install").fill(theme::ACCENT))
                        .clicked()
                {
                    *action = Some(Action::DownloadUpdate);
                }
                if ui.button("release page").clicked() {
                    *action = Some(Action::OpenRelease);
                }
            });
        }

        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!("Kept in {}", config_hint()))
                .small()
                .color(theme::FAINT),
        );
    }

    fn ui_home(&mut self, root: &mut egui::Ui, action: &mut Option<Action>) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::BACKGROUND))
            .show(root, |ui| {
                let width = 560.0_f32.min(ui.available_width() - 32.0).max(300.0);
                let margin = ((ui.available_width() - width) / 2.0).max(16.0);

                ui.add_space(34.0);
                ui.horizontal(|ui| {
                    ui.add_space(margin);
                    ui.vertical(|ui| {
                        ui.set_width(width);

                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("rustich").size(30.0).strong());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .selectable_label(self.view == View::Stats, "Stats")
                                        .clicked()
                                    {
                                        self.view = View::Stats;
                                    }
                                    if ui
                                        .selectable_label(self.view == View::Watch, "Watch")
                                        .clicked()
                                    {
                                        self.view = View::Watch;
                                    }
                                },
                            );
                        });
                        ui.label(
                            egui::RichText::new("Twitch in a native window — no browser, no ads.")
                                .color(theme::MUTED),
                        );
                        ui.add_space(22.0);

                        if self.view == View::Stats {
                            self.stats_panel(ui, action);
                            return;
                        }

                        let mut submit = false;
                        theme::card().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let edit = ui.add(
                                    egui::TextEdit::singleline(&mut self.channel_input)
                                        .hint_text("channel or twitch.tv/channel")
                                        .desired_width((ui.available_width() - 96.0).max(120.0)),
                                );
                                if edit.changed() {
                                    self.dirty = true;
                                }

                                let ready = self.stage != Stage::Loading
                                    && !self.channel_input.trim().is_empty();
                                if ui
                                    .add_enabled(
                                        ready,
                                        egui::Button::new(egui::RichText::new("Watch").strong())
                                            .fill(theme::ACCENT),
                                    )
                                    .clicked()
                                {
                                    submit = true;
                                }
                                if edit.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    submit = true;
                                }
                                if self.stage == Stage::Loading {
                                    ui.spinner();
                                }
                            });
                        });
                        if submit {
                            *action = Some(Action::Watch(self.channel_input.clone()));
                        }

                        if !self.config.recents.is_empty() {
                            ui.add_space(18.0);
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("Recent").small().color(theme::FAINT));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("clear")
                                            .on_hover_text("forget the recent channels")
                                            .clicked()
                                        {
                                            *action = Some(Action::ForgetEverything);
                                        }
                                    },
                                );
                            });

                            let recents = self.config.recents.clone();
                            ui.horizontal_wrapped(|ui| {
                                for name in recents {
                                    if ui
                                        .add(egui::Button::new(name.clone()).fill(theme::CARD))
                                        .clicked()
                                    {
                                        *action = Some(Action::Watch(name));
                                    }
                                }
                            });
                        }

                        ui.add_space(16.0);
                        theme::card().show(ui, |ui| {
                            egui::CollapsingHeader::new(egui::RichText::new("Settings").strong())
                                .default_open(false)
                                .show(ui, |ui| {
                                    self.settings_panel(ui, action);
                                });
                        });

                        ui.add_space(14.0);

                        if let Some(error) = &self.error {
                            ui.colored_label(theme::DANGER, error);
                        } else if let Some(notice) = &self.notice {
                            ui.label(egui::RichText::new(notice).color(theme::MUTED));
                        }

                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(
                                "mpv does the decoding, so this sits near 200 MB instead of a browser tab's gigabyte.",
                            )
                            .small()
                            .color(theme::FAINT),
                        );
                    });
                });
            });
    }

    fn ui_player(&mut self, root: &mut egui::Ui, action: &mut Option<Action>) {
        let Some(mut playing) = self.playing.take() else {
            self.stage = Stage::Idle;
            return;
        };

        let ctx = root.ctx().clone();
        let snapshot = self.proxy.as_ref().map(Proxy::snapshot).unwrap_or_default();
        let fullscreen = ctx
            .input(|i| i.viewport().fullscreen)
            .unwrap_or(self.fullscreen);
        self.fullscreen = fullscreen;

        root.painter().add(egui::PaintCallback {
            rect: ctx.content_rect(),
            callback: playing.callback.clone(),
        });

        if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
            *action = Some(Action::TogglePause);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::M)) {
            *action = Some(Action::ToggleMute);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F)) {
            *action = Some(Action::Fullscreen(!fullscreen));
        }
        if ctx.input(|i| i.key_pressed(egui::Key::C)) {
            *action = Some(Action::ToggleChat);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::S)) {
            *action = Some(Action::ToggleStats);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::P)) {
            *action = Some(Action::TogglePip);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Comma)) {
            *action = Some(Action::ToggleSettings);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Tab)) {
            let back = ctx.input(|i| i.modifiers.shift);
            *action = Some(Action::Next(!back));
        }

        // A picture-in-picture window is just the video: the overlays come
        // back when the pointer is over it.
        let pointer_inside = ctx.input(|i| i.pointer.hover_pos()).is_some();
        let overlay = !self.pip || pointer_inside;

        if overlay {
            ui_badge(&ctx, &playing, &snapshot);
        }

        if self.stats_open {
            let mut open = true;
            egui::Window::new("Watch time")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(340.0)
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-16.0, 16.0))
                .show(&ctx, |ui| {
                    ui.set_max_width(380.0);
                    self.stats_panel(ui, action);
                });
            if !open {
                self.stats_open = false;
            }
        }

        // The same settings as the home screen, over the stream.
        if self.settings_open {
            let mut open = true;
            egui::Window::new("Settings")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(390.0)
                .anchor(egui::Align2::LEFT_TOP, egui::vec2(16.0, 64.0))
                .show(&ctx, |ui| {
                    ui.set_max_width(420.0);
                    self.settings_panel(ui, action);
                });
            if !open {
                self.settings_open = false;
            }
        }

        if self.chat_open && !self.pip {
            if let Some(chat) = self.chat.as_mut() {
                let width = 320.0;
                let height = (ctx.content_rect().height() - 150.0).max(120.0);
                egui::Area::new(egui::Id::unique("rustich-chat"))
                    .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-12.0, 12.0))
                    .show(&ctx, |ui| {
                        theme::overlay().show(ui, |ui| {
                            ui.set_width(width);
                            ui.set_max_height(height);
                            chat.ui(ui);
                        });
                    });
            }
        }

        // Ask mpv to letterbox the video beside the chat rather than under it.
        let ratio = if self.chat_open && !self.pip {
            (350.0 / ctx.content_rect().width().max(1.0)).min(0.5)
        } else {
            0.0
        };
        if (ratio - self.margin).abs() > 0.005 {
            if let Some(player) = &self.player {
                player.set_property("video-margin-ratio-right", &format!("{ratio:.3}"));
            }
            self.margin = ratio;
        }

        let pointer_at_bottom = ctx
            .input(|i| i.pointer.hover_pos())
            .map(|pos| pos.y > ctx.content_rect().bottom() - 150.0)
            .unwrap_or(false);

        let show_bar = if self.pip {
            pointer_inside
        } else {
            !fullscreen || pointer_at_bottom
        };
        if show_bar {
            let panels = Panels {
                chat: self.chat_open,
                stats: self.stats_open,
                settings: self.settings_open,
                pip: self.pip,
            };
            ui_bar(
                &ctx,
                &mut playing,
                &snapshot,
                &mut self.config.volume,
                panels,
                action,
            );
        }

        self.playing = Some(playing);
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&glow::Context>) {
        self.stats.save();
        self.config.save();
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut action: Option<Action> = None;
        match self.stage {
            Stage::Playing => self.ui_player(ui, &mut action),
            _ => self.ui_home(ui, &mut action),
        }

        if let Some(action) = action {
            self.apply(ui.ctx(), action);
        }
    }
}

fn ui_badge(ctx: &egui::Context, playing: &Playing, snapshot: &Snapshot) {
    egui::Area::new(egui::Id::unique("rustich-badge"))
        .anchor(egui::Align2::LEFT_TOP, egui::vec2(16.0, 14.0))
        .interactable(false)
        .show(ctx, |ui| {
            theme::overlay().show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (text, color) = status_text(playing, snapshot);

                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 4.5, color);

                    ui.label(egui::RichText::new(&playing.channel).strong());
                    if let Some(variant) = playing.variants.get(playing.index) {
                        ui.label(
                            egui::RichText::new(variant.label.clone())
                                .small()
                                .color(theme::FAINT),
                        );
                    }
                    if !text.is_empty() {
                        ui.label(egui::RichText::new(text).small().color(color));
                    }
                });
            });
        });
}

fn status_text(playing: &Playing, snapshot: &Snapshot) -> (String, egui::Color32) {
    if let Some(error) = &snapshot.error {
        return (error.clone(), theme::DANGER);
    }
    if snapshot.ad_break {
        return ("skipping ads".to_string(), theme::WARN);
    }
    if playing.buffering {
        return ("buffering…".to_string(), theme::MUTED);
    }
    ("live".to_string(), theme::LIVE)
}

fn ui_bar(
    ctx: &egui::Context,
    playing: &mut Playing,
    snapshot: &Snapshot,
    volume: &mut f32,
    panels: Panels,
    action: &mut Option<Action>,
) {
    let Panels {
        chat,
        stats,
        settings,
        pip,
    } = panels;

    egui::Area::new(egui::Id::unique("rustich-bar"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -14.0))
        .show(ctx, |ui| {
            theme::overlay().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    if ui
                        .button(if playing.paused { "Play" } else { "Pause" })
                        .on_hover_text("Space")
                        .clicked()
                    {
                        *action = Some(Action::TogglePause);
                    }

                    if ui.button("Mute").on_hover_text("M").clicked() {
                        *action = Some(Action::ToggleMute);
                    }

                    ui.spacing_mut().slider_width = 84.0;
                    if ui
                        .add(egui::Slider::new(volume, 0.0..=100.0).show_value(false))
                        .changed()
                    {
                        *action = Some(Action::Volume(*volume));
                    }
                    ui.label(
                        egui::RichText::new(format!("{volume:.0}"))
                            .small()
                            .color(theme::FAINT),
                    );

                    ui.separator();

                    let current = playing
                        .variants
                        .get(playing.index)
                        .map(|variant| variant.label.clone())
                        .unwrap_or_else(|| "?".to_string());
                    egui::ComboBox::from_id_salt("rustich-variant")
                        .selected_text(current)
                        .width(118.0)
                        .show_ui(ui, |ui| {
                            for (index, variant) in playing.variants.iter().enumerate() {
                                if ui
                                    .selectable_label(index == playing.index, &variant.label)
                                    .clicked()
                                    && index != playing.index
                                {
                                    *action = Some(Action::SwitchVariant(index));
                                }
                            }
                        });

                    ui.separator();

                    if pip {
                        // Without a title bar there is nothing to grab, so the
                        // bar carries a grip that moves the window.
                        let grip = ui
                            .add_sized(
                                egui::vec2(18.0, 18.0),
                                egui::Label::new(
                                    egui::RichText::new(":::")
                                        .small()
                                        .color(theme::FAINT),
                                )
                                .sense(egui::Sense::drag()),
                            )
                            .on_hover_text("drag to move");
                        if grip.drag_started() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }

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
                        if snapshot.ad_break {
                            ui.label(
                                egui::RichText::new("ads skipped")
                                    .small()
                                    .color(theme::WARN),
                            );
                        }
                        return;
                    }

                    if ui
                        .selectable_label(chat, "Chat")
                        .on_hover_text("C")
                        .clicked()
                    {
                        *action = Some(Action::ToggleChat);
                    }
                    if ui
                        .selectable_label(stats, "Stats")
                        .on_hover_text("S")
                        .clicked()
                    {
                        *action = Some(Action::ToggleStats);
                    }
                    if ui
                        .selectable_label(settings, "Settings")
                        .on_hover_text(",")
                        .clicked()
                    {
                        *action = Some(Action::ToggleSettings);
                    }

                    ui.separator();

                    if ui
                        .button("PiP")
                        .on_hover_text("P puts the video in a small window on top")
                        .clicked()
                    {
                        *action = Some(Action::TogglePip);
                    }

                    let windowed = !ctx.input(|i| i.viewport().fullscreen).unwrap_or(false);
                    if ui
                        .button(if windowed { "Fullscreen" } else { "Window" })
                        .on_hover_text("F")
                        .clicked()
                    {
                        *action = Some(Action::Fullscreen(windowed));
                    }
                    if ui.button("Stop").clicked() {
                        *action = Some(Action::Stop);
                    }

                    if snapshot.ad_break {
                        ui.label(
                            egui::RichText::new("ad break skipped")
                                .small()
                                .color(theme::WARN),
                        );
                    }
                });
            });
        });
}

/// The next variant in one direction, skipping audio-only entries.
fn step_variant(variants: &[Variant], from: usize, direction: isize) -> Option<usize> {
    let mut index = from as isize + direction;

    while index >= 0 && (index as usize) < variants.len() {
        let candidate = index as usize;
        if !variants[candidate].audio_only {
            return Some(candidate);
        }
        index += direction;
    }

    None
}

/// A bar for each bucket: hours of today, days of a week or a month, months of
/// a year or of everything.
fn stats_chart(ui: &mut egui::Ui, buckets: &[(String, u64)]) {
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
            egui::FontId::proportional(12.0),
            theme::FAINT,
        );
        return;
    }

    let count = buckets.len().max(1);
    let slot = rect.width() / count as f32;
    let width = (slot * 0.55).clamp(2.0, 26.0);
    let floor = rect.bottom() - 22.0;
    let span = (floor - (rect.top() + 12.0)).max(1.0);

    for (index, (label, millis)) in buckets.iter().enumerate() {
        let fraction = *millis as f32 / max as f32;
        let bar_height = (span * fraction).max(if *millis > 0 { 2.0 } else { 0.0 });
        let center = rect.left() + slot * (index as f32 + 0.5);

        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(center - width * 0.5, floor - bar_height),
                egui::pos2(center + width * 0.5, floor),
            ),
            egui::CornerRadius::same(3),
            theme::ACCENT,
        );

        // Only every few labels, or 30 bars become unreadable.
        let step = (count / 6).max(1);
        if index % step == 0 || index + 1 == count {
            painter.text(
                egui::pos2(center, rect.bottom() - 9.0),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(9.5),
                theme::FAINT,
            );
        }
    }

    if let Some(pos) = response.hover_pos() {
        let index = (((pos.x - rect.left()) / slot) as usize).min(count - 1);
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

/// Bottom right of the screen, with a margin, in screen coordinates.
fn pip_corner(info: &egui::ViewportInfo) -> egui::Pos2 {
    let monitor = info.monitor_size.unwrap_or(egui::vec2(1512.0, 982.0));
    egui::pos2(
        (monitor.x - PIP_SIZE.x - PIP_MARGIN).max(0.0),
        (monitor.y - PIP_SIZE.y - PIP_BOTTOM).max(0.0),
    )
}
