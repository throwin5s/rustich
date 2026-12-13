//! Checks the project's GitHub releases for a newer build.
//!
//! The repository is public, so this needs no token and no sign-in. Nothing is
//! downloaded until the user asks for it, and nothing is installed without a
//! click.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const REPO: &str = "throwin5s/rustich";

/// The release asset for this platform, if releases carry one. The names are
/// what `packaging/` gives each build, and an asset is found by its exact name,
/// so renaming one there means renaming it here too.
const ASSET: Option<&str> = if cfg!(windows) {
    Some("rustich-windows-x64.zip")
} else if cfg!(target_os = "macos") {
    // The release carries an Apple Silicon build; an Intel Mac is pointed at
    // the release page rather than handed an app that cannot run.
    if cfg!(target_arch = "aarch64") {
        Some("Rustich-macos-arm64.dmg")
    } else {
        None
    }
} else {
    None
};

pub struct Release {
    pub version: String,
    pub page: String,
    pub asset: Option<String>,
}

pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn check() -> Result<Release, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .user_agent(crate::twitch::UA)
        .build();

    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let text = agent
        .get(&url)
        .call()
        .map_err(|err| match err {
            ureq::Error::Status(404, _) => "no release found".to_string(),
            other => other.to_string(),
        })?
        .into_string()
        .map_err(|err| err.to_string())?;

    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|err| format!("unreadable answer: {err}"))?;

    let tag = json["tag_name"]
        .as_str()
        .ok_or_else(|| "the release has no tag".to_string())?;

    let asset = ASSET.and_then(|wanted| {
        json["assets"]
            .as_array()?
            .iter()
            .find(|asset| asset["name"].as_str() == Some(wanted))
            .and_then(|asset| asset["browser_download_url"].as_str())
            .map(|url| url.to_string())
    });

    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        page: json["html_url"].as_str().unwrap_or_default().to_string(),
        asset,
    })
}

/// Compares `1.10.0` with `1.9.3` by number, not as text.
pub fn newer(latest: &str, current: &str) -> bool {
    fn parts(text: &str) -> Vec<u64> {
        text.trim_start_matches('v')
            .split(['.', '-', '+'])
            .filter_map(|part| part.parse().ok())
            .collect()
    }

    let (latest, current) = (parts(latest), parts(current));
    for index in 0..latest.len().max(current.len()) {
        let left = latest.get(index).copied().unwrap_or(0);
        let right = current.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    false
}

/// The asset's own name, and only a plain file name: a disk image has to keep
/// its `.dmg` extension for the Finder to mount it, and the Windows update
/// script happily unpacks a zip under any name.
fn asset_name(url: &str) -> &str {
    url.rsplit('/')
        .next()
        .filter(|name| {
            name.contains('.')
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
        .unwrap_or("rustich-update.zip")
}

/// Saves the release asset into `into`, returning its path.
pub fn download(url: &str, into: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(into).map_err(|err| err.to_string())?;
    let path = into.join(asset_name(url));

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(600))
        .user_agent(crate::twitch::UA)
        .build();

    let response = agent
        .get(url)
        .call()
        .map_err(|err| format!("download failed: {err}"))?;

    let mut file = std::fs::File::create(&path).map_err(|err| err.to_string())?;
    let reader = response.into_reader();
    let mut limited = reader.take(400 * 1024 * 1024);
    std::io::copy(&mut limited, &mut file).map_err(|err| format!("download failed: {err}"))?;

    Ok(path)
}

/// Hands the downloaded zip to a script that unpacks it once this process has
/// gone, then starts the new build. The running executable cannot be replaced
/// while Windows has it open, which is why this is not done in-process.
#[cfg(windows)]
pub fn install(zip: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let folder = exe
        .parent()
        .ok_or_else(|| "the executable has no folder".to_string())?;

    let script = std::env::temp_dir().join("rustich-update.cmd");
    let body = format!(
        "@echo off\r\n\
         ping 127.0.0.1 -n 4 >nul\r\n\
         tar -xf \"{}\" -C \"{}\"\r\n\
         start \"\" \"{}\"\r\n\
         del \"%~f0\"\r\n",
        zip.display(),
        folder.display(),
        exe.display()
    );

    std::fs::write(&script, body).map_err(|err| err.to_string())?;
    std::process::Command::new("cmd")
        .arg("/c")
        .arg(&script)
        .spawn()
        .map_err(|err| format!("could not start the update: {err}"))?;

    Ok(())
}

/// Opens the downloaded disk image. The caller quits once this returns: the copy
/// in Applications cannot be replaced while it is running, and the image's own
/// window is what asks for the drag into place.
#[cfg(target_os = "macos")]
pub fn install(dmg: &Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(dmg)
        .status()
        .map_err(|err| format!("could not open the downloaded disk image: {err}"))?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn install(_zip: &Path) -> Result<(), String> {
    Err("this platform updates from source: pull and rebuild".to_string())
}

/// Opens a URL in the user's browser.
pub fn open(page: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(page).spawn();

    #[cfg(windows)]
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", ""])
        .arg(page)
        .spawn();

    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(page).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_files_keep_the_asset_name() {
        assert_eq!(
            asset_name("https://example.com/download/v1/Rustich-macos-arm64.dmg"),
            "Rustich-macos-arm64.dmg"
        );
        assert_eq!(
            asset_name("https://example.com/rustich-windows-x64.zip"),
            "rustich-windows-x64.zip"
        );
    }

    #[test]
    fn a_url_that_is_not_a_file_name_falls_back() {
        assert_eq!(asset_name("https://example.com/"), "rustich-update.zip");
        assert_eq!(
            asset_name("https://example.com/download?file=a.dmg"),
            "rustich-update.zip"
        );
        assert_eq!(
            asset_name("https://example.com/../../etc/passwd"),
            "rustich-update.zip"
        );
        assert_eq!(asset_name(""), "rustich-update.zip");
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.10.0", "0.9.9"));
        assert!(newer("v0.3.1", "0.3.0"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("0.3.0", "0.3.0"));
        assert!(!newer("0.2.9", "0.3.0"));
        assert!(!newer("garbage", "0.3.0"));
    }
}
