//! Settings that survive a restart. The Twitch token goes in the OS credential store.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::toast::Position;
use crate::twitch::Quality;

pub struct Config {
    pub channel: String,
    pub auth: String,
    auth_baseline: String,
    legacy_auth: String,
    keep_legacy_auth: bool,
    auth_storage_notice: Option<&'static str>,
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
    pub browser_chat: bool,
    /// Where Chatterino's executable is, when it is not where it installs
    /// itself: its Windows installer puts nothing on the `PATH`.
    pub chatterino_path: String,
    /// Whether the tab strip slides away when the pointer leaves it. A strip of
    /// channel names never changes, and a picture that never changes is what
    /// burns into a screen.
    pub hide_tabs: bool,
    pub recents: Vec<String>,
    pub favorites: Vec<String>,
    /// Whether a channel going live shows a toast.
    pub live_alerts: bool,
    /// Whether that toast plays a sound.
    pub live_sound: bool,
    /// Where the toast appears over the window.
    pub toast_position: Position,
    /// Whether the debug menu stays in the tab strip while a tab is watching.
    pub debug_menu: bool,
    pub twitch_client_id: String,
    /// The channels a multi view opens, in the order they were picked.
    pub multi: Vec<String>,
    /// The channel tabs that come back next time.
    pub tabs: Vec<String>,
    /// Where the window was left: `x, y, width, height` in points.
    pub window: Option<[f32; 4]>,
    /// Cross-device sync: whether it is on, the folder a cloud drive shares,
    /// and this device's id in the sync file.
    pub sync_enabled: bool,
    pub sync_folder: String,
    /// Local Wi-Fi sync with a paired device (see `crate::wifi`).
    pub sync_wifi: bool,
    pub device_id: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            channel: String::new(),
            auth: String::new(),
            auth_baseline: String::new(),
            legacy_auth: String::new(),
            keep_legacy_auth: false,
            auth_storage_notice: None,
            quality: Quality::Auto,
            block_ads: true,
            volume: 80.0,
            muted: false,
            auto_update: true,
            animate_emotes: true,
            animate_messages: true,
            chatterino: false,
            browser_chat: false,
            chatterino_path: String::new(),
            hide_tabs: true,
            recents: Vec::new(),
            favorites: Vec::new(),
            live_alerts: true,
            live_sound: true,
            toast_position: Position::TopRight,
            debug_menu: false,
            twitch_client_id: String::new(),
            multi: Vec::new(),
            tabs: Vec::new(),
            window: None,
            sync_enabled: false,
            sync_folder: String::new(),
            sync_wifi: false,
            device_id: String::new(),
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

    #[cfg(target_os = "ios")]
    {
        // The app's own sandbox: HOME is the container, Documents is its
        // user-visible folder (so Files and device backups see it).
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Documents").join("Rustich"))
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(|dir| PathBuf::from(dir).join("rustich"))
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".config").join("rustich"))
            })
    }
}

impl Config {
    pub fn load() -> Config {
        let path = directory().map(|dir| dir.join("config.conf"));
        Self::load_from(path.as_deref(), credentials::read, credentials::write)
    }

    pub fn load_window() -> Option<[f32; 4]> {
        let text = fs::read_to_string(directory()?.join("config.conf")).ok()?;
        Self::parse(&text).window
    }

    pub fn auth_storage_notice(&self) -> Option<&'static str> {
        self.auth_storage_notice
    }

    fn load_from(
        path: Option<&Path>,
        read: impl FnOnce() -> Result<Option<String>, ()>,
        write: impl FnOnce(&str) -> Result<(), ()>,
    ) -> Config {
        let text = path
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default();
        let mut config = Self::parse(&text);
        if config.device_id.is_empty() {
            config.device_id = crate::sync::new_device_id();
        }
        let in_plaintext = text.lines().any(is_auth_line);
        config.keep_legacy_auth = !config.legacy_auth.is_empty();
        config.auth = config.legacy_auth.clone();
        let mut legacy_notice = LEGACY_NOTICE;
        match read() {
            Ok(Some(token)) => {
                if !token.is_empty() && config.keep_legacy_auth && token != config.legacy_auth {
                    legacy_notice = "The credential store has a different token. Rustich kept the old token in the settings file.";
                } else {
                    config.keep_legacy_auth = false;
                }
                config.auth = token;
            }
            Ok(None) if config.keep_legacy_auth => {
                if write(&config.auth).is_ok() {
                    config.keep_legacy_auth = false;
                }
            }
            Ok(None) => {}
            Err(()) if !config.keep_legacy_auth => {
                config.auth_storage_notice = Some(credentials::READ_NOTICE);
            }
            Err(()) => {}
        }

        if config.keep_legacy_auth {
            config.auth_storage_notice = Some(legacy_notice);
        } else if in_plaintext {
            let mut clean = String::new();
            for line in text
                .split_inclusive('\n')
                .filter(|line| !is_auth_line(line))
            {
                clean.push_str(line);
            }
            if let Some(path) = path {
                if replace_config(path, &clean).is_err() && !config.legacy_auth.is_empty() {
                    config.auth_storage_notice = Some(CLEANUP_NOTICE);
                } else {
                    config.legacy_auth.clear();
                }
            }
        }
        config.auth_baseline = config.auth.clone();
        config
    }

    fn parse(text: &str) -> Config {
        let mut config = Config::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "channel" => config.channel = value.to_string(),
                "auth" => config.legacy_auth = value.to_string(),
                "quality" => config.quality = Quality::parse(value),
                "block_ads" => config.block_ads = value == "1",
                "volume" => {
                    config.volume = value
                        .parse::<f32>()
                        .ok()
                        .filter(|volume| volume.is_finite())
                        .map(|volume| volume.clamp(0.0, 100.0))
                        .unwrap_or(80.0);
                }
                "muted" => config.muted = value == "1",
                "auto_update" => config.auto_update = value == "1",
                "animate_emotes" => config.animate_emotes = value == "1",
                "animate_messages" => config.animate_messages = value == "1",
                "browser_chat" => config.browser_chat = value == "1",
                "chatterino" => config.chatterino = value == "1",
                "chatterino_path" => config.chatterino_path = value.to_string(),
                "hide_tabs" => config.hide_tabs = value == "1",
                "recent" if !value.is_empty() => {
                    let name = value.to_string();
                    if !config.recents.contains(&name) {
                        config.recents.push(name);
                    }
                }
                "twitch_client_id" if value.bytes().all(|b| b.is_ascii_alphanumeric()) => {
                    config.twitch_client_id = value.to_owned();
                }
                "live_alerts" => config.live_alerts = value == "1",
                "live_sound" => config.live_sound = value == "1",
                "toast_position" => config.toast_position = Position::parse(value),
                "debug_menu" => config.debug_menu = value == "1",
                "favorite" => {
                    if let Some(name) = crate::util::normalize_channel(value) {
                        if name.len() <= 25 && !config.favorites.contains(&name) {
                            config.favorites.push(name);
                        }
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
                "sync_enabled" => config.sync_enabled = value == "1",
                "sync_folder" => config.sync_folder = value.to_string(),
                "sync_wifi" => config.sync_wifi = value == "1",
                "device_id"
                    if !value.is_empty()
                        && value.len() <= 64
                        && value.bytes().all(|b| b.is_ascii_alphanumeric()) =>
                {
                    config.device_id = value.to_ascii_lowercase();
                }
                _ => {}
            }
        }

        config
    }

    pub fn save(&mut self) {
        let path = directory().map(|dir| dir.join("config.conf"));
        self.save_to(path.as_deref(), credentials::write);
    }

    fn save_to(&mut self, path: Option<&Path>, write: impl FnOnce(&str) -> Result<(), ()>) {
        if self.auth != self.auth_baseline {
            match write(self.auth.trim()) {
                Ok(()) => {
                    self.auth_baseline.clone_from(&self.auth);
                    self.keep_legacy_auth = false;
                    self.auth_storage_notice = None;
                }
                Err(()) => {
                    self.auth_storage_notice = Some(if self.keep_legacy_auth {
                        "Token change not saved. The old token is still in the settings file."
                    } else {
                        credentials::WRITE_NOTICE
                    });
                }
            }
        }
        let Some(path) = path else { return };
        let mut out = String::new();
        out.push_str(&format!("channel={}\n", self.channel));
        if self.keep_legacy_auth {
            out.push_str(&format!("auth={}\n", self.legacy_auth));
        }
        out.push_str(&format!("quality={}\n", self.quality.as_str()));
        out.push_str(&format!(
            "block_ads={}\n",
            if self.block_ads { 1 } else { 0 }
        ));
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
        out.push_str(&format!("browser_chat={}\n", self.browser_chat as u8));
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
        if !self.twitch_client_id.is_empty() {
            out.push_str(&format!("twitch_client_id={}\n", self.twitch_client_id));
        }
        out.push_str(&format!(
            "live_alerts={}\n",
            if self.live_alerts { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "live_sound={}\n",
            if self.live_sound { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "toast_position={}\n",
            self.toast_position.as_str()
        ));
        out.push_str(&format!(
            "debug_menu={}\n",
            if self.debug_menu { 1 } else { 0 }
        ));
        for channel in &self.favorites {
            out.push_str(&format!("favorite={channel}\n"));
        }
        for recent in &self.recents {
            out.push_str(&format!("recent={recent}\n"));
        }
        for channel in &self.multi {
            out.push_str(&format!("multi={channel}\n"));
        }
        for channel in &self.tabs {
            out.push_str(&format!("tabs={channel}\n"));
        }
        out.push_str(&format!(
            "sync_enabled={}\n",
            if self.sync_enabled { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "sync_wifi={}\n",
            if self.sync_wifi { 1 } else { 0 }
        ));
        if !self.sync_folder.trim().is_empty() {
            out.push_str(&format!("sync_folder={}\n", self.sync_folder.trim()));
        }
        if !self.device_id.is_empty() {
            out.push_str(&format!("device_id={}\n", self.device_id));
        }
        if let Some([x, y, width, height]) = self.window {
            out.push_str(&format!("window={x:.0},{y:.0},{width:.0},{height:.0}\n"));
        }

        if !self.keep_legacy_auth && !self.legacy_auth.is_empty() {
            // Finishing a migration must not hide a failed removal from the old file.
            if replace_config(path, &out).is_ok() {
                self.legacy_auth.clear();
                if self.auth_storage_notice == Some(CLEANUP_NOTICE) {
                    self.auth_storage_notice = None;
                }
            } else if self.auth_storage_notice.is_none() {
                self.auth_storage_notice = Some(CLEANUP_NOTICE);
            }
        } else {
            let _ = replace_config(path, &out);
        }
    }

    /// The settings shared between devices, in the form the sync file keeps
    /// them. Device-only settings (Chatterino's path, the Twitch client id,
    /// open tabs, the window size) stay out.
    pub fn sync_snapshot(&self) -> Vec<(String, String)> {
        let flag = |on: bool| if on { "1".to_string() } else { "0".to_string() };
        vec![
            ("quality".to_string(), self.quality.as_str().to_string()),
            ("block_ads".to_string(), flag(self.block_ads)),
            (
                "volume".to_string(),
                format!("{:.0}", self.volume.clamp(0.0, 100.0)),
            ),
            ("muted".to_string(), flag(self.muted)),
            ("auto_update".to_string(), flag(self.auto_update)),
            ("animate_emotes".to_string(), flag(self.animate_emotes)),
            ("animate_messages".to_string(), flag(self.animate_messages)),
            ("hide_tabs".to_string(), flag(self.hide_tabs)),
            ("live_alerts".to_string(), flag(self.live_alerts)),
            ("live_sound".to_string(), flag(self.live_sound)),
            (
                "toast_position".to_string(),
                self.toast_position.as_str().to_string(),
            ),
            ("debug_menu".to_string(), flag(self.debug_menu)),
        ]
    }

    /// Applies one shared setting from a sync file. Returns whether it changed.
    pub fn apply_sync(&mut self, key: &str, value: &str) -> bool {
        match key {
            "quality" => {
                let quality = Quality::parse(value);
                if quality != self.quality {
                    self.quality = quality;
                    true
                } else {
                    false
                }
            }
            "block_ads" => set_flag(&mut self.block_ads, value),
            "volume" => {
                let volume = value
                    .parse::<f32>()
                    .ok()
                    .filter(|volume| volume.is_finite())
                    .map(|volume| volume.clamp(0.0, 100.0));
                match volume {
                    Some(volume) if (volume - self.volume).abs() >= 0.5 => {
                        self.volume = volume;
                        true
                    }
                    _ => false,
                }
            }
            "muted" => set_flag(&mut self.muted, value),
            "auto_update" => set_flag(&mut self.auto_update, value),
            "animate_emotes" => set_flag(&mut self.animate_emotes, value),
            "animate_messages" => set_flag(&mut self.animate_messages, value),
            "hide_tabs" => set_flag(&mut self.hide_tabs, value),
            "live_alerts" => set_flag(&mut self.live_alerts, value),
            "live_sound" => set_flag(&mut self.live_sound, value),
            "toast_position" => {
                let position = Position::parse(value);
                if position != self.toast_position {
                    self.toast_position = position;
                    true
                } else {
                    false
                }
            }
            "debug_menu" => set_flag(&mut self.debug_menu, value),
            _ => false,
        }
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

fn set_flag(slot: &mut bool, value: &str) -> bool {
    let value = value == "1";
    std::mem::replace(slot, value) != value
}

const LEGACY_NOTICE: &str =
    "The system credential store is unavailable. The old token is still in the settings file.";
const CLEANUP_NOTICE: &str = "Rustich could not remove the old token from the settings file.";

fn is_auth_line(line: &str) -> bool {
    line.split_once('=')
        .is_some_and(|(key, _)| key.trim() == "auth")
}

fn replace_config(path: &Path, text: &str) -> io::Result<()> {
    static SAVE_ID: AtomicUsize = AtomicUsize::new(0);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        SAVE_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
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

#[cfg(any(target_os = "macos", windows))]
fn decode_token(bytes: &[u8]) -> Result<Option<String>, ()> {
    if bytes == b"\0" {
        // A saved empty token prevents a failed file cleanup from restoring an old token.
        Ok(Some(String::new()))
    } else {
        String::from_utf8(bytes.to_vec()).map(Some).map_err(|_| ())
    }
}

#[cfg(any(target_os = "macos", windows))]
fn encode_token(token: &str) -> Result<&[u8], ()> {
    if token.as_bytes().iter().any(|&byte| byte.is_ascii_control()) {
        return Err(());
    }
    Ok(if token.is_empty() {
        b"\0"
    } else {
        token.as_bytes()
    })
}

#[cfg(target_os = "macos")]
mod credentials {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    pub const READ_NOTICE: &str = "Could not read the system credential store.";
    pub const WRITE_NOTICE: &str = "Token change not saved. Check the system credential store.";
    const SERVICE: &[u8] = b"Rustich";
    const ACCOUNT: &[u8] = b"Twitch OAuth";
    const NOT_FOUND: i32 = -25300;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain: *mut c_void,
            service_len: u32,
            service: *const u8,
            account_len: u32,
            account: *const u8,
            data_len: *mut u32,
            data: *mut *mut c_void,
            item: *mut *mut c_void,
        ) -> i32;
        fn SecKeychainAddGenericPassword(
            keychain: *mut c_void,
            service_len: u32,
            service: *const u8,
            account_len: u32,
            account: *const u8,
            data_len: u32,
            data: *const u8,
            item: *mut *mut c_void,
        ) -> i32;
        fn SecKeychainItemModifyAttributesAndData(
            item: *mut c_void,
            attrs: *const c_void,
            data_len: u32,
            data: *const u8,
        ) -> i32;
        fn SecKeychainItemFreeContent(attrs: *mut c_void, data: *mut c_void) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(value: *const c_void);
    }

    fn find(data_len: *mut u32, data: *mut *mut c_void, item: *mut *mut c_void) -> i32 {
        // Null keychain selects the default search list. The service and account are not secrets.
        unsafe {
            SecKeychainFindGenericPassword(
                null_mut(),
                SERVICE.len() as u32,
                SERVICE.as_ptr(),
                ACCOUNT.len() as u32,
                ACCOUNT.as_ptr(),
                data_len,
                data,
                item,
            )
        }
    }

    pub fn read() -> Result<Option<String>, ()> {
        let mut len = 0;
        let mut data = null_mut();
        match find(&mut len, &mut data, null_mut()) {
            NOT_FOUND => Ok(None),
            0 if !data.is_null() => {
                // The keychain owns this buffer until SecKeychainItemFreeContent.
                unsafe {
                    let result =
                        super::decode_token(std::slice::from_raw_parts(data.cast(), len as usize));
                    SecKeychainItemFreeContent(null_mut(), data);
                    result
                }
            }
            _ => Err(()),
        }
    }

    pub fn write(token: &str) -> Result<(), ()> {
        let data = super::encode_token(token)?;
        let len = u32::try_from(data.len()).map_err(|_| ())?;
        let mut item = null_mut();
        // Passing no data outputs finds the item without reading its stored password.
        let status = match find(null_mut(), null_mut(), &mut item) {
            0 if !item.is_null() => unsafe {
                let status = SecKeychainItemModifyAttributesAndData(
                    item,
                    std::ptr::null(),
                    len,
                    data.as_ptr(),
                );
                CFRelease(item);
                status
            },
            NOT_FOUND => unsafe {
                SecKeychainAddGenericPassword(
                    null_mut(),
                    SERVICE.len() as u32,
                    SERVICE.as_ptr(),
                    ACCOUNT.len() as u32,
                    ACCOUNT.as_ptr(),
                    len,
                    data.as_ptr(),
                    null_mut(),
                )
            },
            _ => return Err(()),
        };
        (status == 0).then_some(()).ok_or(())
    }
}

#[cfg(windows)]
mod credentials {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    pub const READ_NOTICE: &str = "Could not read the system credential store.";
    pub const WRITE_NOTICE: &str = "Token change not saved. Check the system credential store.";
    const GENERIC: u32 = 1;
    const LOCAL_MACHINE: u32 = 2; // Keep it for this Windows user and computer.
    const NOT_FOUND: i32 = 1168;

    // CREDENTIALW from wincred.h. FILETIME is two DWORDs, not a u64.
    #[repr(C)]
    struct Credential {
        flags: u32,
        kind: u32,
        target: *const u16,
        comment: *const u16,
        last_written: [u32; 2],
        blob_size: u32,
        blob: *const u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *const u16,
        username: *const u16,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredReadW(
            target: *const u16,
            kind: u32,
            flags: u32,
            credential: *mut *mut Credential,
        ) -> i32;
        fn CredWriteW(credential: *const Credential, flags: u32) -> i32;
        fn CredFree(buffer: *mut c_void);
    }

    fn target() -> Vec<u16> {
        "Rustich/Twitch OAuth\0".encode_utf16().collect()
    }

    pub fn read() -> Result<Option<String>, ()> {
        let mut credential = null_mut();
        // The target is NUL-terminated and the output is owned by Credential Manager.
        unsafe {
            if CredReadW(target().as_ptr(), GENERIC, 0, &mut credential) == 0 {
                return if std::io::Error::last_os_error().raw_os_error() == Some(NOT_FOUND) {
                    Ok(None)
                } else {
                    Err(())
                };
            }
            let item = &*credential;
            let result = if item.blob_size == 0 {
                Ok(Some(String::new()))
            } else if item.blob.is_null() {
                Err(())
            } else {
                super::decode_token(std::slice::from_raw_parts(
                    item.blob,
                    item.blob_size as usize,
                ))
            };
            CredFree(credential.cast());
            result
        }
    }

    pub fn write(token: &str) -> Result<(), ()> {
        let target = target();
        let data = super::encode_token(token)?;
        let credential = Credential {
            flags: 0,
            kind: GENERIC,
            target: target.as_ptr(),
            comment: std::ptr::null(),
            last_written: [0; 2],
            blob_size: u32::try_from(data.len()).map_err(|_| ())?,
            blob: data.as_ptr(),
            persist: LOCAL_MACHINE,
            attribute_count: 0,
            attributes: null_mut(),
            target_alias: std::ptr::null(),
            username: std::ptr::null(),
        };
        // The credential and its strings and blob live through the synchronous call.
        (unsafe { CredWriteW(&credential, 0) } != 0)
            .then_some(())
            .ok_or(())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod credentials {
    pub const READ_NOTICE: &str = "New tokens on this platform last until Rustich closes.";
    pub const WRITE_NOTICE: &str = READ_NOTICE;

    pub fn read() -> Result<Option<String>, ()> {
        Err(())
    }

    pub fn write(token: &str) -> Result<(), ()> {
        // A blank edit explicitly removes the old token from preferences.
        token.is_empty().then_some(()).ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preferences() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustich-config-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir).unwrap();
        dir.join("config.conf")
    }

    #[test]
    fn browser_chat_is_opt_in_and_persists() {
        let path = preferences();
        let mut config = Config::load_from(Some(&path), || Ok(None), |_| Ok(()));
        assert!(!config.browser_chat);
        config.browser_chat = true;
        config.save_to(Some(&path), |_| Ok(()));
        assert!(Config::load_from(Some(&path), || Ok(None), |_| Ok(())).browser_chat);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn favorites_survive_save_and_load() {
        let path = preferences();
        fs::write(&path, "favorite=First\nfavorite=first\nfavorite=https://twitch.tv/second\nfavorite=invalid!\n").unwrap();
        let mut config = Config::load_from(Some(&path), || Ok(None), |_| Ok(()));
        assert_eq!(config.favorites, ["first", "second"]);
        config.save_to(Some(&path), |_| Ok(()));
        let saved = Config::load_from(Some(&path), || Ok(None), |_| Ok(()));
        assert_eq!(saved.favorites, config.favorites);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn out_of_range_volume_is_clamped() {
        let path = preferences();
        for (text, expected) in [("volume=250\n", 100.0), ("volume=-3\n", 0.0), ("volume=NaN\n", 80.0)] {
            fs::write(&path, text).unwrap();
            let config = Config::load_from(Some(&path), || Ok(None), |_| Ok(()));
            assert_eq!(config.volume, expected);
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn alert_settings_survive_save_and_load() {
        let path = preferences();
        let mut config = Config::default();
        config.live_alerts = false;
        config.live_sound = false;
        config.toast_position = Position::BottomMiddle;
        config.debug_menu = true;
        config.save_to(Some(&path), |_| Ok(()));
        let saved = Config::load_from(Some(&path), || Ok(None), |_| Ok(()));
        assert!(!saved.live_alerts);
        assert!(!saved.live_sound);
        assert_eq!(saved.toast_position, Position::BottomMiddle);
        assert!(saved.debug_menu);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn migrates_only_after_the_store_accepts_the_token() {
        let path = preferences();
        fs::write(&path, "channel=example\nauth=old-token\n").unwrap();
        let mut config = Config::load_from(Some(&path), || Ok(None), |_| Err(()));
        assert_eq!(config.auth, "old-token");
        assert!(config.auth_storage_notice().is_some());
        config.save_to(Some(&path), |_| Err(()));
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("auth=old-token"));

        let config = Config::load_from(
            Some(&path),
            || Ok(None),
            |token| {
                assert_eq!(token, "old-token");
                Ok(())
            },
        );
        assert_eq!(config.auth, "old-token");
        assert!(config.auth_storage_notice().is_none());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("channel=example"));
        assert!(!text.contains("auth="));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn uses_stored_token_and_saves_edits_without_plaintext() {
        let path = preferences();
        let mut config = Config::load_from(
            Some(&path),
            || Ok(Some("stored".into())),
            |_| panic!("loading must not replace the stored token"),
        );
        assert_eq!(config.auth, "stored");
        config.save_to(Some(&path), |_| {
            panic!("unchanged token must not be written")
        });
        config.auth.clear();
        config.save_to(Some(&path), |token| {
            assert!(token.is_empty());
            Ok(())
        });
        assert!(!fs::read_to_string(&path).unwrap().contains("auth="));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn conflicting_tokens_are_not_silently_overwritten() {
        let path = preferences();
        fs::write(&path, "auth=legacy-token\n").unwrap();
        let config = Config::load_from(
            Some(&path),
            || Ok(Some("stored-token".into())),
            |_| panic!("must not replace the stored token"),
        );
        assert_eq!(config.auth, "stored-token");
        assert!(config.auth_storage_notice().is_some());
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("auth=legacy-token"));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn cleared_credential_does_not_restore_a_stale_plaintext_token() {
        let path = preferences();
        fs::write(&path, "auth=stale-token\n").unwrap();
        let config = Config::load_from(
            Some(&path),
            || Ok(Some(String::new())),
            |_| panic!("must not restore a cleared token"),
        );
        assert!(config.auth.is_empty());
        assert!(!fs::read_to_string(&path).unwrap().contains("auth="));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn locked_store_does_not_lose_old_token_or_write_new_token_in_plaintext() {
        let path = preferences();
        fs::write(&path, "auth=old-token\n").unwrap();
        let mut config = Config::load_from(
            Some(&path),
            || Err(()),
            |_| panic!("must not overwrite a store we cannot read"),
        );
        config.auth = "new-token".into();
        config.save_to(Some(&path), |_| Err(()));
        assert!(config.auth_storage_notice().is_some());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("auth=old-token"));
        assert!(!text.contains("new-token"));
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
