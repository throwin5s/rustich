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
use std::time::Duration;

use eframe::egui;

/// Messages kept in memory (the window shows the last `VISIBLE_MESSAGES`).
const MAX_MESSAGES: usize = 200;
const VISIBLE_MESSAGES: usize = 80;
const MAX_TEXTURES: usize = 400;
const EMOTE_HEIGHT: f32 = 26.0;
const MAX_LOADS_IN_FLIGHT: usize = 6;

pub struct Part {
    text: String,
    emote: Option<String>,
}

pub struct Message {
    pub author: String,
    pub color: egui::Color32,
    text: String,
    native: Vec<(String, String)>,
    parts: Vec<Part>,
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
    textures: HashMap<String, egui::TextureHandle>,
    requested: HashSet<String>,
    emotes_dirty: bool,
    emote_thread: bool,
}

enum Update {
    Message {
        author: String,
        color: Option<[u8; 3]>,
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
}

impl Chat {
    pub fn new(channel: &str) -> Chat {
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
            textures: HashMap::new(),
            requested: HashSet::new(),
            emotes_dirty: false,
            emote_thread: false,
        }
    }

    /// Drains what the network threads produced and turns finished downloads
    /// into textures. Cheap to call every frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut added = 0;

        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Message {
                    author,
                    color,
                    text,
                    emotes,
                } => {
                    let color = color
                        .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b))
                        .unwrap_or_else(|| author_color(&author));
                    let parts = build_parts(&text, &self.emote_urls, &emotes);
                    self.messages.push_back(Message {
                        author,
                        color,
                        text,
                        native: emotes,
                        parts,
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
            if self.textures.len() >= MAX_TEXTURES {
                continue;
            }
            let texture = ctx.load_texture(
                loaded.url.clone(),
                loaded.image,
                egui::TextureOptions::LINEAR,
            );
            self.textures.insert(loaded.url, texture);
        }

        if added > 0 && self.status.starts_with("connecting") {
            self.status = String::new();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(format!("#{}", self.channel))
                    .strong()
                    .color(egui::Color32::from_gray(200)),
            );
            if !self.status.is_empty() {
                ui.label(
                    egui::RichText::new(&self.status)
                        .small()
                        .color(egui::Color32::from_gray(130)),
                );
            }
        });
        ui.separator();

        let mut needed: Vec<String> = Vec::new();

        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let start = self.messages.len().saturating_sub(VISIBLE_MESSAGES);
                for message in self.messages.iter().skip(start) {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        ui.label(
                            egui::RichText::new(format!("{}:", message.author))
                                .color(message.color)
                                .strong(),
                        );
                        for part in &message.parts {
                            match &part.emote {
                                Some(url) => match self.textures.get(url) {
                                    Some(texture) => {
                                        let size = texture.size_vec2();
                                        let height = EMOTE_HEIGHT;
                                        let width = if size.y > 0.0 {
                                            height * size.x / size.y
                                        } else {
                                            height
                                        };
                                        ui.add(
                                            egui::Image::new((
                                                texture.id(),
                                                egui::vec2(width, height),
                                            ))
                                            .fit_to_exact_size(egui::vec2(width, height)),
                                        );
                                    }
                                    None => {
                                        needed.push(url.clone());
                                        ui.label(egui::RichText::new(&part.text).color(
                                            egui::Color32::from_gray(150),
                                        ));
                                    }
                                },
                                None => {
                                    ui.label(&part.text);
                                }
                            }
                        }
                    });
                }
            });

        for url in needed {
            self.request(&url);
        }
    }

    fn request(&mut self, url: &str) {
        if self.textures.contains_key(url)
            || self.requested.contains(url)
            || self.requested.len() >= MAX_LOADS_IN_FLIGHT
        {
            return;
        }
        self.requested.insert(url.to_string());

        let tx = self.images_tx.clone();
        let url = url.to_string();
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
            let Ok(image) = image::load_from_memory(&bytes) else {
                return;
            };
            let rgba = image.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            let _ = tx.send(Loaded { url, image });
        });
    }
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

        if tx
            .send(Update::Message {
                author,
                color,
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
        urls.insert(
            name.to_string(),
            format!("https://cdn.7tv.app/emote/{id}/2x.webp"),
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
                if let Some((name, url)) = urls.iter().next() {
                    match load_emote(url) {
                        Some((width, height)) => {
                            println!("decoded {name}: {width}x{height} from {url}")
                        }
                        None => println!("{name} did NOT decode: {url}"),
                    }
                }
            }
            Ok(Update::Status(status)) => println!("{status}"),
            Err(_) => {}
        }
    }

    println!("chat lines seen: {seen}, emote names known: {emotes}");
}

fn load_emote(url: &str) -> Option<(u32, u32)> {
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

    let image = image::load_from_memory(&bytes).ok()?;
    Some((image.width(), image.height()))
}
