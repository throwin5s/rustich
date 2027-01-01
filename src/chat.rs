//! Twitch chat, with the third-party emotes people expect from Chatterino.
//!
//! Chat comes from Twitch's IRC endpoint on port 6667, anonymously and
//! read-only: no token, no WebSocket, no OAuth — just a socket and a parser.
//! Emote sets are 7TV, BetterTTV and FrankerFaceZ (the channel's and the global
//! ones), plus Twitch's own emotes taken from each message's `emotes` tag.
//! Pictures are fetched lazily when an emote first shows up and cached as
//! textures; until one arrives its word is shown instead.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::clock;
use crate::theme;

/// Messages kept in memory (the window shows the last `VISIBLE_MESSAGES`).
const MAX_MESSAGES: usize = 200;
const VISIBLE_MESSAGES: usize = 80;
const MAX_TEXTURES: usize = 400;
const EMOTE_HEIGHT: f32 = 28.0;
/// The width of the time-of-day column, so every name down the panel starts at
/// the same place instead of stepping in and out with the length of the clock.
const TIME_WIDTH: f32 = 36.0;
/// How far apart the parts of one message sit: a badge from the name, the name
/// from the text, and one wrapped line from the next.
const LINE_GAP: f32 = 4.0;
/// How far a message sits below the last line of the one before it: more than
/// `LINE_GAP` between its own lines, and more than the break after its first
/// line, which is a whole row tall.
const MESSAGE_GAP: f32 = 10.0;
const MAX_LOADS_IN_FLIGHT: usize = 6;
const IMAGE_WORKERS: usize = 3;
/// Keep decoded sprite strips within common OpenGL texture limits (notably integrated GPUs).
const MAX_STRIP_WIDTH: usize = 8192;
const MAX_FAILED: usize = 256;
/// How long a new line takes to fade in, in seconds.
const ENTRANCE: f32 = 0.18;
/// How many of the newest lines fade at all. In a chat that runs at twenty
/// lines a second, animating everything that arrived in the last fifth of a
/// second is a screenful of moving text; only the bottom of it moves.
const ENTRANCE_LINES: usize = 8;
/// Messages that arrive together (joining chat, switching channel) start a
/// little apart instead of all at once — but never a fifth of a second apart,
/// or a burst would still be arriving when the next one lands.
const ENTRANCE_STAGGER_MS: u64 = 18;
const ENTRANCE_STAGGER_MAX: u32 = 12;
const ENTRANCE_STAGGER_CAP: u64 = 120;
/// Emotes that keep their frames; the rest fall back to the first one.
const MAX_ANIMATED: usize = 60;
/// Frames kept per emote, which bounds both memory and decode time.
const MAX_FRAMES: usize = 48;
/// How many chatters' 7TV badges are remembered before the cache is started
/// again. A busy channel is a few thousand names an evening.
const SEVEN_TV_CACHE: usize = 4000;
/// The 7TV badge beside a name is drawn this tall, matching the role pills.
const BADGE_HEIGHT: f32 = 16.0;
/// Where a 7TV badge's picture lives, which is also how one is told from an
/// emote once both are textures in the same cache.
const BADGE_CDN: &str = "https://cdn.7tv.app/badge/";
/// Badge pictures have a budget of their own, so a channel with more emotes than
/// the cache holds does not leave every name bare.
const MAX_BADGES: usize = 200;
/// The faint band behind the line the pointer is over.
const ROW_HOVER: egui::Color32 = egui::Color32::from_rgba_premultiplied(26, 24, 34, 32);

pub struct Part {
    text: String,
    emote: Option<String>,
}

/// A role Twitch announced with the line, as the small filled pill a chat client
/// puts beside a name instead of a word the size of the message.
pub struct Badge {
    label: String,
    color: egui::Color32,
    hint: String,
}

pub struct Message {
    pub author: String,
    pub color: egui::Color32,
    /// `MOD`, `VIP`, `SUB`, `HOST` — the roles Twitch announced with the line.
    pub badges: Vec<Badge>,
    /// The user's 7TV badge, once the lookup for it has come back.
    seven_tv: Option<String>,
    /// Twitch's own id for the speaker, which the 7TV badge is looked up by.
    user_id: Option<String>,
    /// The row's own id, so the line under the pointer can be found again on
    /// the next frame, when its rect is known.
    id: u64,
    /// The time of day it arrived, `14:05`.
    pub at: String,
    /// A `/me` line, which a chat client shows in the speaker's colour rather
    /// than as a sentence like any other.
    action: bool,
    text: String,
    native: Vec<(String, String)>,
    parts: Vec<Part>,
    arrived: Instant,
}

impl Message {
    /// 0 while the line is arriving, 1 once it has settled.
    fn entrance(&self) -> f32 {
        (self.arrived.elapsed().as_secs_f32() / ENTRANCE).clamp(0.0, 1.0)
    }
}

/// One emote picture. Animated ones keep every frame side by side in a single
/// texture and are shown through a UV window that moves with the clock.
struct Emote {
    texture: egui::TextureHandle,
    frames: usize,
    delays: Vec<f32>,
    total: f32,
    started: Instant,
}

impl Emote {
    fn uv(&self) -> egui::Rect {
        if self.frames <= 1 || self.total <= 0.0 {
            return egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        }

        let elapsed = self.started.elapsed().as_secs_f32() % self.total;
        let mut index = 0;
        let mut boundary = 0.0;
        for (frame, delay) in self.delays.iter().enumerate() {
            boundary += *delay;
            index = frame;
            if elapsed < boundary {
                break;
            }
        }

        let step = 1.0 / self.frames as f32;
        let start = index as f32 * step;
        egui::Rect::from_min_max(egui::pos2(start, 0.0), egui::pos2(start + step, 1.0))
    }
}

pub struct Chat {
    pub channel: String,
    pub status: String,
    pub room_id: Option<u64>,
    messages: VecDeque<Message>,
    tx: Sender<Update>,
    rx: Receiver<Update>,
    images_rx: Receiver<Loaded>,
    /// Names waiting to be looked up on 7TV, one at a time.
    badges_tx: Sender<String>,
    emote_urls: HashMap<String, String>,
    emotes: HashMap<String, Emote>,
    emote_count: usize,
    badge_count: usize,
    animated_count: usize,
    /// Twitch id of a chatter to their 7TV badge, `None` once 7TV says they
    /// have none (most people are not on 7TV at all).
    seven_tv: HashMap<String, Option<String>>,
    /// The lookups already asked for, so a chatty channel asks once per person.
    seven_tv_asked: HashSet<String>,
    /// The row the pointer was over last frame, and where each row sat, so the
    /// highlight can be painted under a line rather than over its words.
    hover: Option<u64>,
    rows: HashMap<u64, egui::Rect>,
    rows_next: HashMap<u64, egui::Rect>,
    needed: Vec<String>,
    next_id: u64,
    animate: bool,
    animate_messages: bool,
    requested: HashSet<String>,
    failed: HashSet<String>,
    image_req_tx: Sender<(String, bool)>,
    emotes_dirty: bool,
    emote_thread: bool,
    /// Whether the log follows new lines. Reading back through it turns this
    /// off, so the next message does not pull the panel out from under you.
    pinned: bool,
    /// Lines that arrived while the log was not following them, counted for
    /// the button that goes back to the bottom.
    unread: usize,
    /// A click on that button, taken on the next frame when the log is laid
    /// out again.
    jump: bool,
}

enum Update {
    Message {
        author: String,
        color: Option<[u8; 3]>,
        user_id: Option<String>,
        badges: Vec<Badge>,
        text: String,
        action: bool,
        emotes: Vec<(String, String)>,
    },
    Room(u64),
    Emotes(HashMap<String, String>),
    /// A chatter's 7TV badge, or `None` for someone who is not on 7TV.
    SevenTv {
        user_id: String,
        badge: Option<String>,
    },
    Status(String),
}

struct Loaded {
    url: String,
    data: Option<(egui::ColorImage, usize, Vec<f32>)>,
}

fn image_worker(
    jobs: Arc<Mutex<Receiver<(String, bool)>>>,
    tx: Sender<Loaded>,
    agent: ureq::Agent,
) {
    loop {
        let Ok(job) = jobs.lock().map(|rx| rx.recv()) else {
            break;
        };
        let Ok((url, animate)) = job else {
            break;
        };
        let data = (|| {
            let response = agent.get(&url).call().ok()?;
            let mut bytes = Vec::new();
            response
                .into_reader()
                .take(2 * 1024 * 1024)
                .read_to_end(&mut bytes)
                .ok()?;
            decode(&bytes, animate)
        })();
        if tx.send(Loaded { url, data }).is_err() {
            break;
        }
    }
}

impl Chat {
    pub fn new(channel: &str, animate: bool, animate_messages: bool) -> Chat {
        let (tx, rx) = mpsc::channel();
        let (images_tx, images_rx) = mpsc::channel();
        let (image_req_tx, image_req_rx) = mpsc::channel();
        let (badges_tx, badges_rx) = mpsc::channel();

        let thread_tx = tx.clone();
        let thread_channel = channel.to_string();
        std::thread::spawn(move || irc_thread(thread_channel, thread_tx));

        // One thread asks 7TV who has a badge, in the order the names turned
        // up, so a channel full of new chatters is a queue rather than a
        // thread each.
        let badge_tx = tx.clone();
        std::thread::spawn(move || badge_thread(badges_rx, badge_tx));

        // Share one pooled agent across a small worker pool instead of
        // spawning a thread and rebuilding TLS state per emote.
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .user_agent(crate::twitch::UA)
            .build();
        let shared_jobs = Arc::new(Mutex::new(image_req_rx));
        for _ in 0..IMAGE_WORKERS {
            let jobs = Arc::clone(&shared_jobs);
            let tx = images_tx.clone();
            let agent = agent.clone();
            std::thread::spawn(move || image_worker(jobs, tx, agent));
        }

        Chat {
            channel: channel.to_string(),
            status: "Connecting…".to_string(),
            room_id: None,
            messages: VecDeque::new(),
            tx,
            rx,
            images_rx,
            badges_tx,
            emote_urls: HashMap::new(),
            emotes: HashMap::new(),
            emote_count: 0,
            badge_count: 0,
            animated_count: 0,
            seven_tv: HashMap::new(),
            seven_tv_asked: HashSet::new(),
            hover: None,
            rows: HashMap::new(),
            rows_next: HashMap::new(),
            needed: Vec::new(),
            next_id: 0,
            animate,
            animate_messages,
            requested: HashSet::new(),
            failed: HashSet::new(),
            image_req_tx,
            emotes_dirty: false,
            emote_thread: false,
            pinned: true,
            unread: 0,
            jump: false,
        }
    }

    /// The two chat switches: emotes that move, and new lines that fade in.
    /// Turning emote animation off drops what is cached, so the visible emotes
    /// are fetched again and drawn as stills.
    pub fn set_animation(&mut self, emotes: bool, messages: bool) {
        self.animate_messages = messages;

        if self.animate != emotes {
            self.animate = emotes;
            self.emotes.clear();
            self.emote_count = 0;
            self.badge_count = 0;
            self.animated_count = 0;
            self.requested.clear();
            self.failed.clear();
        }
    }

    /// Drains what the network threads produced and turns finished downloads
    /// into textures. Cheap to call every frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut added = 0;
        let mut queued = 0u32;

        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Message {
                    author,
                    color,
                    user_id,
                    badges,
                    text,
                    action,
                    emotes,
                } => {
                    let color = readable(
                        color
                            .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b))
                            // Twitch leaves the tag empty for anyone who never
                            // picked a colour and hands out one of its own from
                            // a fixed palette; picking from the same palette
                            // keeps such a name the colour Twitch gives it.
                            .unwrap_or_else(|| {
                                default_color(user_id.as_deref().unwrap_or(&author))
                            }),
                    );
                    let parts = build_parts(&text, &self.emote_urls, &emotes);
                    // A burst of messages (joining chat, changing channel)
                    // cascades in rather than starting together.
                    let stagger = (ENTRANCE_STAGGER_MS * queued.min(ENTRANCE_STAGGER_MAX) as u64)
                        .min(ENTRANCE_STAGGER_CAP);
                    queued += 1;
                    let arrived = Instant::now() + Duration::from_millis(stagger);

                    // The 7TV badge, if one has been looked up already; if not,
                    // the name is queued for a lookup and the line is drawn
                    // without it until the answer comes back.
                    let seven_tv = user_id
                        .as_deref()
                        .and_then(|id| self.seven_tv.get(id).cloned().flatten());
                    if let Some(id) = user_id.as_deref() {
                        if !self.seven_tv.contains_key(id)
                            && self.seven_tv_asked.insert(id.to_string())
                        {
                            let _ = self.badges_tx.send(id.to_string());
                        }
                    }

                    let id = self.next_id;
                    self.next_id = self.next_id.wrapping_add(1);

                    self.messages.push_back(Message {
                        author,
                        color,
                        badges,
                        seven_tv,
                        user_id,
                        id,
                        at: clock::hhmm(),
                        action,
                        text,
                        native: emotes,
                        parts,
                        arrived,
                    });
                    if !self.pinned {
                        self.unread += 1;
                    }
                    added += 1;
                }
                Update::Room(room) => {
                    self.room_id = Some(room);
                    if !self.emote_thread {
                        self.emote_thread = true;
                        let tx = self.tx.clone();
                        std::thread::spawn(move || emote_thread(room, tx));
                    }
                }
                Update::Emotes(urls) => {
                    self.emote_urls = urls;
                    self.emotes_dirty = true;
                }
                Update::SevenTv { user_id, badge } => {
                    for message in &mut self.messages {
                        if message.user_id.as_deref() == Some(user_id.as_str()) {
                            message.seven_tv = badge.clone();
                        }
                    }
                    if self.seven_tv.len() >= SEVEN_TV_CACHE {
                        self.seven_tv.clear();
                        self.seven_tv_asked.clear();
                    }
                    self.seven_tv.insert(user_id, badge);
                }
                Update::Status(status) => self.status = status,
            }
        }

        while self.messages.len() > MAX_MESSAGES {
            self.messages.pop_front();
        }

        if self.emotes_dirty {
            self.emotes_dirty = false;
            for message in &mut self.messages {
                message.parts = build_parts(&message.text, &self.emote_urls, &message.native);
            }
        }

        while let Ok(loaded) = self.images_rx.try_recv() {
            self.requested.remove(&loaded.url);
            let Some((mut image, mut frames, mut delays)) = loaded.data else {
                if self.failed.len() >= MAX_FAILED {
                    self.failed.clear();
                }
                self.failed.insert(loaded.url);
                continue;
            };
            let is_badge = loaded.url.starts_with(BADGE_CDN);
            let full = if is_badge {
                self.badge_count >= MAX_BADGES
            } else {
                self.emote_count >= MAX_TEXTURES
            };
            if full || self.emotes.contains_key(&loaded.url) {
                continue;
            }

            // Keep the animated set within its own budget by showing the first
            // frame of anything extra.
            if frames > 1 && self.animated_count >= MAX_ANIMATED {
                image = first_frame(&image, frames);
                frames = 1;
                delays = vec![0.0];
            }

            let texture = ctx.load_texture(loaded.url.clone(), image, egui::TextureOptions::LINEAR);
            if is_badge {
                self.badge_count += 1;
            } else {
                self.emote_count += 1;
            }
            if frames > 1 {
                self.animated_count += 1;
            }
            self.emotes.insert(
                loaded.url,
                Emote {
                    texture,
                    frames,
                    total: delays.iter().sum(),
                    delays,
                    started: Instant::now(),
                },
            );
        }

        if added > 0 && self.status == "Connecting…" {
            self.status = String::new();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, close: &mut bool) {
        self.heading(ui, close);

        let mut needed = std::mem::take(&mut self.needed);
        needed.clear();
        let animate = self.animate_messages;
        let log_rect = ui.available_rect_before_wrap();
        let jump = self.jump;
        self.jump = false;
        let mut hover = self.hover;
        let rows = &self.rows;
        let mut laid_out = std::mem::take(&mut self.rows_next);
        laid_out.clear();
        let mut over: Option<u64> = None;

        {
            let emotes = &self.emotes;

            // One scroll area per channel, so coming back to a chat finds the
            // place you left it rather than the other channel's.
            let area = egui::ScrollArea::vertical()
                .id_salt(("rustich-chat-log", self.channel.as_str()))
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let start = self.messages.len().saturating_sub(VISIBLE_MESSAGES);
                    // Only the newest few fade. A busy chat is twenty lines a
                    // second, and a screenful of lines each sliding up into
                    // place is what made it feel like it was stuttering.
                    let fading = self.messages.len().saturating_sub(ENTRANCE_LINES);
                    ui.spacing_mut().item_spacing.y = MESSAGE_GAP;

                    for (offset, message) in self.messages.iter().skip(start).enumerate() {
                        let progress = if animate && start + offset >= fading {
                            message.entrance()
                        } else {
                            1.0
                        };

                        // The line's rect is only known once it is laid out, so
                        // the band under the one the pointer is over comes from
                        // where that line sat on the frame before. Nothing moves
                        // while the pointer rests on it, so it stays put.
                        if hover == Some(message.id) {
                            if let Some(rect) = rows.get(&message.id) {
                                ui.painter().rect_filled(
                                    rect.expand2(egui::vec2(6.0, 1.0)),
                                    egui::CornerRadius::same(4),
                                    ROW_HOVER,
                                );
                            }
                        }

                        // A fade in place: the line takes its room straight
                        // away and only its opacity moves, so nothing above it
                        // shifts and nothing has to be laid out twice.
                        let fade = progress < 1.0;
                        if fade {
                            ui.ctx().request_repaint();
                        }

                        let before = ui.opacity();
                        if fade {
                            ui.set_opacity(before * ease_out(progress));
                        }
                        let rect = row(ui, emotes, &mut needed, message);
                        if fade {
                            ui.set_opacity(before);
                        }

                        if ui
                            .interact(
                                rect,
                                egui::Id::unique(("rustich-chat-line", message.id)),
                                egui::Sense::hover(),
                            )
                            .hovered()
                        {
                            over = Some(message.id);
                        }
                        laid_out.insert(message.id, rect);
                    }

                    // Room under the last line, so the newest one is never
                    // pressed against the bottom edge.
                    ui.add_space(4.0);
                    if jump {
                        ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                    }
                });

            // Scrolling away from the bottom stops the log following new lines,
            // so a line cannot pull the panel out from under what you are
            // reading; scrolling back down to the end starts that again. A
            // jump is on its way there, so this frame counts as the bottom.
            let bottom = area.content_size.y - area.inner_rect.height();
            self.pinned = jump || area.state.unclamped_offset().y >= bottom - 8.0;
        }

        // A band that appears one frame after the pointer is one frame nobody
        // sees, but only if that frame is drawn.
        if over != hover {
            hover = over;
            ui.ctx().request_repaint();
        }
        self.hover = hover;
        self.rows_next = std::mem::replace(&mut self.rows, laid_out);

        if self.pinned {
            self.unread = 0;
        } else {
            // Floating over the bottom of the log rather than in a row above
            // it, so it neither shifts the lines when it shows nor takes a
            // line's place while it is there.
            let label = match self.unread {
                0 => "Jump to latest".to_string(),
                1 => "1 new message · Jump to latest".to_string(),
                count if count > 999 => "999+ new messages · Jump to latest".to_string(),
                count => format!("{count} new messages · Jump to latest"),
            };
            let galley = ui.painter().layout_no_wrap(
                label.clone(),
                egui::FontId::proportional(13.0),
                theme::ON_ACCENT,
            );
            let size = egui::vec2(galley.size().x + 28.0, 30.0);
            let rect = egui::Rect::from_min_size(
                egui::pos2(
                    log_rect.center().x - size.x * 0.5,
                    log_rect.bottom() - size.y - 10.0,
                ),
                size,
            );
            if ui
                .put(rect, theme::primary(label.as_str()))
                .on_hover_text("Follow the newest lines again")
                .clicked()
            {
                self.pinned = true;
                self.unread = 0;
                self.jump = true;
                ui.ctx().request_repaint();
            }
        }

        for url in &needed {
            self.request(url);
        }
        self.needed = needed;
    }

    fn heading(&self, ui: &mut egui::Ui, close: &mut bool) {
        let (status, color) = if self.status.is_empty() {
            ("Connected", theme::LIVE)
        } else {
            (self.status.as_str(), theme::MUTED)
        };
        egui::Sides::new().show(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (dot, _) =
                        ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.5, color);
                    ui.label(egui::RichText::new(format!("#{}", self.channel)).strong())
                        .on_hover_text(status);
                });
            },
            |ui| {
                if ui
                    .add(egui::Button::new("×").frame(false))
                    .on_hover_text("Close chat (C)")
                    .clicked()
                {
                    *close = true;
                }
            },
        );
        if !self.status.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(status).small().color(color)).wrap());
        }

        ui.add_space(4.0);

        // A hairline under the heading, so the lines have a top to the panel
        // rather than starting in the middle of it.
        let (line, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(line, egui::CornerRadius::ZERO, theme::HAIRLINE);
        ui.add_space(5.0);
    }

    fn request(&mut self, url: &str) {
        if self.emotes.contains_key(url)
            || self.requested.contains(url)
            || self.failed.contains(url)
            || self.requested.len() >= MAX_LOADS_IN_FLIGHT
        {
            return;
        }
        if self.image_req_tx.send((url.to_string(), self.animate)).is_ok() {
            self.requested.insert(url.to_string());
        }
    }
}

/// Ease-out cubic: quick off the mark, settling gently.
fn ease_out(progress: f32) -> f32 {
    let inverse = 1.0 - progress.clamp(0.0, 1.0);
    1.0 - inverse * inverse * inverse
}

/// One line: when it arrived, who said it and what they are in the channel,
/// then their words, with emotes as pictures.
///
/// The time sits in a column of its own at the left edge, and the rest of the
/// line wraps as one block beside it, so a long message breaks under its own
/// name and a column of names stays a column.
fn row(
    ui: &mut egui::Ui,
    emotes: &HashMap<String, Emote>,
    needed: &mut Vec<String>,
    message: &Message,
) -> egui::Rect {
    let full = ui.max_rect();
    let rect = ui
        .horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;

            // Reserve the time column so every name aligns. Center the clock
            // on the body text line height instead of the taller button height
            // so timestamps match the speaker name vertically.
            let line_h = ui.text_style_height(&egui::TextStyle::Body);
            let (_, clock) = ui.allocate_space(egui::vec2(TIME_WIDTH, 0.0));
            ui.painter().text(
                egui::pos2(clock.left(), clock.top() + line_h * 0.5 + 1.0),
                egui::Align2::LEFT_CENTER,
                &message.at,
                egui::FontId::proportional(theme::CAPTION),
                theme::FAINT,
            );

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(LINE_GAP, LINE_GAP);

                for badge in &message.badges {
                    pill(ui, &badge.label, badge.color).on_hover_text(&badge.hint);
                }

                // The 7TV badge comes after Twitch's own, in the same little
                // cluster, and its picture is fetched like an emote's.
                if let Some(url) = &message.seven_tv {
                    badge_image(ui, url, emotes, needed);
                }

                // The name in the speaker's own colour, the colon after it
                // faint: one galley, so the two sit as close as a word and its
                // punctuation rather than as two widgets.
                let mut name = egui::text::LayoutJob::default();
                let font = egui::TextStyle::Body.resolve(ui.style());
                name.append(
                    &message.author,
                    0.0,
                    egui::TextFormat {
                        font_id: font.clone(),
                        color: message.color,
                        ..Default::default()
                    },
                );
                name.append(
                    ":",
                    0.0,
                    egui::TextFormat {
                        font_id: font,
                        color: theme::FAINT,
                        ..Default::default()
                    },
                );
                ui.label(name);

                // Words are laid down as one label per run of text, not one per
                // word: a sentence is kerned and spaced by the font rather than
                // by the gaps between widgets.
                // A `/me` line is the speaker's colour throughout; the word of
                // an emote that has not arrived yet is dimmer than the words
                // around it, unless the whole line is already their colour.
                let body = if message.action {
                    message.color
                } else {
                    theme::TEXT
                };
                let placeholder = if message.action {
                    message.color
                } else {
                    theme::MUTED
                };
                let mut run = String::new();
                for part in &message.parts {
                    match &part.emote {
                        Some(url) => {
                            flush(ui, &mut run, body);
                            match emotes.get(url) {
                                Some(emote) => emote_image(ui, emote),
                                None => {
                                    needed.push(url.clone());
                                    let word = egui::RichText::new(&part.text).color(placeholder);
                                    ui.label(word);
                                }
                            }
                        }
                        None => {
                            if !run.is_empty() {
                                run.push(' ');
                            }
                            run.push_str(&part.text);
                        }
                    }
                }
                flush(ui, &mut run, body);
            });
        })
        .response
        .rect;

    // The whole line is the band the pointer lights up, not just the words on
    // it, so a short message is as easy to point at as a long one.
    egui::Rect::from_min_max(
        egui::pos2(full.left(), rect.top()),
        egui::pos2(full.right().max(rect.right()), rect.bottom()),
    )
}

/// The 7TV badge a chatter carries, at the height of the role pills.
fn badge_image(
    ui: &mut egui::Ui,
    url: &str,
    emotes: &HashMap<String, Emote>,
    needed: &mut Vec<String>,
) {
    let Some(emote) = emotes.get(url) else {
        needed.push(url.to_string());
        return;
    };
    let size = emote.texture.size_vec2();
    let width = if size.y > 0.0 {
        BADGE_HEIGHT * size.x / size.y
    } else {
        BADGE_HEIGHT
    };
    ui.add(
        egui::Image::new((emote.texture.id(), egui::vec2(width, BADGE_HEIGHT)))
            .fit_to_exact_size(egui::vec2(width, BADGE_HEIGHT)),
    );
}

/// Puts a run of plain words on the line, and empties it.
fn flush(ui: &mut egui::Ui, run: &mut String, color: egui::Color32) {
    if run.is_empty() {
        return;
    }
    ui.label(egui::RichText::new(run.as_str()).color(color));
    run.clear();
}

fn emote_image(ui: &mut egui::Ui, emote: &Emote) {
    let size = emote.texture.size_vec2();
    let frame_width = size.x / emote.frames.max(1) as f32;
    let width = if size.y > 0.0 {
        EMOTE_HEIGHT * frame_width / size.y
    } else {
        EMOTE_HEIGHT
    };
    let response = ui.add(
        egui::Image::new((emote.texture.id(), egui::vec2(width, EMOTE_HEIGHT)))
            .uv(emote.uv())
            .fit_to_exact_size(egui::vec2(width, EMOTE_HEIGHT)),
    );
    // An animated emote moves with the clock, so keep painting while one is
    // actually on screen; a chat with none visible asks for nothing.
    if emote.frames > 1 && ui.is_rect_visible(response.rect) {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }
}

/// A role, as the little filled pill a chat client puts beside a name instead
/// of a word the same size as the message. Hovering it says the role in full.
fn pill(ui: &mut egui::Ui, label: &str, color: egui::Color32) -> egui::Response {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::FontId::proportional(9.5), color);
    let size = egui::vec2(galley.size().x + 8.0, 14.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());

    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(3), tint(color, 44));
    painter.galley(rect.center() - galley.size() * 0.5, galley, color);
    response
}

/// The same hue at a fraction of its weight, for the pill behind a badge.
fn tint(color: egui::Color32, alpha: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn build_parts(
    text: &str,
    urls: &HashMap<String, String>,
    native: &[(String, String)],
) -> Vec<Part> {
    let mut parts = Vec::with_capacity(16);

    for word in text.split(' ') {
        if word.is_empty() {
            continue;
        }
        let url = urls.get(word).or_else(|| {
            native
                .iter()
                .find(|(name, _)| name == word)
                .map(|(_, url)| url)
        });

        parts.push(Part {
            text: word.to_string(),
            emote: url.cloned(),
        });
    }

    parts
}

/// The roles Twitch announces in the `badges` tag, as the short caps a line can
/// carry, each in the colour the chat client gives it. Everything else in that
/// tag (predictions, twitchcon, a stream's own campaign) says nothing about who
/// is speaking, so it is dropped.
///
/// `info` is the `badge-info` tag beside it, which carries how long a subscriber
/// has been one — the number Twitch counts on the badge.
fn role_badges(tag: &str, info: &str) -> Vec<Badge> {
    const PRIME: egui::Color32 = egui::Color32::from_rgb(139, 180, 255);
    const BITS: egui::Color32 = egui::Color32::from_rgb(250, 200, 90);
    const VIP: egui::Color32 = egui::Color32::from_rgb(255, 172, 214);
    const STAFF: egui::Color32 = egui::Color32::from_rgb(240, 160, 118);

    let months = info
        .split(',')
        .find_map(|badge| badge.strip_prefix("subscriber/"))
        .unwrap_or("");

    // A founder's crown stands in for the sub badge, which Twitch also sends.
    let founder = tag.split(',').any(|badge| badge.starts_with("founder/"));

    let mut badges: Vec<Badge> = Vec::new();

    for badge in tag.split(',') {
        let set = badge.split('/').next().unwrap_or("");
        let (label, color, hint) = match set {
            "broadcaster" => ("HOST", theme::DANGER, "The channel's host"),
            "moderator" => ("MOD", theme::LIVE, "Moderator"),
            "vip" => ("VIP", VIP, "VIP"),
            "founder" => ("SUB", theme::ACCENT_LIGHT, "Founder"),
            "subscriber" if founder => continue,
            "subscriber" => ("SUB", theme::ACCENT_LIGHT, "Subscriber"),
            "premium" => ("PRIME", PRIME, "Prime"),
            "bits" => ("BITS", BITS, "Cheered bits"),
            "bits-leader" => ("BITS+", BITS, "Top bit cheerer"),
            "turbo" => ("TURBO", theme::ACCENT_LIGHT, "Turbo"),
            "artist-badge" => ("ARTIST", PRIME, "Twitch artist"),
            "partner" => ("✓", theme::ACCENT_LIGHT, "Twitch partner"),
            "staff" => ("STAFF", STAFF, "Twitch staff"),
            "admin" => ("STAFF", STAFF, "Twitch admin"),
            "global_mod" => ("MOD", theme::LIVE, "Twitch global moderator"),
            _ => continue,
        };

        // A subscriber's badge on Twitch counts the months behind it.
        let hint = match (set, months) {
            ("subscriber", months) if !months.is_empty() && months != "0" => {
                format!("Subscriber · {months} months")
            }
            _ => hint.to_string(),
        };

        if !badges.iter().any(|known| known.label == label) {
            badges.push(Badge {
                label: label.to_string(),
                color,
                hint,
            });
        }
    }

    badges
}

/// Twitch lets people pick their own name colour, and the darkest of them (deep
/// blue, dark red) disappear on a panel this dark. Brighten the colour along its
/// own hue rather than mixing it towards white, which is what turned every red
/// name pink and left the panel a wall of pastels.
fn readable(color: egui::Color32) -> egui::Color32 {
    const FLOOR: f32 = 132.0;
    const MOST: f32 = 2.6;

    let luma = |r: f32, g: f32, b: f32| 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let (r, g, b) = (color.r() as f32, color.g() as f32, color.b() as f32);
    if luma(r, g, b) >= FLOOR {
        return color;
    }

    // Scaling keeps the hue and keeps the colour as saturated as it was.
    let scale = (FLOOR / luma(r, g, b).max(1.0)).min(MOST);
    let (r, g, b) = (
        (r * scale).min(255.0),
        (g * scale).min(255.0),
        (b * scale).min(255.0),
    );
    if luma(r, g, b) >= FLOOR {
        return egui::Color32::from_rgb(r as u8, g as u8, b as u8);
    }

    // A colour with no headroom left (a pure blue, a pure red) has to borrow
    // some white; as little as gets it over the floor, so it stays itself.
    let wash = ((FLOOR - luma(r, g, b)) / (255.0 - luma(r, g, b)).max(1.0)).clamp(0.0, 0.6);
    let mix = |value: f32| (value + (255.0 - value) * wash).round() as u8;
    egui::Color32::from_rgb(mix(r), mix(g), mix(b))
}

/// The colours Twitch hands out to people who never picked one, in its own
/// order. Picking from this list rather than spinning a hue is what makes a name
/// here the colour it is on Twitch.
const PALETTE: [egui::Color32; 15] = [
    egui::Color32::from_rgb(0xFF, 0x00, 0x00),
    egui::Color32::from_rgb(0x00, 0x00, 0xFF),
    egui::Color32::from_rgb(0x00, 0xFF, 0x00),
    egui::Color32::from_rgb(0xB2, 0x22, 0x22),
    egui::Color32::from_rgb(0xFF, 0x7F, 0x50),
    egui::Color32::from_rgb(0x9A, 0xCD, 0x32),
    egui::Color32::from_rgb(0xFF, 0x45, 0x00),
    egui::Color32::from_rgb(0x2E, 0x8B, 0x57),
    egui::Color32::from_rgb(0xDA, 0xA5, 0x20),
    egui::Color32::from_rgb(0xD2, 0x69, 0x1E),
    egui::Color32::from_rgb(0x5F, 0x9E, 0xA0),
    egui::Color32::from_rgb(0x1E, 0x90, 0xFF),
    egui::Color32::from_rgb(0xFF, 0x69, 0xB4),
    egui::Color32::from_rgb(0x8A, 0x2B, 0xE2),
    egui::Color32::from_rgb(0x00, 0xFF, 0x7F),
];

/// The name colour for someone Twitch sent none for: one of its own, by a hash
/// that stays the same from one line to the next.
fn default_color(key: &str) -> egui::Color32 {
    let mut hash = 0u32;
    for byte in key.bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(byte as u32);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

// ---------------------------------------------------------------- IRC

fn irc_thread(channel: String, tx: Sender<Update>) {
    let mut stream = match TcpStream::connect(("irc.chat.twitch.tv", 6667)) {
        Ok(stream) => stream,
        Err(err) => {
            let _ = tx.send(Update::Status(format!("Could not connect: {err}")));
            return;
        }
    };

    let nick = format!("justinfan{}", 10_000 + crate::util::request_id() % 80_000);
    let hello = format!(
        "PASS SCHMOOPIIE\r\nNICK {nick}\r\nCAP REQ :twitch.tv/tags twitch.tv/commands\r\nJOIN #{channel}\r\n"
    );
    if stream.write_all(hello.as_bytes()).is_err() {
        let _ = tx.send(Update::Status("Could not join chat".to_string()));
        return;
    }

    let mut reader = BufReader::new(stream);
    let mut raw = String::new();
    let mut room_sent = false;

    loop {
        raw.clear();
        match reader.read_line(&mut raw) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let line = raw.trim_end();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("PING") {
            let _ = reader.get_mut().write_all(b"PONG :tmi.twitch.tv\r\n");
            continue;
        }

        let Some(message) = parse(line) else { continue };

        // Every message carries room-id; the emote sets only need it once.
        if !room_sent {
            if let Some(room) = message
                .tags
                .get("room-id")
                .and_then(|id| id.parse::<u64>().ok())
            {
                room_sent = true;
                let _ = tx.send(Update::Room(room));
            }
        }

        if message.command != "PRIVMSG" {
            continue;
        }
        let Some(text) = message.params.get(1..).map(|rest| rest.join(" ")) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }

        let (text, action) = action_text(text);

        let author = message
            .tags
            .get("display-name")
            .filter(|name| !name.is_empty())
            .cloned()
            .unwrap_or_else(|| message.prefix.unwrap_or_default());

        let color = message
            .tags
            .get("color")
            .and_then(|hex| parse_hex_color(hex));

        // Twitch's own id for the speaker, which is also how 7TV knows them.
        let user_id = message
            .tags
            .get("user-id")
            .filter(|id| !id.is_empty())
            .cloned();

        let emotes = message
            .tags
            .get("emotes")
            .map(|tag| native_emotes(tag, &text))
            .unwrap_or_default();

        let info = message
            .tags
            .get("badge-info")
            .map(String::as_str)
            .unwrap_or("");
        let badges = message
            .tags
            .get("badges")
            .map(|tag| role_badges(tag, info))
            .unwrap_or_default();

        if tx
            .send(Update::Message {
                author,
                color,
                user_id,
                badges,
                text,
                action,
                emotes,
            })
            .is_err()
        {
            break;
        }
    }

    let _ = tx.send(Update::Status("Disconnected".to_string()));
}

/// Asks 7TV which badge a chatter carries, one name at a time, and reports back
/// for the lines already on screen as well as the ones after.
///
/// Most people are not on 7TV at all, which 7TV answers with a 404; that answer
/// is remembered too, so a name is only ever looked up once.
fn badge_thread(ids: Receiver<String>, tx: Sender<Update>) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .user_agent(crate::twitch::UA)
        .build();

    while let Ok(user_id) = ids.recv() {
        let badge = agent
            .get(&format!("https://7tv.io/v3/users/twitch/{user_id}"))
            .call()
            .ok()
            .and_then(|response| {
                let mut bytes = Vec::new();
                response
                    .into_reader()
                    .take(4 * 1024 * 1024)
                    .read_to_end(&mut bytes)
                    .ok()?;
                serde_json::from_slice::<serde_json::Value>(&bytes).ok()
            })
            .and_then(|json| seven_tv_badge(&json));

        if tx
            .send(Update::SevenTv { user_id, badge })
            .is_err()
        {
            break;
        }
    }
}

/// Splits a `/me` line from a sentence. Twitch sends one as a CTCP ACTION: a
/// control byte, the word `ACTION`, the line, and a control byte again. What a
/// chat client shows is the line itself, in the speaker's own colour.
fn action_text(text: String) -> (String, bool) {
    let line = text
        .strip_prefix('\u{1}')
        .and_then(|rest| rest.strip_prefix("ACTION "));
    match line {
        Some(rest) => (rest.trim_end_matches('\u{1}').to_string(), true),
        None => (text, false),
    }
}

/// The 7TV badge carried by the user in a `/v3/users/twitch/<id>` answer, at
/// the size the name beside it is drawn at. Someone who never chose one has no
/// `badge_id`, and someone not on 7TV has no answer at all.
fn seven_tv_badge(json: &serde_json::Value) -> Option<String> {
    let id = json["user"]["style"]["badge_id"].as_str()?;
    if id.is_empty() {
        return None;
    }
    Some(format!("{BADGE_CDN}{id}/1x.webp"))
}

struct Parsed {
    tags: HashMap<String, String>,
    prefix: Option<String>,
    command: String,
    params: Vec<String>,
}

fn parse(line: &str) -> Option<Parsed> {
    let mut rest = line;
    let mut tags = HashMap::new();

    if let Some(after) = rest.strip_prefix('@') {
        let (tag_part, remainder) = after.split_once(' ')?;
        for pair in tag_part.split(';') {
            if let Some((key, value)) = pair.split_once('=') {
                tags.insert(key.to_string(), unescape(value));
            }
        }
        rest = remainder;
    }

    let mut prefix = None;
    if let Some(after) = rest.strip_prefix(':') {
        let (who, remainder) = after.split_once(' ')?;
        prefix = who.split('!').next().map(|nick| nick.to_string());
        rest = remainder;
    }

    let (command, params_part) = match rest.split_once(' ') {
        Some((command, params)) => (command.to_string(), params),
        None => (rest.to_string(), ""),
    };

    let mut params = Vec::new();
    if let Some(index) = params_part.find(" :") {
        for param in params_part[..index].split(' ') {
            if !param.is_empty() {
                params.push(param.to_string());
            }
        }
        params.push(params_part[index + 2..].to_string());
    } else {
        for param in params_part.split(' ') {
            if !param.is_empty() {
                params.push(param.to_string());
            }
        }
    }

    Some(Parsed {
        tags,
        prefix,
        command,
        params,
    })
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some(':') => out.push(';'),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

fn parse_hex_color(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    Some([
        u8::from_str_radix(&hex[0..2], 16).ok()?,
        u8::from_str_radix(&hex[2..4], 16).ok()?,
        u8::from_str_radix(&hex[4..6], 16).ok()?,
    ])
}

/// Twitch's own emotes, e.g. `25:0-4,6-10/1902:12-16`: id and the character
/// ranges it covers, which is also where the name comes from.
fn native_emotes(tag: &str, text: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut emotes = Vec::new();

    for emote in tag.split('/') {
        let Some((id, positions)) = emote.split_once(':') else {
            continue;
        };
        let Some((start, end)) = positions.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) else {
            continue;
        };
        if end >= chars.len() || start > end {
            continue;
        }
        let name: String = chars[start..=end].iter().collect();
        emotes.push((
            name,
            format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/2.0"),
        ));
    }

    emotes
}

// ---------------------------------------------------------------- emotes

fn emote_thread(room_id: u64, tx: Sender<Update>) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .user_agent(crate::twitch::UA)
        .build();

    let get = |url: String| -> Option<serde_json::Value> {
        let text = agent.get(&url).call().ok()?.into_string().ok()?;
        serde_json::from_str(&text).ok()
    };

    let mut urls = HashMap::new();

    // Global sets first, so a channel's own emotes win.
    if let Some(json) = get("https://7tv.io/v3/emote-sets/global".to_string()) {
        collect_7tv(&json, &mut urls);
    }
    if let Some(json) = get(format!("https://7tv.io/v3/users/twitch/{room_id}")) {
        collect_7tv(&json["emote_set"], &mut urls);
    }
    if let Some(json) = get("https://api.betterttv.net/3/cached/emotes/global".to_string()) {
        collect_bttv(&json, &mut urls);
    }
    if let Some(json) = get(format!(
        "https://api.betterttv.net/3/cached/users/twitch/{room_id}"
    )) {
        collect_bttv(&json["channelEmotes"], &mut urls);
        collect_bttv(&json["sharedEmotes"], &mut urls);
    }
    if let Some(json) = get("https://api.frankerfacez.com/v1/set/global".to_string()) {
        collect_ffz(&json, &mut urls);
    }
    if let Some(json) = get(format!("https://api.frankerfacez.com/v1/room/id/{room_id}")) {
        collect_ffz(&json, &mut urls);
    }

    let _ = tx.send(Update::Emotes(urls));
}

fn collect_7tv(json: &serde_json::Value, urls: &mut HashMap<String, String>) {
    let Some(emotes) = json["emotes"].as_array() else {
        return;
    };
    for emote in emotes {
        let (Some(name), Some(id)) = (emote["name"].as_str(), emote["id"].as_str()) else {
            continue;
        };
        // An animated emote is drawn at 28 px, so 1x is enough and keeps all
        // of its frames to a quarter of the memory 2x would need.
        let animated = emote["data"]["animated"].as_bool().unwrap_or(false);
        let size = if animated { "1x" } else { "2x" };
        urls.insert(
            name.to_string(),
            format!("https://cdn.7tv.app/emote/{id}/{size}.webp"),
        );
    }
}

fn collect_bttv(json: &serde_json::Value, urls: &mut HashMap<String, String>) {
    let Some(emotes) = json.as_array() else {
        return;
    };
    for emote in emotes {
        let (Some(code), Some(id)) = (emote["code"].as_str(), emote["id"].as_str()) else {
            continue;
        };
        urls.insert(
            code.to_string(),
            format!("https://cdn.betterttv.net/emote/{id}/2x"),
        );
    }
}

fn collect_ffz(json: &serde_json::Value, urls: &mut HashMap<String, String>) {
    let Some(sets) = json["sets"].as_object() else {
        return;
    };
    for set in sets.values() {
        let Some(emotes) = set["emoticons"].as_array() else {
            continue;
        };
        for emote in emotes {
            let (Some(name), Some(id)) = (emote["name"].as_str(), emote["id"].as_u64()) else {
                continue;
            };
            urls.insert(
                name.to_string(),
                format!("https://cdn.frankerfacez.com/emote/{id}/2"),
            );
        }
    }
}

/// Decodes an emote picture into one horizontal strip of frames (one frame for a
/// still emote).
fn decode(bytes: &[u8], animate: bool) -> Option<(egui::ColorImage, usize, Vec<f32>)> {
    if animate {
        if let Some(animated) = decode_animation(bytes) {
            return Some(animated);
        }
    }

    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    if size[0] == 0 || size[1] == 0 {
        return None;
    }
    Some((
        egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
        1,
        vec![0.0],
    ))
}

fn decode_animation(bytes: &[u8]) -> Option<(egui::ColorImage, usize, Vec<f32>)> {
    use image::AnimationDecoder;

    let format = image::guess_format(bytes).ok()?;
    let cursor = std::io::Cursor::new(bytes);
    let mut iter = match format {
        image::ImageFormat::Gif => image::codecs::gif::GifDecoder::new(cursor)
            .ok()?
            .into_frames(),
        image::ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(cursor)
            .ok()?
            .into_frames(),
        _ => return None,
    };
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    for frame in iter.by_ref().take(MAX_FRAMES) {
        let Ok(frame) = frame else {
            return None;
        };
        frames.push(frame);
    }
    if frames.len() < 2 {
        return None;
    }

    let width = frames[0].buffer().width() as usize;
    let height = frames[0].buffer().height() as usize;
    if width == 0 || height == 0 {
        return None;
    }

    let count = frames.len().min(MAX_STRIP_WIDTH / width);
    if count < 2 {
        return None;
    }
    let mut pixels = vec![0u8; width * count * height * 4];
    let mut delays = Vec::with_capacity(count);

    for (index, frame) in frames.into_iter().take(count).enumerate() {
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        let seconds = if denominator == 0 {
            0.1
        } else {
            numerator as f32 / denominator as f32 / 1000.0
        };
        delays.push(seconds.clamp(0.02, 0.5));

        let buffer = frame.into_buffer();
        if buffer.width() as usize != width || buffer.height() as usize != height {
            continue;
        }

        let raw = buffer.as_raw();
        for row in 0..height {
            let source = row * width * 4;
            let target = (row * width * count + index * width) * 4;
            pixels[target..target + width * 4].copy_from_slice(&raw[source..source + width * 4]);
        }
    }

    if count < 2 {
        return None;
    }

    Some((
        egui::ColorImage::from_rgba_unmultiplied([width * count, height], &pixels),
        count,
        delays,
    ))
}

/// The first frame of a strip, on its own.
fn first_frame(image: &egui::ColorImage, frames: usize) -> egui::ColorImage {
    let width = image.size[0] / frames.max(1);
    let height = image.size[1];
    let raw = image.as_raw();
    let row = image.size[0] * 4;
    let mut pixels = vec![0u8; width * height * 4];

    for line in 0..height {
        let source = line * row;
        let target = line * width * 4;
        pixels[target..target + width * 4].copy_from_slice(&raw[source..source + width * 4]);
    }

    egui::ColorImage::from_rgba_unmultiplied([width, height], &pixels)
}

// ---------------------------------------------------------------- terminal check

/// Backs `--chat <channel>`: joins the channel, prints a few messages and what
/// the emote sets turned out to be (including whether one decodes), then
/// returns. No window, no egui.
pub fn probe(channel: &str, seconds: u64) {
    let Some(channel) = crate::util::normalize_channel(channel) else {
        println!("not a channel name");
        return;
    };

    let (tx, rx) = mpsc::channel();
    let thread_tx = tx.clone();
    let thread_channel = channel.clone();
    std::thread::spawn(move || irc_thread(thread_channel, thread_tx));

    let start = std::time::Instant::now();
    let mut seen = 0usize;
    let mut printed = 0usize;
    let mut emotes = 0usize;

    while start.elapsed() < Duration::from_secs(seconds) {
        match rx.recv_timeout(Duration::from_millis(400)) {
            Ok(Update::Message { author, text, .. }) => {
                seen += 1;
                if printed < 6 {
                    println!("  {author}: {text}");
                    printed += 1;
                }
            }
            Ok(Update::Room(room)) => {
                println!("room id: {room}");
                let tx = tx.clone();
                std::thread::spawn(move || emote_thread(room, tx));
            }
            Ok(Update::Emotes(urls)) => {
                emotes = urls.len();
                println!("emote names: {emotes}");
                let mut names: Vec<&String> = urls.keys().collect();
                names.sort();
                for name in names.iter().take(6) {
                    println!("  {name} -> {}", urls[*name]);
                }
                let mut animated = None;
                let mut still = None;
                for (name, url) in urls.iter().take(25) {
                    if let Some((width, height, frames)) = load_emote(url) {
                        if frames > 1 && animated.is_none() {
                            animated = Some((name.clone(), width, height, frames));
                        }
                        still.get_or_insert((name.clone(), width, height, frames));
                    }
                    if animated.is_some() {
                        break;
                    }
                }
                if let Some((name, width, height, frames)) = animated {
                    println!("animated emote decoded: {name} {width}x{height}, {frames} frames");
                } else {
                    println!("no animated emote decoded in the first 25");
                }
                if let Some((name, width, height, frames)) = still {
                    println!("still emote decoded: {name} {width}x{height}, {frames} frame(s)");
                }
            }
            Ok(Update::Status(status)) => println!("{status}"),
            Ok(Update::SevenTv { user_id, badge }) => match badge {
                Some(url) => println!("7tv badge for {user_id}: {url}"),
                None => println!("{user_id} has no 7tv badge"),
            },
            Err(_) => {}
        }
    }

    println!("chat lines seen: {seen}, emote names known: {emotes}");
}

fn load_emote(url: &str) -> Option<(u32, u32, usize)> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent(crate::twitch::UA)
        .build();

    let mut bytes = Vec::new();
    agent
        .get(url)
        .call()
        .ok()?
        .into_reader()
        .take(2 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;

    let (image, frames, _) = decode(&bytes, true)?;
    Some((
        image.size[0] as u32 / frames as u32,
        image.size[1] as u32,
        frames,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luma(color: egui::Color32) -> f32 {
        0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32
    }

    #[test]
    fn roles_become_the_pills_twitch_shows() {
        let badges = role_badges(
            "broadcaster/1,subscriber/12,glhf-pledge/1,predictions/blue-1",
            "subscriber/26",
        );

        let labels: Vec<&str> = badges.iter().map(|badge| badge.label.as_str()).collect();
        assert_eq!(labels, ["HOST", "SUB"]);
        assert_eq!(badges[1].hint, "Subscriber · 26 months");
    }

    #[test]
    fn a_role_is_only_carried_once() {
        // A founder gets the crown rather than the sub badge Twitch sends with it.
        let badges = role_badges("subscriber/3,founder/1", "subscriber/3");
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[0].hint, "Founder");
    }

    #[test]
    fn name_colours_are_lifted_without_turning_pastel() {
        // A pure red is what a washed-out lift turned pink: it has to stay red.
        let red = readable(egui::Color32::from_rgb(255, 0, 0));
        assert!(red.r() > 200);
        assert!(red.g() < 120);
        assert!(luma(red) >= 125.0);

        // A colour that is already bright is left exactly alone.
        let pink = egui::Color32::from_rgb(0xFF, 0x69, 0xB4);
        assert_eq!(readable(pink), pink);
    }

    #[test]
    fn a_name_with_no_colour_gets_twitches_own() {
        let color = default_color("71092938");
        assert!(PALETTE.contains(&color));
        // The same person, the same colour, line after line.
        assert_eq!(color, default_color("71092938"));
    }

    #[test]
    fn a_me_line_loses_its_wrapping() {
        let (text, action) = action_text("\u{1}ACTION dances about\u{1}".to_string());
        assert_eq!(text, "dances about");
        assert!(action);

        let (text, action) = action_text("just a sentence".to_string());
        assert_eq!(text, "just a sentence");
        assert!(!action);
    }

    #[test]
    fn a_line_lays_out_with_its_badges_and_its_badge_picture() {
        let ctx = egui::Context::default();
        let badge = "https://cdn.7tv.app/badge/01JJJ74CRHZBRMCM8F4Y2WBN6R/1x.webp".to_string();
        let message = Message {
            author: "someone".to_string(),
            color: egui::Color32::from_rgb(255, 105, 180),
            badges: role_badges("broadcaster/1,subscriber/12,partner/1", "subscriber/26"),
            seven_tv: Some(badge.clone()),
            user_id: Some("71092938".to_string()),
            id: 1,
            at: "14:05".to_string(),
            action: false,
            text: "kekw what a stream".to_string(),
            native: Vec::new(),
            parts: build_parts("kekw what a stream", &HashMap::new(), &[]),
            arrived: Instant::now(),
        };

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 200.0));
        let mut needed: Vec<String> = Vec::new();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let rect = row(ui, &HashMap::new(), &mut needed, &message);
                    assert!(rect.width() >= 340.0, "the line spans the panel");
                    assert!(rect.height() > 0.0);
                });
            },
        );
        output.textures_delta.clear();

        // The badge's picture has not arrived, so the line asks for it.
        assert!(needed.contains(&badge));
    }

    #[test]
    fn a_7tv_badge_is_read_out_of_the_answer() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{"user":{"style":{"color":-5635841,"badge_id":"01JJJ74CRHZBRMCM8F4Y2WBN6R"}}}"#,
        )
        .unwrap();
        assert_eq!(
            seven_tv_badge(&json).as_deref(),
            Some("https://cdn.7tv.app/badge/01JJJ74CRHZBRMCM8F4Y2WBN6R/1x.webp")
        );

        // A 7TV account with no badge picked, and no 7TV account at all.
        let none: serde_json::Value =
            serde_json::from_str(r#"{"user":{"style":{"color":-5635841}}}"#).unwrap();
        assert_eq!(seven_tv_badge(&none), None);
        assert_eq!(seven_tv_badge(&serde_json::Value::Null), None);
    }

    #[test]
    fn failed_emote_releases_inflight_slot() {
        let (_tx, rx) = mpsc::channel();
        let (images_tx, images_rx) = mpsc::channel();
        let (image_req_tx, _image_req_rx) = mpsc::channel();
        let (badges_tx, _badges_rx) = mpsc::channel();

        let mut chat = Chat {
            channel: "test".to_string(),
            status: String::new(),
            room_id: None,
            messages: VecDeque::new(),
            tx: _tx,
            rx,
            images_rx,
            badges_tx,
            emote_urls: HashMap::new(),
            emotes: HashMap::new(),
            emote_count: 0,
            badge_count: 0,
            animated_count: 0,
            seven_tv: HashMap::new(),
            seven_tv_asked: HashSet::new(),
            hover: None,
            rows: HashMap::new(),
            rows_next: HashMap::new(),
            needed: Vec::new(),
            next_id: 0,
            animate: true,
            animate_messages: false,
            requested: HashSet::new(),
            failed: HashSet::new(),
            image_req_tx,
            emotes_dirty: false,
            emote_thread: false,
            pinned: true,
            unread: 0,
            jump: false,
        };

        let ctx = egui::Context::default();
        let url = "https://example.invalid/missing.webp".to_string();
        chat.request(&url);
        assert!(chat.requested.contains(&url));

        images_tx
            .send(Loaded {
                url: url.clone(),
                data: None,
            })
            .unwrap();
        chat.poll(&ctx);

        assert!(!chat.requested.contains(&url));
        assert!(chat.failed.contains(&url));
        // A dead URL is not queued again on subsequent frames.
        chat.request(&url);
        assert!(!chat.requested.contains(&url));
    }
}
