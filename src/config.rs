//! Settings that survive a restart, kept in a plain text file next to the app's
//! other preferences.

use std::fs;
use std::path::PathBuf;

use crate::twitch::Quality;

pub struct Config {
    pub channel: String,
    pub auth: String,
    pub quality: Quality,
    pub block_ads: bool,
    pub volume: f32,
    pub muted: bool,
    pub auto_update: bool,
    pub animate_emotes: bool,
    pub animate_messages: bool,
    /// Whether the chat is Chatterino's own window rather than the column this
    /// app draws. Neither is ever on screen at once: they are the same messages.
    pub chatterino: bool,
    /// Where Chatterino's executable is, when it is not where it installs
    /// itself: its Windows installer puts nothing on the `PATH`.
    pub chatterino_path: String,
    /// Whether the tab strip slides away when the pointer leaves it. A strip of
    /// channel names never changes, and a picture that never changes is what
    /// burns into a screen.
    pub hide_tabs: bool,
    pub recents: Vec<String>,
    /// The channels a multi view opens, in the order they were picked.
    pub multi: Vec<String>,
    /// The channel tabs that come back next time.
    pub tabs: Vec<String>,
    /// Where the window was left: `x, y, width, height` in points.
    pub window: Option<[f32; 4]>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            channel: String::new(),
            auth: String::new(),
            quality: Quality::Auto,
            block_ads: true,
            volume: 80.0,
            muted: false,
            auto_update: true,
            animate_emotes: true,
            animate_messages: true,
            chatterino: false,
            chatterino_path: String::new(),
            hide_tabs: true,
            recents: Vec::new(),
            multi: Vec::new(),
            tabs: Vec::new(),
            window: None,
        }
    }
}

pub(crate) fn directory() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Rustich")
        })
    }

    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Rustich"))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(|dir| PathBuf::from(dir).join("rustich"))
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config").join("rustich"))
            })
    }
}

impl Config {
    pub fn load() -> Config {
        let mut config = Config::default();
        let Some(path) = directory().map(|dir| dir.join("config.conf")) else {
            return config;
        };
        let Ok(text) = fs::read_to_string(path) else {
            return config;
        };

        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "channel" => config.channel = value.to_string(),
                "auth" => config.auth = value.to_string(),
                "quality" => config.quality = Quality::parse(value),
                "block_ads" => config.block_ads = value == "1",
                "volume" => config.volume = value.parse().unwrap_or(80.0),
                "muted" => config.muted = value == "1",
                "auto_update" => config.auto_update = value == "1",
                "animate_emotes" => config.animate_emotes = value == "1",
                "animate_messages" => config.animate_messages = value == "1",
                "chatterino" => config.chatterino = value == "1",
                "chatterino_path" => config.chatterino_path = value.to_string(),
                "hide_tabs" => config.hide_tabs = value == "1",
                "recent" if !value.is_empty() => {
                    let name = value.to_string();
                    if !config.recents.contains(&name) {
                        config.recents.push(name);
                    }
                }
                "window" => config.window = parse_window(value),
                "tabs" if !value.is_empty() => {
                    let name = value.to_string();
                    if !config.tabs.contains(&name) {
                        config.tabs.push(name);
                    }
                }
                "multi" if !value.is_empty() => {
                    let name = value.to_string();
                    if !config.multi.contains(&name) && config.multi.len() < 4 {
                        config.multi.push(name);
                    }
                }
                _ => {}
            }
        }

        config
    }

    pub fn save(&self) {
        let Some(dir) = directory() else { return };
        let _ = fs::create_dir_all(&dir);

        let mut out = String::new();
        out.push_str(&format!("channel={}\n", self.channel));
        out.push_str(&format!("auth={}\n", self.auth));
        out.push_str(&format!("quality={}\n", self.quality.as_str()));
        out.push_str(&format!("block_ads={}\n", if self.block_ads { 1 } else { 0 }));
        out.push_str(&format!("volume={:.0}\n", self.volume));
        out.push_str(&format!("muted={}\n", if self.muted { 1 } else { 0 }));
        out.push_str(&format!(
            "auto_update={}\n",
            if self.auto_update { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "animate_emotes={}\n",
            if self.animate_emotes { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "animate_messages={}\n",
            if self.animate_messages { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "chatterino={}\n",
            if self.chatterino { 1 } else { 0 }
        ));
        if !self.chatterino_path.trim().is_empty() {
            out.push_str(&format!(
                "chatterino_path={}\n",
                self.chatterino_path.trim()
            ));
        }
        out.push_str(&format!(
            "hide_tabs={}\n",
            if self.hide_tabs { 1 } else { 0 }
        ));
        for recent in &self.recents {
            out.push_str(&format!("recent={recent}\n"));
        }
        for channel in &self.multi {
            out.push_str(&format!("multi={channel}\n"));
        }
        for channel in &self.tabs {
            out.push_str(&format!("tabs={channel}\n"));
        }
        if let Some([x, y, width, height]) = self.window {
            out.push_str(&format!(
                "window={x:.0},{y:.0},{width:.0},{height:.0}\n"
            ));
        }

        let _ = fs::write(dir.join("config.conf"), out);
    }

    pub fn remember(&mut self, channel: &str) {
        self.recents.retain(|name| name != channel);
        self.recents.insert(0, channel.to_string());
        self.recents.truncate(12);
    }

    /// One channel off the recent list, for the row's own button.
    pub fn forget(&mut self, channel: &str) {
        self.recents.retain(|name| name != channel);
    }

    /// A channel joins the multi view's list, up to four and no repeats.
    pub fn remember_multi(&mut self, channel: &str) {
        if self.multi.len() >= 4 || self.multi.iter().any(|name| name == channel) {
            return;
        }
        self.multi.push(channel.to_string());
    }

    /// One channel off the multi view's list.
    pub fn forget_multi(&mut self, channel: &str) {
        self.multi.retain(|name| name != channel);
    }
}

/// `x,y,width,height` in points, as the window was left.
fn parse_window(value: &str) -> Option<[f32; 4]> {
    let mut parts = value.split(',');
    let mut next = || parts.next()?.trim().parse::<f32>().ok();
    let window = [next()?, next()?, next()?, next()?];
    if parts.next().is_some() {
        return None;
    }
    Some(window)
}
