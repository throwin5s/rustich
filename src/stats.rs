//! Watch time per channel, kept per hour and per day.
//!
//! `stats.conf` holds `2025-11-30T14 tarik=1234567` for the last two weeks of
//! hours and `2025-11-30 tarik=1234567` for days, both in milliseconds. A plain
//! `tarik=1234567` line from an older version counts as today. Hours are pruned
//! after two weeks because their day has them summed up already, so the file
//! grows by a few lines a day rather than a few thousand.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::clock;

const KEEP_HOUR_DAYS: i64 = 14;
const ALL_CHART_MONTHS: i64 = 120;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Day,
    Week,
    Month,
    Year,
    All,
}

impl Range {
    pub const ALL: [Range; 5] = [
        Range::Day,
        Range::Week,
        Range::Month,
        Range::Year,
        Range::All,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Range::Day => "Today",
            Range::Week => "Week",
            Range::Month => "Month",
            Range::Year => "Year",
            Range::All => "All",
        }
    }

    /// What one bar covers, for the scale line above the chart: the bars change
    /// from hours to days to months between the ranges, so the chart says which.
    pub fn unit(self) -> &'static str {
        match self {
            Range::Day => "per hour",
            Range::Week | Range::Month => "per day",
            Range::Year | Range::All => "per month",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Range::Day => "today, hour by hour",
            Range::Week => "the last seven days",
            Range::Month => "the last thirty days",
            Range::Year => "this month and the previous eleven",
            Range::All => "all watch time; chart shows up to ten years",
        }
    }
}

pub struct Stats {
    /// Hours since 1970-01-01 00:00, local.
    hours: BTreeMap<i64, HashMap<String, u64>>,
    /// Days since 1970-01-01, local.
    days: BTreeMap<i64, HashMap<String, u64>>,
    /// Watch time from the other devices, as last read from the sync file.
    /// It is never saved here: each device only saves its own time.
    remote_hours: BTreeMap<i64, HashMap<String, u64>>,
    remote_days: BTreeMap<i64, HashMap<String, u64>>,
    /// The current hour, refreshed now and then so the hot path stays cheap.
    clock: (i64, i64),
    clock_at: Instant,
    dirty: bool,
    save_at: Instant,
}

impl Stats {
    pub fn load() -> Stats {
        let (day, hour) = clock::now();
        let mut stats = Stats {
            hours: BTreeMap::new(),
            days: BTreeMap::new(),
            remote_hours: BTreeMap::new(),
            remote_days: BTreeMap::new(),
            clock: (day, hour),
            clock_at: Instant::now(),
            dirty: false,
            save_at: Instant::now(),
        };

        let Some(path) = path() else { return stats };
        let Ok(text) = std::fs::read_to_string(path) else {
            return stats;
        };

        let mut migrated = false;

        for line in text.lines() {
            let Some((key, millis)) = line.rsplit_once('=') else {
                continue;
            };
            let Ok(millis) = millis.trim().parse::<u64>() else {
                continue;
            };
            if millis == 0 {
                continue;
            }

            let key = key.trim();
            if key.is_empty() {
                continue;
            }

            let (stamp, channel) = match key.rsplit_once(' ') {
                Some((stamp, channel)) => (stamp, channel),
                None => {
                    migrated = true;
                    ("", key)
                }
            };
            if channel.is_empty() {
                continue;
            }

            if stamp.is_empty() {
                // An older file has no dates; count it as today rather than
                // throwing it away.
                *stats
                    .days
                    .entry(day)
                    .or_default()
                    .entry(channel.to_string())
                    .or_default() += millis;
                continue;
            }

            if let Some((day, hour)) = parse_hour(stamp) {
                *stats
                    .hours
                    .entry(day * 24 + hour)
                    .or_default()
                    .entry(channel.to_string())
                    .or_default() += millis;
            } else if let Some(day) = parse_day(stamp) {
                *stats
                    .days
                    .entry(day)
                    .or_default()
                    .entry(channel.to_string())
                    .or_default() += millis;
            }
        }

        stats.dirty = migrated;
        stats
    }

    pub fn add(&mut self, channel: &str, millis: u64) {
        if millis == 0 || channel.is_empty() {
            return;
        }

        if self.clock_at.elapsed() > Duration::from_secs(20) {
            self.clock = clock::now();
            self.clock_at = Instant::now();
        }
        let (day, hour) = self.clock;

        *self
            .hours
            .entry(day * 24 + hour)
            .or_default()
            .entry(channel.to_string())
            .or_default() += millis;
        *self
            .days
            .entry(day)
            .or_default()
            .entry(channel.to_string())
            .or_default() += millis;
        self.dirty = true;
    }

    pub fn save_if_due(&mut self) {
        if self.dirty && self.save_at.elapsed() > Duration::from_secs(5) {
            self.save();
        }
    }

    pub fn save(&mut self) {
        let Some(path) = path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }

        let (today, _) = clock::now();
        let keep_from = today - KEEP_HOUR_DAYS;
        self.hours
            .retain(|hour, _| hour.div_euclid(24) >= keep_from);

        let mut text = String::new();
        for (hour, channels) in &self.hours {
            let (day, hour_of_day) = (hour.div_euclid(24), hour.rem_euclid(24));
            for (channel, millis) in channels {
                text.push_str(&format!(
                    "{} {}={}\n",
                    clock::hour_key(day, hour_of_day),
                    channel,
                    millis
                ));
            }
        }
        for (day, channels) in &self.days {
            for (channel, millis) in channels {
                text.push_str(&format!(
                    "{} {}={}\n",
                    clock::day_key(*day),
                    channel,
                    millis
                ));
            }
        }

        if std::fs::write(path, text).is_ok() {
            self.dirty = false;
            self.save_at = Instant::now();
        }
    }

    /// This device's own watch time, keyed the way the sync file keeps it.
    pub fn export(&self) -> crate::sync::StatData {
        let mut data = crate::sync::StatData::default();
        for (hour, channels) in &self.hours {
            let (day, hour_of_day) = (hour.div_euclid(24), hour.rem_euclid(24));
            data.hours
                .insert(clock::hour_key(day, hour_of_day), clean_channels(channels));
        }
        for (day, channels) in &self.days {
            data.days
                .insert(clock::day_key(*day), clean_channels(channels));
        }
        data
    }

    /// Replaces the watch time of the other devices. Every figure shown is
    /// this device's own time plus these.
    pub fn set_remote(&mut self, blocks: &[crate::sync::StatData]) {
        self.remote_hours.clear();
        self.remote_days.clear();
        for block in blocks {
            for (stamp, channels) in &block.hours {
                if let Some((day, hour)) = parse_hour(stamp) {
                    let row = self.remote_hours.entry(day * 24 + hour).or_default();
                    for (channel, millis) in channels {
                        *row.entry(channel.clone()).or_default() += millis;
                    }
                }
            }
            for (stamp, channels) in &block.days {
                if let Some(day) = parse_day(stamp) {
                    let row = self.remote_days.entry(day).or_default();
                    for (channel, millis) in channels {
                        *row.entry(channel.clone()).or_default() += millis;
                    }
                }
            }
        }
    }

    /// Millis watched in the range, every channel together.
    pub fn total(&self, range: Range) -> u64 {
        self.totals(range).values().sum()
    }

    /// Channel and watched time in the range, longest first.
    pub fn rows(&self, range: Range) -> Vec<(String, u64)> {
        let mut rows: Vec<(String, u64)> = self.totals(range).into_iter().collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        rows
    }

    /// The bars: one per hour for today, per day for a week or a month, per
    /// month for a year or for everything.
    pub fn buckets(&self, range: Range) -> Vec<(String, u64)> {
        let (today, hour) = clock::now();

        match range {
            Range::Day => (0..=hour)
                .map(|hour_of_day| {
                    let value = self.hour_sum(today * 24 + hour_of_day);
                    (format!("{hour_of_day:02}"), value)
                })
                .collect(),

            Range::Week | Range::Month => {
                let span = if range == Range::Week { 7 } else { 30 };
                (0..span)
                    .rev()
                    .map(|back| {
                        let day = today - back;
                        let value = self.day_sum(day);
                        let label = if range == Range::Week {
                            clock::label_weekday(day)
                        } else {
                            clock::label_day(day)
                        };
                        (label, value)
                    })
                    .collect()
            }

            Range::Year | Range::All => {
                let last = month_key(today);
                let first = if range == Range::Year {
                    last - 11
                } else {
                    let earliest = [&self.days, &self.remote_days]
                        .iter()
                        .filter_map(|map| map.range(..=today).next().map(|(&day, _)| day))
                        .min();
                    let Some(earliest) = earliest else {
                        return Vec::new();
                    };
                    month_key(earliest).max(last - ALL_CHART_MONTHS + 1)
                };

                let mut months = vec![0; (last - first + 1) as usize];
                for map in [&self.days, &self.remote_days] {
                    for (&day, channels) in map.range(month_start(first)..=today) {
                        months[(month_key(day) - first) as usize] +=
                            channels.values().sum::<u64>();
                    }
                }

                let with_year = months.len() > 12;
                (first..=last)
                    .zip(months)
                    .map(|(key, value)| {
                        let (year, month) = month_parts(key);
                        (clock::label_month(year, month, with_year), value)
                    })
                    .collect()
            }
        }
    }

    pub fn clear(&mut self) {
        self.hours.clear();
        self.days.clear();
        self.dirty = true;
        self.save();
    }

    fn hour_sum(&self, hour: i64) -> u64 {
        [&self.hours, &self.remote_hours]
            .iter()
            .filter_map(|map| map.get(&hour))
            .flat_map(|channels| channels.values())
            .sum()
    }

    fn day_sum(&self, day: i64) -> u64 {
        [&self.days, &self.remote_days]
            .iter()
            .filter_map(|map| map.get(&day))
            .flat_map(|channels| channels.values())
            .sum()
    }

    fn totals(&self, range: Range) -> HashMap<String, u64> {
        let mut totals: HashMap<String, u64> = HashMap::new();

        if range == Range::Day {
            let (today, _) = clock::now();
            for map in [&self.hours, &self.remote_hours] {
                for (_, channels) in map.range(today * 24..=today * 24 + 23) {
                    for (channel, millis) in channels {
                        *totals.entry(channel.clone()).or_default() += millis;
                    }
                }
            }
            return totals;
        }

        let (today, _) = clock::now();
        let from = match range {
            Range::Week => today - 6,
            Range::Month => today - 29,
            Range::Year => month_start(month_key(today) - 11),
            _ => i64::MIN,
        };

        for map in [&self.days, &self.remote_days] {
            for (_, channels) in map.range(from..=today) {
                for (channel, millis) in channels {
                    *totals.entry(channel.clone()).or_default() += millis;
                }
            }
        }

        totals
    }
}

fn clean_channels(channels: &HashMap<String, u64>) -> BTreeMap<String, u64> {
    channels
        .iter()
        .filter(|(channel, millis)| **millis > 0 && !channel.is_empty())
        .map(|(channel, millis)| (channel.clone(), *millis))
        .collect()
}

fn month_key(day: i64) -> i64 {
    let (year, month, _) = clock::civil_from_days(day);
    year * 12 + month - 1
}

fn month_parts(key: i64) -> (i64, i64) {
    (key.div_euclid(12), key.rem_euclid(12) + 1)
}

fn month_start(key: i64) -> i64 {
    let (year, month) = month_parts(key);
    clock::days_from_civil(year, month, 1)
}

fn parse_day(text: &str) -> Option<i64> {
    let mut parts = text.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    Some(clock::days_from_civil(year, month, day))
}

fn parse_hour(text: &str) -> Option<(i64, i64)> {
    let (date, hour) = text.split_once('T')?;
    Some((parse_day(date)?, hour.parse().ok()?))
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

    fn stats_with(entries: &[(i64, &str, u64)]) -> Stats {
        let mut stats = Stats {
            hours: BTreeMap::new(),
            days: BTreeMap::new(),
            remote_hours: BTreeMap::new(),
            remote_days: BTreeMap::new(),
            clock: clock::now(),
            clock_at: Instant::now(),
            dirty: false,
            save_at: Instant::now(),
        };

        for (day, channel, millis) in entries {
            for hour in 0..24 {
                *stats
                    .hours
                    .entry(day * 24 + hour)
                    .or_default()
                    .entry(channel.to_string())
                    .or_default() += millis / 24;
            }
            *stats
                .days
                .entry(*day)
                .or_default()
                .entry(channel.to_string())
                .or_default() += millis;
        }

        stats
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_duration(45_000), "45s");
        assert_eq!(format_duration(90_000), "1m 30s");
        assert_eq!(format_duration(3_600_000), "1h 00m");
        assert_eq!(format_duration(11_580_000), "3h 13m");
    }

    #[test]
    fn ranges_drop_old_days() {
        let today = clock::now().0;
        let stats = stats_with(&[
            (today, "today", 3_600_000),
            (today - 3, "three days ago", 1_800_000),
            (today - 40, "forty days ago", 900_000),
        ]);

        assert_eq!(stats.rows(Range::Week).len(), 2);
        assert_eq!(stats.rows(Range::Month).len(), 2);
        assert_eq!(stats.rows(Range::Year).len(), 3);
        assert_eq!(stats.rows(Range::All).len(), 3);

        // The week holds the newest first.
        let week = stats.rows(Range::Week);
        assert_eq!(week[0].0, "today");
        assert_eq!(week[1].0, "three days ago");
        assert_eq!(stats.total(Range::Week), 5_400_000);

        // A year of it is the bar chart's twelve months.
        assert_eq!(stats.buckets(Range::Year).len(), 12);
        assert!(stats.buckets(Range::Week).len() == 7);
        assert!(stats.buckets(Range::Month).len() == 30);
        assert!(!stats.buckets(Range::Day).is_empty());
    }

    #[test]
    fn month_charts_preserve_gaps_and_bound_history() {
        let today = clock::now().0;
        let current = month_key(today);
        let stats = stats_with(&[(today, "a", 10), (month_start(current - 2), "a", 20)]);
        let all: Vec<_> = stats
            .buckets(Range::All)
            .into_iter()
            .map(|(_, value)| value)
            .collect();
        assert_eq!(all, [20, 0, 10]);
        assert_eq!(stats.total(Range::Year), 30);

        let old = month_start(current - ALL_CHART_MONTHS);
        let stats = stats_with(&[(today, "a", 10), (old, "a", 20)]);
        assert_eq!(stats.buckets(Range::All).len(), ALL_CHART_MONTHS as usize);
        assert_eq!(stats.total(Range::All), 30);
        assert_eq!(stats.total(Range::Year), 10);
    }

    #[test]
    fn dates_round_trip() {
        for day in [0, 10_000, 20_000, -5] {
            let (year, month, date) = clock::civil_from_days(day);
            assert_eq!(clock::days_from_civil(year, month, date), day);
        }
        assert_eq!(clock::day_key(0), "1970-01-01");
        assert_eq!(clock::weekday(0), 3); // a Thursday
    }
}
