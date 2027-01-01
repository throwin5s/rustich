//! Checks the project's GitHub releases for a newer build.
//!
//! The repository is public, so this needs no token and no sign-in. Nothing is
//! downloaded until the user asks for it, and nothing is installed without a
//! click.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
    pub digest: Option<String>,
    pub size: Option<u64>,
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

    let chosen = ASSET.and_then(|wanted| {
        json["assets"]
            .as_array()?
            .iter()
            .find(|asset| asset["name"].as_str() == Some(wanted))
    });
    let asset = chosen
        .and_then(|asset| asset["browser_download_url"].as_str())
        .map(str::to_string);
    let digest = chosen
        .and_then(|asset| asset["digest"].as_str())
        .filter(|digest| !digest.is_empty())
        .map(str::to_string);
    let size = chosen.and_then(|asset| asset["size"].as_u64());

    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        page: json["html_url"].as_str().unwrap_or_default().to_string(),
        asset,
        digest,
        size,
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

/// Saves the release asset into `into`, returning its path. A partial file is
/// checked against the release's size and checksum, then the zip itself, before
/// it replaces the previous download.
pub fn download(
    url: &str,
    into: &Path,
    digest: Option<&str>,
    progress: Option<&AtomicU64>,
) -> Result<PathBuf, String> {
    const LIMIT: u64 = 400 * 1024 * 1024;

    std::fs::create_dir_all(into).map_err(|err| err.to_string())?;
    let name = asset_name(url);
    let path = into.join(name);
    let part = into.join(format!("{name}.part"));

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(600))
        .user_agent(crate::twitch::UA)
        .build();

    let response = agent
        .get(url)
        .call()
        .map_err(|err| format!("download failed: {err}"))?;
    let expected_len = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok());

    let mut file =
        File::create(&part).map_err(|err| format!("could not save the update: {err}"))?;
    let mut reader = response.into_reader();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    let result = loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(read) => read,
            Err(err) => break Err(format!("download failed: {err}")),
        };
        total += read as u64;
        if total > LIMIT {
            break Err("the update file is larger than expected".to_string());
        }
        if let Err(err) = file.write_all(&buffer[..read]) {
            break Err(format!("could not save the update: {err}"));
        }
        if let Some(progress) = progress {
            progress.store(total, Ordering::Relaxed);
        }
    };
    if let Err(err) = result {
        let _ = std::fs::remove_file(&part);
        return Err(err);
    }
    if let Some(len) = expected_len {
        if total != len {
            let _ = std::fs::remove_file(&part);
            return Err("the update download was incomplete".to_string());
        }
    }
    if let Some(digest) = digest {
        if let Err(err) = verify_sha256(&part, digest) {
            let _ = std::fs::remove_file(&part);
            return Err(err);
        }
    }
    let lower = name.to_ascii_lowercase();
    let checked = if lower.ends_with(".zip") {
        verify_zip(&part, total)
    } else if lower.ends_with(".dmg") {
        verify_dmg(&part, total)
    } else if total == 0 {
        Err("the downloaded update is empty".to_string())
    } else {
        Ok(())
    };
    if let Err(err) = checked {
        let _ = std::fs::remove_file(&part);
        return Err(err);
    }
    let _ = std::fs::remove_file(&path);
    std::fs::rename(&part, &path).map_err(|err| format!("could not save the update: {err}"))?;
    Ok(path)
}

fn verify_dmg(path: &Path, len: u64) -> Result<(), String> {
    if len < 512 {
        return Err("the downloaded update is not a valid disk image".to_string());
    }
    let mut file = File::open(path).map_err(|err| err.to_string())?;
    file.seek(SeekFrom::End(-512))
        .map_err(|err| err.to_string())?;
    let mut trailer = [0u8; 4];
    file.read_exact(&mut trailer)
        .map_err(|err| err.to_string())?;
    if &trailer != b"koly" {
        return Err("the downloaded update is incomplete".to_string());
    }
    Ok(())
}

fn verify_sha256(path: &Path, digest: &str) -> Result<(), String> {
    let expected = digest
        .strip_prefix("sha256:")
        .and_then(hex_bytes)
        .ok_or_else(|| "the update's checksum is unreadable".to_string())?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut file = File::open(path).map_err(|err| err.to_string())?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|err| err.to_string())?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
    }
    let actual = context.finish();
    if actual.as_ref() == expected.as_slice() {
        Ok(())
    } else {
        Err("the update did not match its checksum; try again".to_string())
    }
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..32)
        .map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok())
        .collect()
}

/// A quick intact-zip check that needs no extractor: the local header at the
/// front, the end record at the back, and the executable's name inside. A
/// truncated download or an HTML error page fails here, before the app closes.
fn verify_zip(path: &Path, len: u64) -> Result<(), String> {
    if len < 22 {
        return Err("the downloaded update is not a valid archive".to_string());
    }
    let mut file = File::open(path).map_err(|err| err.to_string())?;
    let mut head = [0u8; 4];
    file.read_exact(&mut head).map_err(|err| err.to_string())?;
    if &head != b"PK\x03\x04" && &head != b"PK\x05\x06" {
        return Err("the downloaded update is not a valid archive".to_string());
    }
    file.seek(SeekFrom::End(-22)).map_err(|err| err.to_string())?;
    let mut tail = [0u8; 22];
    file.read_exact(&mut tail).map_err(|err| err.to_string())?;
    if &tail[..4] != b"PK\x05\x06" {
        return Err("the downloaded update is incomplete".to_string());
    }
    file.seek(SeekFrom::Start(0)).map_err(|err| err.to_string())?;
    let needle = b"rustich.exe";
    let mut overlap: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|err| err.to_string())?;
        if read == 0 {
            break;
        }
        let mut window = Vec::with_capacity(overlap.len() + read);
        window.extend_from_slice(&overlap);
        window.extend_from_slice(&buffer[..read]);
        if window.windows(needle.len()).any(|chunk| chunk == needle) {
            return Ok(());
        }
        overlap = window[window.len().saturating_sub(needle.len() - 1)..].to_vec();
    }
    Err("the update archive does not contain Rustich".to_string())
}

/// Hands the downloaded zip to a hidden PowerShell process that unpacks it
/// once this process has gone, then starts the new build. The running
/// executable cannot be replaced while Windows has it open, which is why this
/// is not done in-process.
///
/// The paths travel in Unicode environment variables, not in a `.cmd` file:
/// cmd.exe reads batch files in the OEM code page, so a user name or install
/// folder with non-ASCII characters would become a path that does not exist.
#[cfg(windows)]
pub fn install(zip: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let folder = exe
        .parent()
        .ok_or_else(|| "the executable has no folder".to_string())?;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = r#"$ErrorActionPreference='Stop'
        $pid_to_wait=[int]$env:RUSTICH_UPDATE_PID
        $proc=Get-Process -Id $pid_to_wait -ErrorAction SilentlyContinue
        $until=(Get-Date).AddSeconds(20)
        while ($proc -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 200; $proc=Get-Process -Id $pid_to_wait -ErrorAction SilentlyContinue }
        Start-Sleep -Milliseconds 250
        $zip=$env:RUSTICH_UPDATE_ZIP; $folder=$env:RUSTICH_UPDATE_DIR; $exe=$env:RUSTICH_UPDATE_EXE
        $stage=Join-Path ([IO.Path]::GetTempPath()) ('rustich-update-' + [Guid]::NewGuid().ToString('N'))
        $null=New-Item -ItemType Directory -Path $stage -Force
        try {
            $extracted=$false
            if (Get-Command tar.exe -ErrorAction SilentlyContinue) {
                for ($try=0; $try -lt 20 -and -not $extracted; $try++) {
                    & tar.exe -xf $zip -C $stage 2>$null
                    if ($LASTEXITCODE -eq 0 -and (Test-Path (Join-Path $stage 'rustich.exe'))) { $extracted=$true } else { Start-Sleep -Milliseconds 400 }
                }
            }
            if (-not $extracted) { Expand-Archive -LiteralPath $zip -DestinationPath $stage -Force }
            if (-not (Test-Path (Join-Path $stage 'rustich.exe'))) { throw 'the update has no executable' }
            $copied=$false
            for ($try=0; $try -lt 10 -and -not $copied; $try++) {
                try {
                    Get-ChildItem -LiteralPath $stage -Force | Copy-Item -Destination $folder -Recurse -Force -ErrorAction Stop
                    $copied=$true
                } catch { Start-Sleep -Milliseconds 300 }
            }
            if (-not $copied) { throw 'could not replace the app files' }
            $group=Join-Path ([Environment]::GetFolderPath('Programs')) 'Rustich'
            $null=New-Item -ItemType Directory -Path $group -Force
            $shell=New-Object -ComObject WScript.Shell
            $shortcut=$shell.CreateShortcut((Join-Path $group 'Rustich.lnk'))
            $shortcut.TargetPath=$exe
            $shortcut.WorkingDirectory=$folder
            $shortcut.IconLocation="$exe,0"
            $shortcut.Description='Rustich - ad-free Twitch player'
            $shortcut.Save()
            $key='HKCU:\Software\Microsoft\Windows\CurrentVersion\App Paths\rustich.exe'
            $null=New-Item -Path $key -Force
            Set-Item -Path $key -Value $exe
            $null=New-ItemProperty -Path $key -Name 'Path' -Value $folder -PropertyType String -Force
        } catch {
        } finally {
            Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
            Start-Process -FilePath $exe -WorkingDirectory $folder
        }"#;

    let powershell = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");

    std::process::Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            SCRIPT,
        ])
        .env("RUSTICH_UPDATE_PID", std::process::id().to_string())
        .env("RUSTICH_UPDATE_ZIP", zip)
        .env("RUSTICH_UPDATE_DIR", folder)
        .env("RUSTICH_UPDATE_EXE", &exe)
        .creation_flags(CREATE_NO_WINDOW)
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
    fn checksums_and_archives_are_checked_before_installing() {
        let folder = std::env::temp_dir().join(format!(
            "rustich-update-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&folder).unwrap();

        let sample = folder.join("sample");
        std::fs::write(&sample, b"abc").unwrap();
        assert!(verify_sha256(
            &sample,
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        )
        .is_ok());
        assert!(verify_sha256(
            &sample,
            "sha256:0000000000000000000000000000000000000000000000000000000000000000"
        )
        .is_err());

        let good = folder.join("good.zip");
        let mut bytes = b"PK\x03\x04 jpeg data rustich.exe".to_vec();
        bytes.extend_from_slice(b"PK\x05\x06");
        bytes.extend_from_slice(&[0u8; 18]);
        std::fs::write(&good, &bytes).unwrap();
        assert!(verify_zip(&good, bytes.len() as u64).is_ok());

        let no_exe = folder.join("no-exe.zip");
        let mut bytes = b"PK\x03\x04 other file".to_vec();
        bytes.extend_from_slice(b"PK\x05\x06");
        bytes.extend_from_slice(&[0u8; 18]);
        std::fs::write(&no_exe, &bytes).unwrap();
        assert!(verify_zip(&no_exe, bytes.len() as u64).is_err());

        let dmg = folder.join("app.dmg");
        let mut bytes = b"koly".to_vec();
        bytes.extend_from_slice(&[0u8; 508]);
        std::fs::write(&dmg, &bytes).unwrap();
        assert!(verify_dmg(&dmg, bytes.len() as u64).is_ok());
        std::fs::write(&dmg, vec![0u8; 1024]).unwrap();
        assert!(verify_dmg(&dmg, 1024).is_err());

        let html = folder.join("error.zip");
        std::fs::write(&html, b"<html>rate limited</html>").unwrap();
        assert!(verify_zip(&html, 23).is_err());

        let _ = std::fs::remove_dir_all(&folder);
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
