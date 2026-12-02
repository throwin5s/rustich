//! Hands a channel to Chatterino, for people who would rather have that client's
//! chat than the one this app draws.
//!
//! Chatterino opens a channel from its command line (`chatterino -c tarik`), and
//! that is what this uses: this window never takes Chatterino's picture into
//! itself, so the two sit side by side, the chat keeps working while this one is
//! in picture-in-picture or on another desktop, and nothing here has to know how
//! a Twitch window is drawn.

use std::process::Command;

#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;

/// Opens `channel` in Chatterino's own window. The error, when there is one, is
/// what the line under the strip says: Chatterino is installed nowhere this app
/// knows to look for it, or it would not start.
pub fn open(channel: &str) -> Result<(), String> {
    let channel = channel.trim();
    if channel.is_empty() {
        return Err("there is no channel to open in Chatterino".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        mac(channel)
    }

    #[cfg(not(target_os = "macos"))]
    {
        win(channel)
    }
}

/// The app bundle in `/Applications` or `~/Applications`, which `open` finds by
/// name; the channel follows `--args`, so `-c` reaches Chatterino's own command
/// line rather than `open`'s.
#[cfg(target_os = "macos")]
fn mac(channel: &str) -> Result<(), String> {
    let status = Command::new("open")
        .args(["-a", "Chatterino", "--args", "-c", channel])
        .status()
        .map_err(|err| format!("could not start Chatterino: {err}"))?;
    if !status.success() {
        return Err("Chatterino is not installed: chatterino.com".to_string());
    }
    Ok(())
}

/// The executable on the `PATH` first, then where Chatterino's own installers
/// leave it: the first one that starts is the one that opens the channel.
#[cfg(not(target_os = "macos"))]
fn win(channel: &str) -> Result<(), String> {
    let mut tried: Vec<String> = Vec::new();

    for program in candidates() {
        match Command::new(&program).args(["-c", channel]).spawn() {
            Ok(_) => return Ok(()),
            Err(err) => tried.push(format!("{}: {err}", program.display())),
        }
    }

    if std::env::var_os("RUSTICH_DEBUG").is_some() {
        println!("chatterino: {}", tried.join(", "));
    }
    Err("Chatterino was not found: chatterino.com".to_string())
}

/// Where Chatterino is on the machines this ships to: the `PATH`, then the
/// folder its Windows installer picks, then the one an install for every
/// account uses.
#[cfg(not(target_os = "macos"))]
fn candidates() -> Vec<PathBuf> {
    let mut programs = vec![PathBuf::from("chatterino"), PathBuf::from("chatterino2")];

    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local = PathBuf::from(local);
            for folder in ["Chatterino", "chatterino2"] {
                programs.push(local.join("Programs").join(folder).join("chatterino.exe"));
                programs.push(local.join(folder).join("chatterino.exe"));
            }
        }
        // A 32-bit install of a 32-bit build lands in Program Files (x86).
        for variable in ["PROGRAMFILES", "PROGRAMFILES(X86)"] {
            let Some(base) = std::env::var_os(variable) else {
                continue;
            };
            let base = PathBuf::from(base);
            for folder in ["Chatterino", "chatterino2"] {
                programs.push(base.join(folder).join("chatterino.exe"));
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    programs.push(PathBuf::from("/usr/bin/chatterino"));

    programs
}
