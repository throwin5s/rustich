//! Watch time per channel.
//!
//! Stored as `channel=milliseconds` lines next to the settings, flushed every
//! few seconds, when the channel changes and on the way out, so closing the app
//! cannot lose more than a few seconds of it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub struct Stats {
    millis: HashMap<String, u64>,
    dirty: bool,
    last_save: Instant,
}

impl Stats {
    pub fn load() -> Stats {
        let mut stats = Stats {
            millis: HashMap::new(),
            dirty: false,
            last_save: Instant::now(),
        };

        let Some(path) = path() else { return stats };
        let Ok(text) = std::fs::read_to_string(path) else {
            return stats;
        };

        for line in text.lines() {
            let Some((channel, millis)) = line.rsplit_once('=') else {
                continue;
            };
            let Ok(millis) = millis.trim().parse::<u64>() else {
                continue;
            };
            if !channel.trim().is_empty() && millis > 0 {
                stats.millis.insert(channel.trim().to_string(), millis);
            }
        }

        stats
    }

    pub fn add(&mut self, channel: &str, millis: u64) {
        if millis == 0 || channel.is_empty() {
            return;
        }
        *self.millis.entry(channel.to_string()).or_default() += millis;
        self.dirty = true;
    }

    pub fn save_if_due(&mut self) {
        if self.dirty && self.last_save.elapsed() > Duration::from_secs(5) {
            self.save();
        }
    }

    pub fn save(&mut self) {
        let Some(path) = path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }

        let mut text = String::new();
        for (channel, millis) in &self.millis {
            text.push_str(&format!("{channel}={millis}\n"));
        }

        if std::fs::write(path, text).is_ok() {
            self.dirty = false;
            self.last_save = Instant::now();
        }
    }

    /// Channel and watched time, longest first.
    pub fn rows(&self) -> Vec<(String, u64)> {
        let mut rows: Vec<(String, u64)> = self
            .millis
            .iter()
            .map(|(channel, millis)| (channel.clone(), *millis))
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        rows
    }

    pub fn total_millis(&self) -> u64 {
        self.millis.values().sum()
    }

    pub fn clear(&mut self) {
        self.millis.clear();
        self.dirty = true;
        self.save();
    }
}

fn path() -> Option<PathBuf> {
    crate::config::directory().map(|dir| dir.join("stats.conf"))
}

pub fn format_duration(millis: u64) -> String {
    let seconds = millis / 1000;
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;

    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {:02}s", seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_duration(45_000), "45s");
        assert_eq!(format_duration(90_000), "1m 30s");
        assert_eq!(format_duration(3_600_000), "1h 00m");
        assert_eq!(format_duration(11_580_000), "3h 13m");
    }

    #[test]
    fn rows_are_longest_first() {
        let mut stats = Stats {
            millis: HashMap::new(),
            dirty: false,
            last_save: Instant::now(),
        };
        stats.millis.insert("b".into(), 2000);
        stats.millis.insert("a".into(), 1000);
        stats.millis.insert("c".into(), 3000);

        let rows = stats.rows();
        assert_eq!(rows[0].0, "c");
        assert_eq!(rows[1].0, "b");
        assert_eq!(rows[2].0, "a");
        assert_eq!(stats.total_millis(), 6000);
    }
}
