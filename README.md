# Rustich

A small Twitch player for the desktop. No browser, no Electron, no ads.
Developed and measured on macOS; it builds for Windows and Linux too (see
[Windows](#windows) — that path is untested by me).

It talks to Twitch's public GraphQL API for a playback token, runs a tiny local
HLS proxy that drops the ad segments Twitch stitches into the stream, and hands
the cleaned playlist to [mpv](https://mpv.io), which decodes the video and draws
it straight into the app's own OpenGL window.

Memory, measured on this machine once playback has settled (about a minute in;
it stays flat from there):

| | resident |
| --- | --- |
| empty window, nothing playing | ~122 MB |
| audio only | ~145 MB |
| 720p60 | ~172 MB |
| 1080p60 | ~195 MB |

Roughly 120 MB of that is the window itself — egui plus Apple's OpenGL driver
and the libmpv/ffmpeg code — so it does not go to zero. Everything above it is
decode buffers and the few seconds of look-ahead. A browser tab on `twitch.tv`
usually sits at a gigabyte or more.

## Requirements

- Rust (stable). On Windows that means the MSVC toolchain (the rustup default)
  with Visual Studio Build Tools, which the TLS library's C code needs.
- libmpv, at runtime only — nothing to link against:
  `brew install mpv` on macOS, your distribution's libmpv on Linux, and on
  Windows the DLL that ships in the release zip.

libmpv is loaded at run time, so the project builds on a machine without mpv
installed and simply reports it in the window when you press play.

## Run

```sh
cargo run --release                       # open the player
cargo run --release -- tarik              # open it already watching a channel
cargo run --release -- --probe tarik      # print the variants and the filtered playlist
```

The `--probe` mode is the quick way to check whether a channel is live, what
qualities it offers, and what the proxy serves — without opening a window. It
needs no libmpv at all.

## Windows

Untested by me — I have only run this on macOS. The platform code is there and
CI builds and tests it on `windows-latest`, but expect rough edges.

The CI release already contains libmpv, so there are only two steps:

1. Download `rustich-windows-x64.zip` from
   [Releases](https://github.com/throwin5s/rustich/releases), unzip it.
2. Run `rustich.exe` (or `rustich.exe tarik` to start on a channel).

**The SmartScreen pop-up.** Windows shows "Windows protected your PC" because the
executable is not code-signed — a certificate costs money and needs identity
validation, so it is not signed. Click *More info → Run anyway*, or clear the
mark that downloading put on the file first:

```powershell
powershell -NoProfile -Command "Get-ChildItem -File | Unblock-File"
```

That is all "Unblock" in the file's Properties does. Only a code-signing
certificate (EV certificates skip SmartScreen immediately, ordinary ones need
reputation to build up) makes the warning go away for good. If you get one,
`signtool sign /fd sha256 /f cert.pfx /p <password> rustich.exe` before zipping
is all it takes.

**The console window.** A release build is a GUI app, so no console opens behind
the player. To get console output anyway, use one of the terminal modes —
`rustich.exe --probe tarik`, `rustich.exe --help` or `RUSTICH_DEBUG=1` — which
attach to the terminal you started them from.

Building it yourself instead needs Rust from [rustup.rs](https://rustup.rs) (the
default MSVC toolchain) and Visual Studio Build Tools with the "Desktop
development with C++" workload; `cargo run --release` then works as on macOS,
and libmpv is found next to the executable or on `PATH`.

Hardware decoding becomes D3D11VA there instead of VideoToolbox; if the OpenGL
render context cannot be created the player falls back to mpv's own window, and
the status line says so.

Settings and the last channel are kept in `%APPDATA%\Rustich\config.conf`.

## Using it

- Type a channel name or paste `twitch.tv/<channel>` and press Enter.
- Recent channels are one click away; the last twelve are remembered.
- Space pauses, `F` toggles fullscreen, `M` mutes. In fullscreen the control bar
  only appears when the pointer is near the bottom.
- Settings holds the preferred quality, the ad switch, the volume and an optional
  Twitch OAuth token. Turbo or subscribed accounts get served far fewer ads
  server-side; the token just makes Twitch treat you as that account.

Settings live in `~/Library/Application Support/Rustich/config.conf` on macOS,
`%APPDATA%\Rustich\config.conf` on Windows and `~/.config/rustich/config.conf`
on Linux.

## How the ad skipping works

Twitch puts ads *inside* the HLS playlist, so a plain player would show them even
though it never loads the web player. Following what
[streamlink](https://streamlink.github.io) does, the proxy

- reads the `#EXT-X-DATERANGE` blocks that are classed `twitch-stitched-ad` (or
  whose id starts with `stitched-ad-`) and treats every segment whose
  `#EXT-X-PROGRAM-DATE-TIME` falls inside one of those windows as an ad,
- drops `#EXTINF` segments whose title contains "Amazon", and prefetch segments
  that directly follow an ad,
- splices what is left back together with an `#EXT-X-DISCONTINUITY`, renumbers
  `#EXT-X-MEDIA-SEQUENCE` itself (so dropping segments cannot leave gaps), and
  points every segment URI at the local proxy.

Consequence: at the end of an ad break you jump to the live edge — you will see a
short jump rather than the ads. Ad-free for subscribers is handled by Twitch
itself (see the token setting above); this filter is for everyone else.

## Notes

- Video is embedded through libmpv's OpenGL render API, with libmpv loaded at
  run time (`dlopen` on macOS/Linux, `LoadLibrary` on Windows) so the build has
  no link-time dependency on mpv. Hardware decoding is on (`hwdec=auto-safe`:
  VideoToolbox on macOS, D3D11VA on Windows, VAAPI on Linux).
- If the render context ever fails to be created, the player falls back to mpv's
  own window and says so in the status line.
- Most of the memory above the empty-window floor is mpv's demuxer cache. mpv
  ships with 150 MiB of cache and 50 MiB of seek-back history; `src/mpv.rs` sets
  24 MiB, 0 and 6 seconds of look-ahead instead, which is still a few segments
  ahead. Those three numbers are the knob if you want it smaller or safer on a
  bad connection.
- `RUSTICH_DEBUG=1` prints mpv's state (resolution, position, buffering, whether
  frames are actually being drawn) to stderr once a second.
- Only live channels are supported — no VODs, no clips, no chat, no followed
  list. It is a player, not a client.
