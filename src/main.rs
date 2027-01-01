// On Windows a release build is a GUI app: no console window opens behind the
// player. Debug builds keep their console, and `attach_console` borrows the
// parent terminal again for the modes that print something.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod account;
mod ads;
mod app;
mod auto;
mod awake;
mod chat;
mod chatterino;
mod clock;
mod config;
#[cfg(target_os = "macos")]
mod display_link;
mod fonts;
mod icons;
mod mem;
mod mpv;
mod proxy;
mod stats;
mod sync;
mod theme;
mod toast;
mod twitch;
mod update;
mod util;
mod wifi;

use std::io::{Read, Write};

fn main() -> eframe::Result<()> {
    let mut autoplay = None;
    let mut multi: Option<String> = None;
    let mut probe = None;
    let mut chat = None;
    let mut check = false;
    let mut help = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--probe" => probe = args.next(),
            "--multi" => multi = args.next(),
            "--chat" => chat = args.next(),
            "--check" => check = true,
            "--help" | "-h" => help = true,
            other if !other.starts_with('-') => autoplay = Some(other.to_string()),
            _ => {}
        }
    }

    if help
        || probe.is_some()
        || chat.is_some()
        || check
        || std::env::var_os("RUSTICH_DEBUG").is_some()
    {
        attach_console();
    }

    if help {
        print_help();
        return Ok(());
    }

    if let Some(channel) = probe {
        probe_channel(&channel);
        return Ok(());
    }

    if let Some(channel) = chat {
        chat::probe(&channel, 12);
        return Ok(());
    }

    if check {
        println!("rustich {} — checking GitHub releases", update::current());
        match update::check() {
            Ok(release) => {
                println!("latest release: {}  {}", release.version, release.page);
                println!(
                    "{}",
                    if update::newer(&release.version, update::current()) {
                        "a newer build is available"
                    } else {
                        "this build is up to date"
                    }
                );
                match &release.asset {
                    Some(url) => println!("asset for this platform: {url}"),
                    None => println!("no release asset for this platform (build from source)"),
                }
            }
            Err(err) => println!("could not check: {err}"),
        }
        return Ok(());
    }

    let saved_window = config::Config::load_window();
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size(eframe::egui::vec2(1040.0, 660.0))
        .with_min_inner_size(eframe::egui::vec2(560.0, 420.0))
        .with_title("Rustich");
    // On macOS the window keeps the system's own frame: rounded corners, the
    // shadow, and the three window buttons, with the title bar made
    // transparent so the content runs right up under it. Anywhere else there
    // is no frame at all.
    #[cfg(target_os = "macos")]
    {
        viewport = viewport
            .with_decorations(true)
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false)
            .with_titlebar_buttons_shown(true);
    }
    // Windows keeps its own frame: without it the window has no title bar,
    // no edge to drag for a resize, and no minimize, maximize or close.
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        viewport = viewport.with_decorations(false);
    }
    // The window's own icon (Windows and Linux; on macOS the dock reads the
    // app bundle's). It is compiled in, so the portable folder has it too.
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    if let Some([_, _, width, height]) = saved_window {
        // Let the window manager pick a visible position if the displays changed.
        viewport =
            viewport.with_inner_size(eframe::egui::vec2(width.max(560.0), height.max(420.0)));
    }

    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport,
        ..Default::default()
    };

    let channels: Vec<String> = multi
        .as_deref()
        .map(|list| {
            list.split(',')
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();

    #[cfg(all(windows, not(debug_assertions)))]
    ensure_start_menu_shortcut();

    eframe::run_native(
        "Rustich",
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc,
                autoplay.clone(),
                channels.clone(),
            )))
        }),
    )
}

/// Makes a portable copy show up in Windows Search too: a Start Menu shortcut
/// and the per-user App Paths registration the installer also writes. Only
/// runs when the shortcut is missing, so an installer's own shortcut is left
/// alone and later launches cost nothing.
#[cfg(all(windows, not(debug_assertions)))]
fn ensure_start_menu_shortcut() {
    use std::os::windows::process::CommandExt;

    let Some(appdata) = std::env::var_os("APPDATA") else {
        return;
    };
    let shortcut = std::path::PathBuf::from(appdata)
        .join(r"Microsoft\Windows\Start Menu\Programs\Rustich\Rustich.lnk");
    if shortcut.exists() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(folder) = exe.parent() else {
        return;
    };
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = r#"$ErrorActionPreference='SilentlyContinue'
$group=Join-Path ([Environment]::GetFolderPath('Programs')) 'Rustich'
$null=New-Item -ItemType Directory -Path $group -Force
$shell=New-Object -ComObject WScript.Shell
$shortcut=$shell.CreateShortcut((Join-Path $group 'Rustich.lnk'))
$shortcut.TargetPath=$env:RUSTICH_SHORTCUT_EXE
$shortcut.WorkingDirectory=$env:RUSTICH_SHORTCUT_DIR
$shortcut.IconLocation="$env:RUSTICH_SHORTCUT_EXE,0"
$shortcut.Description='Rustich - ad-free Twitch player'
$shortcut.Save()
$key='HKCU:\Software\Microsoft\Windows\CurrentVersion\App Paths\rustich.exe'
$null=New-Item -Path $key -Force
Set-Item -Path $key -Value $env:RUSTICH_SHORTCUT_EXE
$null=New-ItemProperty -Path $key -Name 'Path' -Value $env:RUSTICH_SHORTCUT_DIR -PropertyType String -Force"#;
    let powershell = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let _ = std::process::Command::new(powershell)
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
        .env("RUSTICH_SHORTCUT_EXE", &exe)
        .env("RUSTICH_SHORTCUT_DIR", folder)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Release builds on Windows are GUI apps, so they have no console of their own.
/// Borrow the terminal that started us when something is going to be printed.
fn attach_console() {
    #[cfg(windows)]
    {
        extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
        }
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn print_help() {
    println!("rustich - a small, ad-free Twitch player");
    println!();
    println!(
        "usage: rustich [channel]          open the player, optionally already watching a channel"
    );
    println!("       rustich --probe <channel>  resolve a channel and show what would be played");
    println!("       rustich --chat <channel>   print a few chat lines and the emotes found");
    println!("       rustich --multi a,b,c      open several channels in a grid, four at most");
    println!("       rustich --check            ask GitHub for the latest release");
    println!();
    println!("The macOS and Windows installers already contain libmpv; a build from");
    println!("source finds it with `brew install mpv`, or next to the executable.");
}

/// Prints what the app would play for a channel: the variants, the playlist the
/// local proxy serves, and a segment fetched back through that proxy.
fn probe_channel(input: &str) {
    let Some(channel) = util::normalize_channel(input) else {
        println!("not a channel name: {input}");
        return;
    };

    println!("resolving {channel} …");
    let variants = match twitch::resolve(&channel, auth_token().as_deref()) {
        Ok(variants) => variants,
        Err(err) => {
            println!("error: {err}");
            return;
        }
    };

    for (index, variant) in variants.iter().enumerate() {
        println!(
            "  [{index}] {:<12} {:>6} kbit",
            variant.label,
            variant.bandwidth / 1000
        );
    }

    let Some(chosen) = variants.first() else {
        println!("no playable variant");
        return;
    };

    let headers = vec![
        (
            "Referer".to_string(),
            "https://player.twitch.tv/".to_string(),
        ),
        ("Origin".to_string(), "https://player.twitch.tv".to_string()),
    ];

    let proxy = match proxy::Proxy::start(chosen.url.clone(), headers, true) {
        Ok(proxy) => proxy,
        Err(err) => {
            println!("error: {err}");
            return;
        }
    };

    let snapshot = proxy.snapshot();
    println!(
        "proxy on 127.0.0.1:{} — live: {}, skipping ads: {}, error: {:?}",
        proxy.port, snapshot.live, snapshot.ad_break, snapshot.error
    );

    let playlist = proxy.playlist();
    let tags: Vec<&str> = playlist
        .lines()
        .filter(|line| line.starts_with('#'))
        .collect();
    let segments: Vec<&str> = playlist
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    println!(
        "served playlist: {} tags, {} segments",
        tags.len(),
        segments.len()
    );
    for tag in tags.iter().take(5) {
        println!("  {tag}");
    }
    if let Some(last) = segments.last() {
        println!("  {last}");
    }

    let (status, body) = http_get(proxy.port, "/playlist.m3u8");
    println!("GET /playlist.m3u8 -> {status}, {} bytes", body.len());

    if let Some(id) = segments.last().and_then(|line| line.rsplit('/').next()) {
        let (status, body) = http_get(proxy.port, &format!("/seg/{id}"));
        println!("GET /seg/{id} -> {status}, {} bytes", body.len());
    }
}

fn http_get(port: u16, path: &str) -> (String, Vec<u8>) {
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return ("connection failed".to_string(), Vec::new());
    };
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return ("write failed".to_string(), Vec::new());
    }

    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 4)
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status = head
        .lines()
        .next()
        .unwrap_or("no status")
        .trim()
        .to_string();
    (status, raw[split..].to_vec())
}

fn auth_token() -> Option<String> {
    let config = config::Config::load();
    if let Some(notice) = config.auth_storage_notice() {
        eprintln!("{notice}");
    }
    if config.auth.trim().is_empty() {
        None
    } else {
        Some(config.auth)
    }
}
