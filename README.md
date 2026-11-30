# Rustich

A small Twitch player for the desktop. No browser, no Electron, no ads, and its
chat shows 7TV, BetterTTV and FrankerFaceZ emotes as pictures like Chatterino
does. Developed and measured on macOS; it builds for Windows and Linux too (see
[Windows](#windows) — that path is untested by me).

It talks to Twitch's public GraphQL API for a playback token, runs a tiny local
HLS proxy that drops the ad segments Twitch stitches into the stream, and hands
the cleaned playlist to [mpv](https://mpv.io), which decodes the video and draws
it straight into the app's own OpenGL window. Chat is a socket and a parser, not
a web view.

Memory, measured on this machine once playback has settled (about a minute in;
it stays flat from there):

| | resident |
| --- | --- |
| empty window, nothing playing | ~122 MB |
| audio only | ~145 MB |
| 720p60 | ~172 MB |
| 1080p60 | ~195 MB |
| 1080p60 with chat open | ~220 MB |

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
- Space pauses, `F` toggles fullscreen, `M` mutes, `C` shows or hides the chat,
  `S` opens the watch-time panel over the stream, `P` shrinks it into a corner.
- *PiP* (or `P`) puts the video in a 420×236 window without a title bar that
  stays on top of everything, in the bottom right: the chat, the badge and the
  panels step aside, and the controls appear when the pointer is over it. Since
  there is no title bar to grab, drag the `:::` grip at the left of those controls
  to move it. *Expand* or `P` puts the window back the size and place it came
  from, and the window keeps a smaller minimum while it is in picture-in-picture
  so the shrink is not clamped, leaves room for a taskbar at the bottom.
- The control bar has a volume slider next to Mute; the value is remembered.
- `Tab` switches to the next recent channel and `Shift+Tab` to the previous one.
  Switching reuses the same player, so memory stays where it was.
- Quality `Auto` starts at 720p and then follows the connection: the proxy
  measures how fast segments actually download and steps the variant up (to
  1080p on a good line) or down (when it cannot keep up).
- Settings holds the preferred quality, the ad switch, the chat switches, the
  volume and an optional Twitch OAuth token. Turbo or subscribed accounts get
  served far fewer ads server-side; the token just makes Twitch treat you as that
  account.
- The same settings open over the stream with `,` or the bar's *Settings* button,
  so nothing has to be stopped to change them. A different quality brings the
  stream back on the new variant; the ad switch applies on the next playlist
  reload; volume and chat switches take effect at once.

The window is dark and softly rounded, with Twitch purple on whatever you press
and the platform's own UI font — no skin, no theme setting to fiddle with.

- The `Stats` tab draws watch time as a bar chart, with the channels behind it
  listed longest first, over `Day` (today, hour by hour), `Week` (the last seven
  days), `Month` (the last thirty), `Year` (the last twelve months) or `All`
  (everything recorded). Hover a bar for its figure, and every row has a `watch`
  button. While watching, `S` or the bar's *Stats* button opens the same panel
  over the video — the stream keeps playing behind it.
- What counts is mpv's own playback position advancing, so a pause, a rebuffer or
  a stalled connection adds nothing by itself, and a jump to the live edge after
  an ad break cannot add time that was not watched.
- Time is kept per hour and per day in your own time zone, so "today" is your day
  and not a UTC one: the last two weeks of hours are kept and also folded into
  the day they belong to, and days are kept for good. A `stats.conf` written by
  an older version counts as today rather than being thrown away.

Settings live in `~/Library/Application Support/Rustich/config.conf` on macOS,
`%APPDATA%\Rustich\config.conf` on Windows and `~/.config/rustich/config.conf`
on Linux.

## Updates

Rustich asks this repository's releases for a newer build on launch — Settings
has a switch for that and a *check now* button, and `rustich --check` prints the
same thing from a terminal. The repository is public, so the check needs no
token and no sign-in.

On Windows the update installs itself: it downloads `rustich-windows-x64.zip`,
then hands it to a small script that unpacks it once the app has exited and
starts the new build — a running `rustich.exe` cannot be replaced from inside
itself. On macOS and Linux the releases carry no binary, so the check only tells
you; *release page* opens the download and you rebuild from source.

## Fonts

macOS renders with **SF Pro**, taken from the system at
`/System/Library/Fonts/SFNS.ttf` — nothing is redistributed.

SF Pro exists nowhere else, and Apple's licence allows it only on Apple
platforms and forbids shipping it with an application, so it cannot be bundled
in these releases (the repository is public, so that would be redistributing it).
Windows and Linux therefore get **Inter**, bundled under the SIL Open Font
License (`assets/Inter.ttf`, licence in `assets/Inter-LICENSE.txt` and in the
release zip), which is the usual open stand-in for SF Pro — same tall x-height
and tight spacing, close enough that most people do not spot the swap.

A font you drop into `<settings>/fonts/` still beats both:
`%APPDATA%\Rustich\fonts` on Windows,
`~/Library/Application Support/Rustich/fonts` on macOS and
`~/.config/rustich/fonts` on Linux — any `.ttf` or `.otf` there becomes the UI
font, alphabetically first if there are several. That is the only way to get
real SF Pro on Windows, and it needs a copy you are licensed to use.

## Chat and emotes

Chat is Twitch's IRC endpoint on port 6667, joined anonymously and read-only —
no token, no WebSocket, no OAuth. That means you can read chat but not type in
it; sending needs your account's token and is not implemented.

Emotes come from 7TV, BetterTTV and FrankerFaceZ, both the global sets and the
channel's own, with the channel's winning when a name collides; Twitch's own
emotes are picked up from each message's `emotes` tag. Pictures are fetched when
an emote first appears and cached as textures (at most 400, 200 messages kept,
the last 80 drawn). Animated emotes actually animate: every frame is decoded into
one texture and shown through a moving window, up to 48 frames per emote and 60
animated emotes at a time; animated ones are fetched at 1x, which keeps all of
that to a few MB. If a picture has not arrived yet the word is shown.

New chat lines are pushed up into place: each one is drawn a row below its slot
and a few pixels to the right, then rises and fades in over about a fifth of a
second while the lines above move up once, not frame by frame. A burst (joining a
chat, switching channel) cascades in one line after another instead of starting
together. Settings has a switch for each: *Animate chat emotes* (the frames) and
*Fade in new chat lines* (the arrival).

`rustich --chat tarik` prints a few lines and the emote sets from a terminal,
without opening a window — the quickest way to tell chat apart from a stream
problem.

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
- Playback hitches had three causes, all fixed: the proxy used to hold its lock
  while it fetched the playlist (so a segment request could wait behind a
  network round trip), the look-ahead was 6 seconds, and mpv's properties were
  read 120 times a second from the frame path. Now the fetch happens outside the
  lock, the look-ahead is 12 seconds, and state is polled four times a second.
- Watch time was under-counting by half before: it compared each step of mpv's
  position with the time since the last frame of the UI, but mpv moves that
  position once per decoded frame, at 60 Hz, while the window paints faster than
  that — so every other frame's worth was thrown away. Each step may now be up to
  two seconds (a jump to the live edge is still capped), and the totals are
  written every five seconds, on a channel change and on the way out instead of
  every twenty.
- `RUSTICH_DEBUG=1` prints the UI font, and mpv's state (resolution, position,
  buffering, whether frames are actually being drawn, and the watch time counted
  for the channel) to stderr once a second.
- A window in the background asks for one frame every 250 ms instead of as fast
  as it can paint, so a minimised or hidden player does not spin the CPU.
- The display no longer sleeps mid-stream. libmpv draws through the render API,
  so it never creates a player window and never runs mpv's own keep-awake logic;
  the app now holds one itself while something plays — `SetThreadExecutionState`
  on Windows, `caffeinate -d -i -w <pid>` on macOS, tied to the process so it
  cannot outlive the player.
- Only live channels are supported — no VODs, no clips, no followed list. It is
  a player, not a client.
