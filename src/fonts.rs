//! The UI font.
//!
//! Each platform's own system font is used rather than bundling one: on macOS
//! that is SF Pro (`/System/Library/Fonts/SFNS.ttf`), on Windows Segoe UI
//! Variable, on Linux Noto Sans. egui's bundled fonts stay behind them in the
//! family list, so emoji and anything the system font does not cover still
//! render.
//!
//! Apple's licence does not allow shipping SF Pro with an application, and
//! Windows does not have it, so `install` also picks up any `.ttf`/`.otf` the
//! user drops into `<settings>/fonts/` — that is how to get SF Pro on Windows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui;

/// The font that ended up being used, for `RUSTICH_DEBUG`.
pub fn install(ctx: &egui::Context) -> Option<String> {
    let mut fonts = egui::FontDefinitions::default();

    let Some((name, path, bytes)) = load() else {
        ctx.set_fonts(fonts);
        return None;
    };

    fonts
        .font_data
        .insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));

    // First in the family so it wins, with the defaults behind it as fallbacks.
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, name);

    ctx.set_fonts(fonts);
    Some(path)
}

fn load() -> Option<(String, String, Vec<u8>)> {
    for path in user_fonts().into_iter().chain(system_fonts()) {
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() {
                let shown = path.display().to_string();
                return Some((format!("ui:{shown}"), shown, bytes));
            }
        }
    }
    None
}

/// Fonts the user dropped into the settings folder, alphabetically first wins.
fn user_fonts() -> Vec<PathBuf> {
    let Some(dir) = crate::config::directory().map(|dir| dir.join("fonts")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| matches!(extension(path).as_str(), "ttf" | "otf"))
        .collect();
    paths.sort();
    paths
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn system_fonts() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        // SF Pro as shipped with macOS, then the compact variant.
        [
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/SFCompact.ttf",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }

    #[cfg(windows)]
    {
        let fonts = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");

        // Segoe UI Variable on Windows 11, then the older Segoe UI.
        ["SegUIVar.ttf", "segoeui.ttf", "arial.ttf"]
            .iter()
            .map(|name| fonts.join(name))
            .collect()
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        [
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }
}
