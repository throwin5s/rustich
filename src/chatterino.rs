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

use std::path::{Path, PathBuf};
use std::process::Command;

/// Opens `channel` in Chatterino's own window. `custom` is the path from the
/// settings, which is tried first and is what a copy somewhere else needs. The
/// error, when there is one, is what the line under the strip says.
pub fn open(channel: &str, custom: &str) -> Result<(), String> {
    let channel = channel.trim();
    if channel.is_empty() {
        return Err("there is no channel to open in Chatterino".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        mac(channel, custom.trim())
    }

    #[cfg(not(target_os = "macos"))]
    {
        other(channel, custom.trim())
    }
}

/// The app bundle in `/Applications` or `~/Applications`, which `open` finds by
/// name; the channel follows `--args`, so `-c` reaches Chatterino's own command
/// line rather than `open`'s.
#[cfg(target_os = "macos")]
fn mac(channel: &str, custom: &str) -> Result<(), String> {
    if !custom.is_empty() {
        return spawn(Path::new(custom), channel);
    }

    let status = Command::new("open")
        .args(["-a", "Chatterino", "--args", "-c", channel])
        .status()
        .map_err(|err| format!("could not start Chatterino: {err}"))?;
    if !status.success() {
        return Err("Chatterino is not installed: chatterino.com".to_string());
    }
    Ok(())
}

/// Every place it can be, in the order worth trying: the path from the
/// settings, then the `PATH`, then the folders an install lands in, then a look
/// inside those folders, because the installer picks its own.
#[cfg(not(target_os = "macos"))]
fn other(channel: &str, custom: &str) -> Result<(), String> {
    let mut programs: Vec<PathBuf> = Vec::new();
    if !custom.is_empty() {
        programs.push(PathBuf::from(custom));
    }
    programs.extend(known());
    programs.extend(found());

    let mut tried: Vec<String> = Vec::new();
    for program in programs {
        match spawn(&program, channel) {
            Ok(()) => return Ok(()),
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
fn spawn(program: &Path, channel: &str) -> Result<(), String> {
    Command::new(program)
        .args(["-c", channel])
        .spawn()
        .map(|_| ())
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
            if depth < deepest
                && entry
                    .file_type()
                    .map(|kind| kind.is_dir())
                    .unwrap_or(false)
            {
                pending.push((path, depth + 1));
            }
        }
    }

    None
}


#[cfg(test)]
mod tests {
    use super::*;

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
