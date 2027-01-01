//! The UI font.
//!
//! macOS renders with SF Pro, taken from the system (`/System/Library/Fonts/SFNS.ttf`)
//! so nothing is redistributed. SF Pro exists nowhere else and Apple's licence
//! keeps it on Apple platforms, so Windows and Linux get **Inter**, bundled
//! under the SIL Open Font License (`assets/Inter.ttf`) — the usual open
//! stand-in for SF Pro. egui's fonts stay behind them in the family list so
//! emoji and anything the font lacks still render.
//!
//! A `.ttf`/`.otf` dropped into `<settings>/fonts/` wins over all of it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui;

/// Inter (SIL Open Font License 1.1), for platforms without SF Pro.
const INTER: &[u8] = include_bytes!("../assets/Inter.ttf");

/// The font that ended up being used, for `RUSTICH_DEBUG`.
pub fn install(ctx: &egui::Context) -> Option<String> {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("fa-solid".into(), Arc::new(egui::FontData::from_static(
        include_bytes!("../assets/fa-solid-900.ttf"),
    )));
    fonts.families.insert(egui::FontFamily::Name("icons".into()), vec!["fa-solid".into()]);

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
    for path in user_fonts() {
        if let Some(font) = read_font(&path) {
            return Some(font);
        }
    }

    // SF Pro is macOS-only, and it is the real thing there.
    if cfg!(target_os = "macos") {
        for path in system_fonts() {
            if let Some(font) = read_font(&path) {
                return Some(font);
            }
        }
    }

    Some(bundled())
}

fn read_font(path: &Path) -> Option<(String, String, Vec<u8>)> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }

    let shown = path.display().to_string();
    Some((format!("ui:{shown}"), shown, bytes))
}

fn bundled() -> (String, String, Vec<u8>) {
    (
        "ui:inter".to_string(),
        "Inter (bundled, SIL OFL)".to_string(),
        INTER.to_vec(),
    )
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
