//! Hands a channel to Chatterino, for people who would rather have that client's
//! chat than the one this app draws.
//!
//! Chatterino opens a channel from its command line (`chatterino -c tarik`), and
//! that is what this uses: this window never takes Chatterino's picture into
//! itself, so the two sit side by side, the chat keeps working while this one is
//! in picture-in-picture or on another desktop, and nothing here has to know how
//! a Twitch window is drawn.
//!
//! Its Windows installer puts nothing on the `PATH`, and the folder it picks
//! differs between an install for one account and one for every account, which
//! is why the path is also a setting and the folders it could be in are looked
//! through rather than guessed at once.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

/// Dropping the handles does not stop Chatterino when Rustich exits.
#[derive(Default)]
pub struct Sessions {
    children: HashMap<String, Child>,
}

impl Sessions {
    /// Returns false if a chat Rustich launched for this channel is still running.
    pub fn open(&mut self, channel: &str, custom: &str) -> Result<bool, String> {
        let channel = channel.trim().to_ascii_lowercase();
        if channel.is_empty() {
            return Err("there is no channel to open in Chatterino".to_string());
        }

        self.reap();
        if self.children.contains_key(&channel) {
            return Ok(false);
        }

        #[cfg(target_os = "macos")]
        let child = mac(&channel, custom.trim())?;
        #[cfg(not(target_os = "macos"))]
        let child = other(&channel, custom.trim())?;
        self.children.insert(channel, child);
        Ok(true)
    }

    pub fn reap(&mut self) {
        self.children.retain(|_, child| match child.try_wait() {
            Ok(status) => status.is_none(),
            Err(err) => err.kind() == std::io::ErrorKind::Interrupted,
        });
    }
}

#[cfg(target_os = "macos")]
const BUNDLE_ID: &str = "com.chatterino";

#[cfg(target_os = "macos")]
fn mac(channel: &str, custom: &str) -> Result<Child, String> {
    if !custom.is_empty() {
        let expanded;
        let path = match custom.strip_prefix("~/") {
            Some(rest) => {
                expanded = std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(rest))
                    .unwrap_or_else(|| PathBuf::from(custom));
                expanded.as_path()
            }
            None => Path::new(custom),
        };
        let is_app = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
        if is_app || path.is_dir() {
            if !path.exists() {
                return Err(format!("Chatterino was not found at {}", path.display()));
            }
            // A bundle is an application, not a command: ask Launch Services to
            // open it with the channel argument, the same way as the installed
            // app below.
            return Command::new("/usr/bin/open")
                .args(["-W", "-n"])
                .arg(path)
                .args(["--args", "-c", channel])
                .spawn()
                .map_err(|err| format!("could not start Chatterino: {err}"));
        }
        return spawn(path, channel);
    }
    if !mac_app_available() {
        return Err("Chatterino is not installed: chatterino.com".to_string());
    }

    // Launch the bundle normally. -n gives the channel its own process, and
    // -W keeps the handle alive until that process exits without blocking Rustich.
    // shortcut: Launch Services errors after lookup go to stderr; use NSWorkspace if the UI needs them.
    Command::new("/usr/bin/open")
        .args(["-W", "-n", "-b", BUNDLE_ID, "--args", "-c", channel])
        .spawn()
        .map_err(|err| format!("could not start Chatterino: {err}"))
}

/// Look up the app without launching it so a missing install is reported immediately.
#[cfg(target_os = "macos")]
fn mac_app_available() -> bool {
    use std::ffi::c_void;
    use std::ptr::null;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithBytes(
            allocator: *const c_void,
            bytes: *const u8,
            len: isize,
            encoding: u32,
            external_representation: u8,
        ) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }
    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSCopyApplicationURLsForBundleIdentifier(
            id: *const c_void,
            error: *mut *const c_void,
        ) -> *const c_void;
    }

    // The ID is static UTF-8; both non-null results are owned.
    unsafe {
        const UTF8: u32 = 0x0800_0100;
        let id = CFStringCreateWithBytes(
            null(),
            BUNDLE_ID.as_ptr(),
            BUNDLE_ID.len() as isize,
            UTF8,
            0,
        );
        if id.is_null() {
            return false;
        }
        let urls = LSCopyApplicationURLsForBundleIdentifier(id, std::ptr::null_mut());
        CFRelease(id);
        if urls.is_null() {
            return false;
        }
        CFRelease(urls);
        true
    }
}

/// Every place it can be, in the order worth trying: the path from the
/// settings, then the `PATH`, then the folders an install lands in, then a look
/// inside those folders, because the installer picks its own.
#[cfg(not(target_os = "macos"))]
fn other(channel: &str, custom: &str) -> Result<Child, String> {
    let mut programs: Vec<PathBuf> = Vec::new();
    if !custom.is_empty() {
        programs.push(PathBuf::from(custom));
    }
    programs.extend(known());
    programs.extend(found());

    let mut tried: Vec<String> = Vec::new();
    for program in programs {
        match spawn(&program, channel) {
            Ok(child) => return Ok(child),
            Err(err) => tried.push(err),
        }
    }

    if std::env::var_os("RUSTICH_DEBUG").is_some() {
        println!("chatterino: {}", tried.join("; "));
    }
    Err("Chatterino was not found: chatterino.com".to_string())
}

/// Runs the executable on `-c`, which is how Chatterino opens a channel of its
/// own rather than inside whatever it already has open.
fn spawn(program: &Path, channel: &str) -> Result<Child, String> {
    Command::new(program)
        .args(["-c", channel])
        .spawn()
        .map_err(|err| format!("{}: {err}", program.display()))
}

/// The names on the `PATH` and the folders an install is known to land in, with
/// a copy dropped beside this executable among them.
#[cfg(not(target_os = "macos"))]
fn known() -> Vec<PathBuf> {
    let mut programs = vec![PathBuf::from("chatterino"), PathBuf::from("chatterino2")];

    if let Ok(exe) = std::env::current_exe() {
        if let Some(folder) = exe.parent() {
            programs.push(folder.join("chatterino.exe"));
        }
    }

    #[cfg(windows)]
    {
        for variable in ["LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)"] {
            let Some(base) = std::env::var_os(variable) else {
                continue;
            };
            let base = PathBuf::from(base);
            for folder in ["Chatterino", "Chatterino2", "chatterino2"] {
                programs.push(base.join(folder).join("chatterino.exe"));
                // An install for one account goes under Programs in the local
                // app data; one for every account does not.
                if variable == "LOCALAPPDATA" {
                    programs.push(base.join("Programs").join(folder).join("chatterino.exe"));
                }
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    programs.push(PathBuf::from("/usr/bin/chatterino"));

    programs
}

/// Where the executable actually is, by looking a few folders deep: the
/// installer's own choice of folder is the one thing here that cannot be known
/// in advance.
#[cfg(windows)]
fn found() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();

    for variable in ["LOCALAPPDATA", "PROGRAMFILES", "PROGRAMFILES(X86)"] {
        let Some(base) = std::env::var_os(variable) else {
            continue;
        };
        let base = PathBuf::from(base);
        roots.push(base.join("Programs"));
        roots.push(base);
    }

    roots.iter().find_map(|root| look_in(root, 3))
}

/// A bounded walk, so a folder of a hundred thousand entries cannot hold the
/// frame the search started in.
#[cfg(all(not(target_os = "macos"), not(windows)))]
fn found() -> Option<PathBuf> {
    None
}

/// A bounded walk, so a folder of a hundred thousand entries cannot hold the
/// frame the search started in. Only Windows needs it, and the test below walks
/// it everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
fn look_in(root: &Path, deepest: u8) -> Option<PathBuf> {
    let mut pending = vec![(root.to_path_buf(), 0)];
    let mut seen = 0;

    while let Some((folder, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > 6000 {
                return None;
            }

            let path = entry.path();
            if entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("chatterino.exe")
            {
                return Some(path);
            }
            if depth < deepest && entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                pending.push((path, depth + 1));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn reopens_the_channel_after_the_child_exits() {
        let mut sessions = Sessions::default();
        let child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        sessions.children.insert("example".to_string(), child);

        let still_open = sessions.open(" Example ", "/usr/bin/true");
        sessions
            .children
            .get_mut("example")
            .unwrap()
            .kill()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while sessions.children.contains_key("example") {
            sessions.reap();
            assert!(std::time::Instant::now() < deadline, "child was not reaped");
            std::thread::yield_now();
        }
        assert_eq!(still_open, Ok(false));

        assert_eq!(sessions.open("example", "/usr/bin/true"), Ok(true));
        let mut reopened = sessions.children.remove("example").unwrap();
        assert!(reopened.wait().unwrap().success());
    }

    #[test]
    fn finds_the_executable_a_few_folders_down() {
        let root = std::env::temp_dir().join(format!("rustich-chatterino-{}", std::process::id()));
        let deep = root.join("Programs").join("Chatterino");
        std::fs::create_dir_all(&deep).unwrap();

        let exe = deep.join("Chatterino.exe");
        std::fs::write(&exe, b"").unwrap();

        // Two folders down, and the name is the installer's case, not ours.
        assert_eq!(look_in(&root, 3), Some(exe));
        // A walk of one folder does not reach it.
        assert_eq!(look_in(&root, 1), None);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
