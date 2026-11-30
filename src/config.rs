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
    pub recents: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            channel: String::new(),
            auth: String::new(),
            quality: Quality::Best,
            block_ads: true,
            volume: 80.0,
            muted: false,
            auto_update: true,
            animate_emotes: true,
            animate_messages: true,
            recents: Vec::new(),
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
                "recent" if !value.is_empty() => {
                    let name = value.to_string();
                    if !config.recents.contains(&name) {
                        config.recents.push(name);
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
        for recent in &self.recents {
            out.push_str(&format!("recent={recent}\n"));
        }

        let _ = fs::write(dir.join("config.conf"), out);
    }

    pub fn remember(&mut self, channel: &str) {
        self.recents.retain(|name| name != channel);
        self.recents.insert(0, channel.to_string());
        self.recents.truncate(12);
    }
}
