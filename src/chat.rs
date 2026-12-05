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
const MAX_LOADS_IN_FLIGHT: usize = 6;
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

pub struct Part {
    text: String,
    emote: Option<String>,
}

pub struct Message {
    pub author: String,
    pub color: egui::Color32,
    /// `MOD`, `VIP`, `SUB`, `HOST` — the roles Twitch announced with the line.
    pub badges: Vec<String>,
    /// The time of day it arrived, `14:05`.
    pub at: String,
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
    images_tx: Sender<Loaded>,
    images_rx: Receiver<Loaded>,
    emote_urls: HashMap<String, String>,
    emotes: HashMap<String, Emote>,
    animate: bool,
    animate_messages: bool,
    requested: HashSet<String>,
    emotes_dirty: bool,
    emote_thread: bool,
    /// Whether the log follows new lines. Reading back through it turns this
    /// off, so the next message does not pull the panel out from under you.
    pinned: bool,
}

enum Update {
    Message {
        author: String,
        color: Option<[u8; 3]>,
        badges: Vec<String>,
        text: String,
        emotes: Vec<(String, String)>,
    },
    Room(u64),
    Emotes(HashMap<String, String>),
    Status(String),
}

struct Loaded {
    url: String,
    image: egui::ColorImage,
    frames: usize,
    delays: Vec<f32>,
}

impl Chat {
    pub fn new(channel: &str, animate: bool, animate_messages: bool) -> Chat {
        let (tx, rx) = mpsc::channel();
        let (images_tx, images_rx) = mpsc::channel();

        let thread_tx = tx.clone();
        let thread_channel = channel.to_string();
        std::thread::spawn(move || irc_thread(thread_channel, thread_tx));

        Chat {
            channel: channel.to_string(),
            status: "connecting…".to_string(),
            room_id: None,
            messages: VecDeque::new(),
            tx,
            rx,
            images_tx,
            images_rx,
            emote_urls: HashMap::new(),
            emotes: HashMap::new(),
            animate,
            animate_messages,
            requested: HashSet::new(),
            emotes_dirty: false,
            emote_thread: false,
            pinned: true,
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
            self.requested.clear();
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
                    badges,
                    text,
                    emotes,
                } => {
                    let color = readable(
                        color
                            .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b))
                            .unwrap_or_else(|| author_color(&author)),
                    );
                    let parts = build_parts(&text, &self.emote_urls, &emotes);
                    // A burst of messages (joining chat, changing channel)
                    // cascades in rather than starting together.
                    let stagger = (ENTRANCE_STAGGER_MS * queued.min(ENTRANCE_STAGGER_MAX) as u64)
                        .min(ENTRANCE_STAGGER_CAP);
                    queued += 1;
                    let arrived = Instant::now() + Duration::from_millis(stagger);
                    self.messages.push_back(Message {
                        author,
                        color,
                        badges,
                        at: clock::hhmm(),
                        text,
                        native: emotes,
                        parts,
                        arrived,
                    });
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
                Update::Status(status) => self.status = status,
            }
        }

        while let Some(message) = self.messages.front() {
            if self.messages.len() <= MAX_MESSAGES {
                break;
            }
            let _ = message;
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
            if self.emotes.len() >= MAX_TEXTURES {
                continue;
            }

            // Keep the animated set within its own budget by showing the first
            // frame of anything extra.
            let animated = self.emotes.values().filter(|emote| emote.frames > 1).count();
            let mut frames = loaded.frames;
            let mut delays = loaded.delays;
            let mut image = loaded.image;
            if frames > 1 && animated >= MAX_ANIMATED {
                image = first_frame(&image, frames);
                frames = 1;
                delays = vec![0.0];
            }

            let texture = ctx.load_texture(loaded.url.clone(), image, egui::TextureOptions::LINEAR);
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

        if added > 0 && self.status.starts_with("connecting") {
            self.status = String::new();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, opacity: f32, close: &mut bool) {
        self.heading(ui, opacity, close);

        let mut needed: Vec<String> = Vec::new();
        let animate = self.animate_messages;
        let channel = self.channel.clone();

        {
            let emotes = &self.emotes;

            // One scroll area per channel, so coming back to a chat finds the
            // place you left it rather than the other channel's.
            let area = egui::ScrollArea::vertical()
                .id_salt(("rustich-chat-log", channel.as_str()))
                .stick_to_bottom(self.pinned)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let start = self.messages.len().saturating_sub(VISIBLE_MESSAGES);
                    // Only the newest few fade. A busy chat is twenty lines a
                    // second, and a screenful of lines each sliding up into
                    // place is what made it feel like it was stuttering.
                    let fading = self.messages.len().saturating_sub(ENTRANCE_LINES);
                    // A message's own wrapped lines are 4 px apart (`row`), so
                    // messages need a little more than that to read as separate
                    // from one another rather than as more of the same.
                    ui.spacing_mut().item_spacing.y = 6.0;

                    for (offset, message) in self.messages.iter().skip(start).enumerate() {
                        let progress = if animate && start + offset >= fading {
                            message.entrance()
                        } else {
                            1.0
                        };

                        if progress >= 1.0 {
                            row(ui, emotes, &mut needed, message);
                            continue;
                        }

                        // A fade in place: the line takes its room straight
                        // away and only its opacity moves, so nothing above it
                        // shifts and nothing has to be laid out twice.
                        ui.ctx().request_repaint();

                        let before = ui.opacity();
                        ui.set_opacity(before * ease_out(progress));
                        row(ui, emotes, &mut needed, message);
                        ui.set_opacity(before);
                    }

                    // Room under the last line, so the newest one is never
                    // pressed against the bottom edge.
                    ui.add_space(4.0);
                });

            // Scrolling away from the bottom stops the log following new lines,
            // so a line cannot pull the panel out from under what you are
            // reading; scrolling back down to the end starts that again.
            let bottom = area.content_size.y - area.inner_rect.height();
            self.pinned = area.state.unclamped_offset().y >= bottom - 8.0;
        }

        for url in needed {
            self.request(&url);
        }
    }

    /// The channel and, when the socket has something to say, its status: a
    /// small dot while the chat is connected, and the reason when it is not.
    /// The column's × sits at the end of the same row, so a chat is one heading
    /// rather than a "Chat" over a channel name.
    fn heading(&self, ui: &mut egui::Ui, opacity: f32, close: &mut bool) {
        // Chrome like the bar: a line moves, the channel's name sits in one
        // place all evening, so it fades where it stands. The × does not: it
        // is the only way to put the chat away with the mouse, and a control
        // that fades out of reach is not one.
        egui::Sides::new().show(
            ui,
            |ui| {
                ui.scope(|ui| {
                    ui.multiply_opacity(opacity);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(
                            egui::RichText::new(format!("#{}", self.channel))
                                .strong()
                                .color(egui::Color32::from_gray(226)),
                        );

                        if self.status.is_empty() {
                            let (dot, response) =
                                ui.allocate_exact_size(egui::vec2(6.0, 6.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.0, theme::LIVE);
                            response.on_hover_text("joined Twitch chat");
                        } else {
                            ui.label(
                                egui::RichText::new(&self.status)
                                    .small()
                                    .color(theme::FAINT),
                            );
                        }
                    });
                });
            },
            |ui| {
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("×").color(theme::FAINT))
                            .frame(false)
                            .small(),
                    )
                    .on_hover_text("close the chat: C brings it back")
                    .clicked()
                {
                    *close = true;
                }
            },
        );

        ui.add_space(6.0);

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
            || self.requested.len() >= MAX_LOADS_IN_FLIGHT
        {
            return;
        }
        self.requested.insert(url.to_string());

        let tx = self.images_tx.clone();
        let url = url.to_string();
        let animate = self.animate;
        std::thread::spawn(move || {
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(8))
                .timeout(Duration::from_secs(15))
                .user_agent(crate::twitch::UA)
                .build();

            let Ok(response) = agent.get(&url).call() else {
                return;
            };
            let mut bytes = Vec::new();
            if response
                .into_reader()
                .take(2 * 1024 * 1024)
                .read_to_end(&mut bytes)
                .is_err()
            {
                return;
            }
            let Some((image, frames, delays)) = decode(&bytes, animate) else {
                return;
            };
            let _ = tx.send(Loaded {
                url,
                image,
                frames,
                delays,
            });
        });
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
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;

        // The time's column is reserved before the line is laid out, so every
        // name in the panel starts at the same place. `horizontal_top` puts the
        // reservation at the row's top, and the block's first line starts at
        // `interact_size.y` tall with its text centred, so half of that is the
        // middle of the line the time belongs beside.
        let (_, clock) = ui.allocate_space(egui::vec2(TIME_WIDTH, 0.0));
        ui.painter().text(
            egui::pos2(
                clock.left(),
                clock.top() + ui.spacing().interact_size.y * 0.5,
            ),
            egui::Align2::LEFT_CENTER,
            &message.at,
            egui::FontId::proportional(theme::CAPTION),
            theme::FAINT,
        );

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);

            for badge in &message.badges {
                pill(ui, badge);
            }

            ui.label(
                egui::RichText::new(format!("{}:", message.author))
                    .color(message.color)
                    .strong(),
            );

            // Words are laid down as one label per run of text, not one per
            // word: a sentence is kerned and spaced by the font rather than
            // by the gaps between widgets.
            let mut run = String::new();
            for part in &message.parts {
                match &part.emote {
                    Some(url) => {
                        flush(ui, &mut run);
                        match emotes.get(url) {
                            Some(emote) => emote_image(ui, emote),
                            None => {
                                needed.push(url.clone());
                                ui.label(egui::RichText::new(&part.text).color(theme::MUTED));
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
            flush(ui, &mut run);
        });
    });
}

/// Puts a run of plain words on the line, and empties it.
fn flush(ui: &mut egui::Ui, run: &mut String) {
    if run.is_empty() {
        return;
    }
    ui.label(egui::RichText::new(run.as_str()).color(theme::TEXT));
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
    ui.add(
        egui::Image::new((emote.texture.id(), egui::vec2(width, EMOTE_HEIGHT)))
            .uv(emote.uv())
            .fit_to_exact_size(egui::vec2(width, EMOTE_HEIGHT)),
    );
}

/// A role, as the little filled pill a chat client puts beside a name instead
/// of a word the same size as the message.
fn pill(ui: &mut egui::Ui, label: &str) {
    let color = match label {
        "HOST" => theme::DANGER,
        "MOD" => theme::LIVE,
        "VIP" => egui::Color32::from_rgb(255, 172, 214),
        _ => theme::ACCENT_LIGHT,
    };

    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), egui::FontId::proportional(9.5), color);
    let size = egui::vec2(galley.size().x + 8.0, 14.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());

    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(3), tint(color, 44));
    painter.galley(rect.center() - galley.size() * 0.5, galley, color);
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
        let url = urls
            .get(word)
            .or_else(|| native.iter().find(|(name, _)| name == word).map(|(_, url)| url));

        parts.push(Part {
            text: word.to_string(),
            emote: url.cloned(),
        });
    }

    parts
}

/// The roles Twitch announces in the `badges` tag, as the short caps a line can
/// carry. Everything else in that tag (predictions, twitchcon, …) says nothing
/// about who is speaking, so it is dropped.
fn role_badges(tag: &str) -> Vec<String> {
    let mut labels: Vec<String> = Vec::new();

    for badge in tag.split(',') {
        let label = match badge.split('/').next().unwrap_or("") {
            "broadcaster" => "HOST",
            "moderator" => "MOD",
            "vip" => "VIP",
            "subscriber" | "founder" => "SUB",
            _ => continue,
        };
        if !labels.iter().any(|known| known == label) {
            labels.push(label.to_string());
        }
    }

    labels
}

/// Twitch lets people pick their own name colour, and the darkest of them (deep
/// blue, dark red) disappear on a panel this dark. Lift the brightness until the
/// name is worth reading, keeping the hue.
fn readable(color: egui::Color32) -> egui::Color32 {
    const FLOOR: f32 = 150.0;

    let luma =
        0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32;
    if luma >= FLOOR {
        return color;
    }

    let lift = ((FLOOR - luma) / FLOOR * 0.85).clamp(0.0, 1.0);
    let mix = |value: u8| {
        let value = value as f32;
        (value + (255.0 - value) * lift).round() as u8
    };
    egui::Color32::from_rgb(mix(color.r()), mix(color.g()), mix(color.b()))
}

fn author_color(author: &str) -> egui::Color32 {
    // Twitch picks a colour per name too; a stable hash is enough here.
    let mut hash = 0u32;
    for byte in author.bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(byte as u32);
    }
    let hue = (hash % 360) as f32;
    let (r, g, b) = hsv_to_rgb(hue, 0.55, 0.95);
    egui::Color32::from_rgb(r, g, b)
}

fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> (u8, u8, u8) {
    let c = value * saturation;
    let h = hue / 60.0;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = value - c;
    (
        ((r + m) * 255.0) as u8,
        ((g + m) * 255.0) as u8,
        ((b + m) * 255.0) as u8,
    )
}

// ---------------------------------------------------------------- IRC

fn irc_thread(channel: String, tx: Sender<Update>) {
    let mut stream = match TcpStream::connect(("irc.chat.twitch.tv", 6667)) {
        Ok(stream) => stream,
        Err(err) => {
            let _ = tx.send(Update::Status(format!("chat: {err}")));
            return;
        }
    };

    let nick = format!("justinfan{}", 10_000 + crate::util::request_id() % 80_000);
    let hello = format!(
        "PASS SCHMOOPIIE\r\nNICK {nick}\r\nCAP REQ :twitch.tv/tags twitch.tv/commands\r\nJOIN #{channel}\r\n"
    );
    if stream.write_all(hello.as_bytes()).is_err() {
        let _ = tx.send(Update::Status("chat: could not join".to_string()));
        return;
    }

    let mut reader = BufReader::new(stream);
    let mut room_sent = false;

    loop {
        let mut raw = String::new();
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

        let emotes = message
            .tags
            .get("emotes")
            .map(|tag| native_emotes(tag, &text))
            .unwrap_or_default();

        let badges = message
            .tags
            .get("badges")
            .map(|tag| role_badges(tag))
            .unwrap_or_default();

        if tx
            .send(Update::Message {
                author,
                color,
                badges,
                text,
                emotes,
            })
            .is_err()
        {
            break;
        }
    }

    let _ = tx.send(Update::Status("chat closed".to_string()));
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
    let frames = match format {
        image::ImageFormat::Gif => image::codecs::gif::GifDecoder::new(cursor)
            .ok()?
            .into_frames()
            .collect_frames()
            .ok()?,
        image::ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(cursor)
            .ok()?
            .into_frames()
            .collect_frames()
            .ok()?,
        _ => return None,
    };
    if frames.len() < 2 {
        return None;
    }

    let width = frames[0].buffer().width() as usize;
    let height = frames[0].buffer().height() as usize;
    if width == 0 || height == 0 {
        return None;
    }

    let count = frames.len().min(MAX_FRAMES);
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
                    match load_emote(url) {
                        Some((width, height, frames)) => {
                            if frames > 1 && animated.is_none() {
                                animated = Some((name.clone(), width, height, frames));
                            }
                            still.get_or_insert((name.clone(), width, height, frames));
                        }
                        None => {}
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
    Some((image.size[0] as u32 / frames as u32, image.size[1] as u32, frames))
}
