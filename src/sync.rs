//! Cross-device sync. The merge rules live here; `sync::Worker` moves the
//! document through a shared folder and `crate::wifi` moves it over the local
//! network.
//!
//! The document holds:
//!
//! - settings, each with the time it was last changed, so the newest change
//!   wins;
//! - favorites, with a tombstone for each one removed;
//! - recent channels, newest first, with tombstones for the ones removed with
//!   "Remove" or "Clear history";
//! - watch time per device, because watch time adds up instead of replacing:
//!   each device publishes its own totals and every device shows the sum.
//!
//! The document holds no Twitch token, no window size and no device-only
//! setting.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Map, Value};

pub const FILE_NAME: &str = "rustich-sync.json";
/// How often a device publishes its watch time and asks for changes.
pub const INTERVAL: Duration = Duration::from_secs(20);
const MAX_RECENTS: usize = 12;

/// Watch time keyed the way `stats.conf` keeps it, as text.
#[derive(Clone, Default, PartialEq)]
pub struct StatData {
    pub hours: BTreeMap<String, BTreeMap<String, u64>>,
    pub days: BTreeMap<String, BTreeMap<String, u64>>,
}

/// What one device knows at the moment it asks for a sync.
#[derive(Clone, Default, PartialEq)]
pub struct Snapshot {
    pub settings: Vec<(String, String)>,
    pub favorites: Vec<String>,
    pub recents: Vec<String>,
    /// Channels the user removed from recents since the last sync.
    pub forgotten: Vec<String>,
    pub stats: StatData,
}

/// What the device should show after a sync.
#[derive(Clone, Default)]
pub struct Outcome {
    pub settings: Vec<(String, String)>,
    pub favorites: Vec<String>,
    pub recents: Vec<String>,
    /// The other devices' watch time; this device's own is already in `Stats`.
    pub remote_stats: Vec<StatData>,
}

/// A document with nothing in it yet.
pub fn empty_doc() -> Value {
    json!({ "version": 1 })
}

/// The background thread that reads and writes the folder sync file, so a
/// slow folder never stalls the window.
pub struct Worker {
    requests: mpsc::Sender<Snapshot>,
    results: mpsc::Receiver<Result<Outcome, String>>,
}

impl Worker {
    pub fn start(folder: PathBuf, device: String) -> Worker {
        let (requests, request_rx) = mpsc::channel::<Snapshot>();
        let (result_tx, results) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("rustich-sync".into())
            .spawn(move || {
                let mut previous: Option<Snapshot> = None;
                while let Ok(local) = request_rx.recv() {
                    let result = sync_once(&folder, &device, &mut previous, &local);
                    if result_tx.send(result).is_err() {
                        break;
                    }
                }
            });
        Worker { requests, results }
    }

    pub fn send(&self, snapshot: Snapshot) -> bool {
        self.requests.send(snapshot).is_ok()
    }

    /// `None` while the worker is busy, `Err(())` when it is gone.
    #[allow(clippy::result_unit_err)]
    pub fn poll(&self) -> Result<Option<Result<Outcome, String>>, ()> {
        match self.results.try_recv() {
            Ok(result) => Ok(Some(result)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(()),
        }
    }
}

/// One folder sync: read the folder, merge this device's changes into the
/// file, write it back when it changed, and say what this device should show.
pub fn sync_once(
    folder: &Path,
    device: &str,
    previous: &mut Option<Snapshot>,
    local: &Snapshot,
) -> Result<Outcome, String> {
    if folder.as_os_str().is_empty() {
        return Err("Set a sync folder first.".into());
    }
    if !folder.is_dir() {
        return Err("The sync folder does not exist. Check the path in Settings.".into());
    }
    let path = folder.join(FILE_NAME);
    let original = match fs::read_to_string(&path) {
        Ok(text) => {
            let value: Value = serde_json::from_str(&text).map_err(|_| UNREADABLE.to_string())?;
            if !value.is_object() {
                return Err(UNREADABLE.into());
            }
            value
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(_) => return Err("The sync file could not be read.".into()),
    };
    let mut doc = if original.is_object() {
        original.clone()
    } else {
        empty_doc()
    };
    merge_local(&mut doc, device, previous, local, unix_millis());
    if original != doc {
        let text = serde_json::to_string_pretty(&doc)
            .map_err(|_| "The sync file could not be written.".to_string())?;
        write_atomic(&path, &text)?;
    }
    Ok(outcome_from_doc(&doc, device, local))
}

/// Merges this device's changes since the previous snapshot into `doc`, then
/// remembers the merged state as the new starting point. Returns whether the
/// document changed.
pub fn merge_local(
    doc: &mut Value,
    device: &str,
    previous: &mut Option<Snapshot>,
    local: &Snapshot,
    now: u64,
) -> bool {
    let mut changed = false;

    {
        let settings = object(doc, "settings");
        for (key, value) in &local.settings {
            let before = previous.as_ref().and_then(|snapshot| {
                snapshot
                    .settings
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.as_str())
            });
            let stored = settings
                .get(key)
                .and_then(|entry| entry.get("v"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            match stored {
                None => {
                    changed |= put(settings, key.clone(), json!({ "v": value, "at": now }));
                }
                Some(stored) => {
                    // A change made on this device since the last sync wins.
                    // On the first sync the document's value wins, so a new
                    // device cannot overwrite what the others already share.
                    if before.is_some_and(|before| before != value.as_str()) && stored != *value {
                        changed |= put(settings, key.clone(), json!({ "v": value, "at": now }));
                    }
                }
            }
        }
    }

    {
        let favorites = object(doc, "favorites");
        // Favorites keep the order they were added in, oldest first, so a new
        // one goes after the ones already there.
        for (index, name) in local.favorites.iter().enumerate() {
            let known = previous
                .as_ref()
                .is_some_and(|snapshot| snapshot.favorites.contains(name));
            if !known {
                changed |= put(
                    favorites,
                    name.clone(),
                    json!({ "on": true, "at": now + index as u64 }),
                );
            }
        }
        if let Some(before) = previous.as_ref() {
            for name in &before.favorites {
                if !local.favorites.contains(name) {
                    let count = local.favorites.len() as u64;
                    changed |= put(
                        favorites,
                        name.clone(),
                        json!({ "on": false, "at": now + count + 1 }),
                    );
                }
            }
        }
    }

    {
        let recents = object(doc, "recents");
        let count = local.recents.len() as u64;
        for name in &local.forgotten {
            changed |= put(recents, name.clone(), json!({ "at": now, "removed": true }));
        }
        match previous.as_ref() {
            None => {
                // The first sync takes the document's list, except for a
                // channel this device still has and the document forgot.
                for (index, name) in local.recents.iter().enumerate() {
                    let removed = recents
                        .get(name)
                        .and_then(|entry| entry.get("removed"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    if !recents.contains_key(name) || removed {
                        changed |= put(
                            recents,
                            name.clone(),
                            json!({ "at": now + (count - index as u64), "removed": false }),
                        );
                    }
                }
            }
            Some(before) => {
                // Any change to this device's list — a channel watched,
                // removed or forgotten — writes this device's order with fresh
                // times, so the list that changed last is the order every
                // device sees. A device whose list did not change keeps the
                // document's times, so its sync does not reorder anything.
                if before.recents != local.recents {
                    for (index, name) in local.recents.iter().enumerate() {
                        changed |= put(
                            recents,
                            name.clone(),
                            json!({ "at": now + (count - index as u64), "removed": false }),
                        );
                    }
                }
            }
        }
    }

    {
        let devices = object(doc, "devices");
        let stats_changed = previous
            .as_ref()
            .is_none_or(|before| before.stats != local.stats);
        let worth_writing = previous.is_some()
            || !local.stats.hours.is_empty()
            || !local.stats.days.is_empty();
        if stats_changed && worth_writing {
            changed |= put(
                devices,
                device.to_owned(),
                json!({
                    "at": now,
                    "hours": stats_to_json(&local.stats.hours),
                    "days": stats_to_json(&local.stats.days),
                }),
            );
        }
    }

    *previous = Some(settled_snapshot(doc, device, local));
    changed
}

/// Merges another device's whole document into `doc`: for every key the newer
/// entry wins, ties keep this device's entry. Returns whether `doc` changed.
pub fn merge_remote(doc: &mut Value, remote: &Value) -> bool {
    if !remote.is_object() {
        return false;
    }
    let mut changed = false;
    for section in ["settings", "favorites", "recents", "peers", "devices"] {
        let Some(remote_entries) = remote.get(section).and_then(Value::as_object) else {
            continue;
        };
        let local_entries = object(doc, section);
        for (key, entry) in remote_entries {
            if !entry.is_object() {
                continue;
            }
            let remote_at = entry.get("at").and_then(Value::as_u64).unwrap_or(0);
            let local_at = local_entries
                .get(key)
                .and_then(|old| old.get("at"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if !local_entries.contains_key(key) || remote_at > local_at {
                changed |= put(local_entries, key.clone(), entry.clone());
            }
        }
    }
    changed
}

/// What this device should show for `doc`, given what it knows locally.
pub fn outcome_from_doc(doc: &Value, device: &str, local: &Snapshot) -> Outcome {
    let settings = local
        .settings
        .iter()
        .map(|(key, value)| {
            let merged = doc
                .get("settings")
                .and_then(|settings| settings.get(key))
                .and_then(|entry| entry.get("v"))
                .and_then(Value::as_str)
                .unwrap_or(value);
            (key.clone(), merged.to_owned())
        })
        .collect();

    let favorites = entries(doc, "favorites")
        .filter(|(_, entry)| entry.get("on").and_then(Value::as_bool) == Some(true))
        .map(|(name, entry)| (timestamp(entry), name.to_owned()))
        .collect::<Vec<_>>();
    let mut favorites = favorites;
    favorites.sort();
    let favorites = favorites.into_iter().map(|(_, name)| name).collect();

    let mut recents = entries(doc, "recents")
        .filter(|(_, entry)| entry.get("removed").and_then(Value::as_bool) != Some(true))
        .map(|(name, entry)| (timestamp(entry), name.to_owned()))
        .collect::<Vec<_>>();
    recents.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    recents.truncate(MAX_RECENTS);
    let recents = recents.into_iter().map(|(_, name)| name).collect();

    let remote_stats = entries(doc, "devices")
        .filter(|(id, _)| *id != device)
        .map(|(_, block)| StatData {
            hours: stats_from_json(block.get("hours")),
            days: stats_from_json(block.get("days")),
        })
        .collect();

    Outcome {
        settings,
        favorites,
        recents,
        remote_stats,
    }
}

/// What this device's previous snapshot is after merging into `doc`.
fn settled_snapshot(doc: &Value, device: &str, local: &Snapshot) -> Snapshot {
    let outcome = outcome_from_doc(doc, device, local);
    Snapshot {
        settings: outcome.settings,
        favorites: outcome.favorites,
        recents: outcome.recents,
        forgotten: Vec::new(),
        stats: local.stats.clone(),
    }
}

fn entries<'a>(
    doc: &'a Value,
    section: &str,
) -> impl Iterator<Item = (&'a String, &'a Value)> + 'a {
    doc.get(section)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

fn timestamp(entry: &Value) -> u64 {
    entry.get("at").and_then(Value::as_u64).unwrap_or(0)
}

/// Records a device that paired with this one, for the Settings list.
pub fn add_peer(doc: &mut Value, device: &str, name: &str, now: u64) -> bool {
    let peers = object(doc, "peers");
    put(peers, device.to_owned(), json!({ "name": name, "at": now }))
}

/// Names in the document's `peers` section, sorted by name.
pub fn peer_names(doc: &Value) -> Vec<String> {
    let mut names: Vec<String> = entries(doc, "peers")
        .map(|(_, entry)| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or("Device")
                .to_owned()
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

const UNREADABLE: &str = "The sync file could not be read, so it was left as it was.";

/// Inserts an entry; returns whether it differed from what was there.
fn put(map: &mut Map<String, Value>, key: String, value: Value) -> bool {
    if map.get(&key) == Some(&value) {
        return false;
    }
    map.insert(key, value);
    true
}

fn object<'a>(doc: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    let root = doc.as_object_mut().expect("the sync file is an object");
    if !root.get(key).is_some_and(Value::is_object) {
        root.insert(key.to_owned(), json!({}));
    }
    root.get_mut(key)
        .and_then(Value::as_object_mut)
        .expect("just made an object")
}

fn stats_to_json(map: &BTreeMap<String, BTreeMap<String, u64>>) -> Value {
    let mut out = Map::new();
    for (stamp, channels) in map {
        let mut row = Map::new();
        for (channel, millis) in channels {
            if *millis > 0 && !channel.is_empty() {
                row.insert(channel.clone(), json!(millis));
            }
        }
        if !row.is_empty() {
            out.insert(stamp.clone(), Value::Object(row));
        }
    }
    Value::Object(out)
}

fn stats_from_json(value: Option<&Value>) -> BTreeMap<String, BTreeMap<String, u64>> {
    let mut out = BTreeMap::new();
    let Some(map) = value.and_then(Value::as_object) else {
        return out;
    };
    for (stamp, channels) in map {
        let mut row = BTreeMap::new();
        if let Some(channels) = channels.as_object() {
            for (channel, millis) in channels {
                if let Some(millis) = millis.as_u64() {
                    if millis > 0 && !channel.is_empty() && channel.len() <= 64 {
                        row.insert(channel.clone(), millis);
                    }
                }
            }
        }
        if !row.is_empty() {
            out.insert(stamp.clone(), row);
        }
    }
    out
}

static WRITES: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let Some(dir) = path.parent() else {
        return Err("The sync folder does not exist.".into());
    };
    let temp = dir.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|name| name.to_str()).unwrap_or("sync"),
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    };
    if write().is_ok() {
        Ok(())
    } else {
        let _ = fs::remove_file(&temp);
        Err("The sync file could not be written. Check that the folder is writable.".into())
    }
}

pub fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// An id for a sync document or a device. It is not a secret.
pub fn new_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(1);
    let mut state = nanos ^ ((std::process::id() as u64) << 32) ^ (&nanos as *const u64 as u64);
    if state == 0 {
        state = 0x9e37_79b9_7f4a_7c15;
    }
    let mut id = String::new();
    for _ in 0..2 {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        id.push_str(&format!("{z:016x}"));
    }
    id
}

/// A random-looking id for this device in the sync document.
pub fn new_device_id() -> String {
    new_id()
}

/// `~/OneDrive` becomes the real path; anything else is taken as written.
pub fn expand_folder(text: &str) -> PathBuf {
    let text = text.trim().trim_matches('"');
    if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let rest = text[1..].trim_start_matches(['/', '\\']);
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustich-sync-{}-{}-{name}",
            std::process::id(),
            WRITES.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn snapshot(settings: &[(&str, &str)], favorites: &[&str], recents: &[&str]) -> Snapshot {
        Snapshot {
            settings: settings
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            favorites: favorites.iter().map(|name| name.to_string()).collect(),
            recents: recents.iter().map(|name| name.to_string()).collect(),
            forgotten: Vec::new(),
            stats: StatData::default(),
        }
    }

    fn value<'a>(outcome: &'a Outcome, key: &str) -> &'a str {
        outcome
            .settings
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
            .unwrap()
    }

    #[test]
    fn newest_setting_change_wins_and_a_new_device_does_not_overwrite() {
        let dir = folder("settings");
        let mut a_prev = None;
        let mut b_prev = None;

        let a = snapshot(&[("quality", "720"), ("volume", "80")], &[], &[]);
        let first = sync_once(&dir, "a", &mut a_prev, &a).unwrap();
        assert_eq!(value(&first, "quality"), "720");

        // A fresh device brings its defaults; the file wins on the first sync.
        let b = snapshot(&[("quality", "auto"), ("volume", "50")], &[], &[]);
        let joined = sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        assert_eq!(value(&joined, "quality"), "720");
        assert_eq!(value(&joined, "volume"), "80");

        // B changes the volume after applying the file; that change travels to A.
        let b = snapshot(&[("quality", "720"), ("volume", "50")], &[], &[]);
        sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        let seen = sync_once(&dir, "a", &mut a_prev, &a).unwrap();
        assert_eq!(value(&seen, "volume"), "50");
        assert_eq!(value(&seen, "quality"), "720");

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn favorites_and_recents_merge_with_tombstones() {
        let dir = folder("lists");
        let mut a_prev = None;
        let mut b_prev = None;

        let a = snapshot(&[], &["alpha"], &["one", "two"]);
        let first = sync_once(&dir, "a", &mut a_prev, &a).unwrap();
        assert_eq!(first.favorites, ["alpha"]);
        assert_eq!(first.recents, ["one", "two"]);

        // A device with nothing yet still gets the file's favorites.
        let b = snapshot(&[], &[], &[]);
        let joined = sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        assert_eq!(joined.favorites, ["alpha"]);
        assert_eq!(joined.recents, ["one", "two"]);

        // B watches a channel and saves a favorite.
        let b = snapshot(&[], &["alpha", "beta"], &["three", "one", "two"]);
        sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        let a = snapshot(&[], &["alpha"], &["one", "two"]);
        let seen = sync_once(&dir, "a", &mut a_prev, &a).unwrap();
        assert_eq!(seen.favorites, ["alpha", "beta"]);
        assert_eq!(seen.recents, ["three", "one", "two"]);

        // A removes a favorite and forgets one recent.
        let mut a = snapshot(&[], &["beta"], &["three", "two"]);
        a.forgotten = vec!["one".into()];
        let after = sync_once(&dir, "a", &mut a_prev, &a).unwrap();
        assert_eq!(after.favorites, ["beta"]);
        assert_eq!(after.recents, ["three", "two"]);

        // B still has the old list locally; the tombstones win.
        let b = snapshot(&[], &["alpha", "beta"], &["three", "one", "two"]);
        let seen = sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        assert_eq!(seen.favorites, ["beta"]);
        assert_eq!(seen.recents, ["three", "two"]);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn favorites_keep_the_order_they_were_added_in() {
        let dir = folder("favorite-order");
        let mut a_prev = None;
        let mut b_prev = None;

        let a = snapshot(&[], &["zeta", "alpha"], &[]);
        let first = sync_once(&dir, "a", &mut a_prev, &a).unwrap();
        assert_eq!(first.favorites, ["zeta", "alpha"]);

        let b = snapshot(&[], &[], &[]);
        let joined = sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        assert_eq!(joined.favorites, ["zeta", "alpha"]);

        let b = snapshot(&[], &["zeta", "alpha", "mid"], &[]);
        let added = sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        assert_eq!(added.favorites, ["zeta", "alpha", "mid"]);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn watch_time_adds_up_without_counting_twice() {
        let dir = folder("stats");
        let mut a_prev = None;
        let mut b_prev = None;

        let mut a = snapshot(&[], &[], &[]);
        a.stats
            .days
            .insert("2026-12-20".into(), [("tarik".to_string(), 1000)].into());
        a.stats
            .hours
            .insert("2026-12-20T14".into(), [("tarik".to_string(), 1000)].into());
        sync_once(&dir, "a", &mut a_prev, &a).unwrap();

        let mut b = snapshot(&[], &[], &[]);
        b.stats
            .days
            .insert("2026-12-20".into(), [("tarik".to_string(), 500)].into());
        let seen = sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        assert_eq!(seen.remote_stats.len(), 1);
        assert_eq!(seen.remote_stats[0].days["2026-12-20"]["tarik"], 1000);

        // B syncing again without new watch time does not double anything.
        let seen = sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        assert_eq!(seen.remote_stats[0].days["2026-12-20"]["tarik"], 1000);

        // B watches more: its own block is replaced, not added to.
        b.stats
            .days
            .get_mut("2026-12-20")
            .unwrap()
            .insert("tarik".into(), 700);
        sync_once(&dir, "b", &mut b_prev, &b).unwrap();
        let seen = sync_once(&dir, "a", &mut a_prev, &a).unwrap();
        assert_eq!(seen.remote_stats.len(), 1);
        assert_eq!(seen.remote_stats[0].days["2026-12-20"]["tarik"], 700);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_file_is_left_alone() {
        let dir = folder("broken");
        fs::write(dir.join(FILE_NAME), "{not json").unwrap();
        let mut prev = None;
        let local = snapshot(&[("quality", "720")], &[], &[]);
        assert!(sync_once(&dir, "a", &mut prev, &local).is_err());
        assert_eq!(
            fs::read_to_string(dir.join(FILE_NAME)).unwrap(),
            "{not json"
        );

        let missing = folder("missing").join("nope");
        assert!(sync_once(&missing, "a", &mut None, &local).is_err());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_documents_merge_by_newest_entry() {
        let mut a = empty_doc();
        let mut b = empty_doc();
        let mut a_prev = None;
        let mut b_prev = None;
        merge_local(
            &mut a,
            "a",
            &mut a_prev,
            &snapshot(&[("volume", "80")], &["one"], &["x"]),
            1000,
        );
        merge_local(
            &mut b,
            "b",
            &mut b_prev,
            &snapshot(&[("volume", "40")], &["two"], &["y"]),
            2000,
        );
        let mut a_copy = a.clone();
        let mut b_copy = b.clone();
        merge_remote(&mut a_copy, &b);
        merge_remote(&mut b_copy, &a);
        assert_eq!(a_copy, b_copy);
        let merged = outcome_from_doc(&a_copy, "a", &snapshot(&[("volume", "80")], &[], &[]));
        assert_eq!(value(&merged, "volume"), "40");
        assert_eq!(merged.favorites, ["one", "two"]);
        assert_eq!(merged.recents, ["y", "x"]);
    }
}
