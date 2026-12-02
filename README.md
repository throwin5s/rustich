# Rustich

A small Twitch player for the desktop. No browser, no Electron, no ads, and its
chat shows 7TV, BetterTTV and FrankerFaceZ emotes as pictures like Chatterino
does. It has a tab strip like a browser's, and up to four channels can play side
by side in a grid inside one tab. Developed and measured on macOS; it builds for Windows and Linux too (see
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
cargo run --release -- --multi tarik,xqc  # open it with a grid of two, four at most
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

A window without a title bar gets no border to resize by on Windows, so the app
draws its own: six points along each edge and corner. What that cannot bring back
is Aero Snap — dragging the window into a screen edge to tile it needs the
window's own frame, and there is none.

The window is also cleared in the app's own dark, corner to corner, before any
panel is laid on it, rather than in eframe's translucent grey.

Fullscreen on Windows is this app's own: the window is pinned to the corner of
the monitor, given the monitor's size and put above the taskbar, rather than
handed to the system's borderless fullscreen — which left the top of the screen
to whatever was behind it, a bar across the top of an otherwise fullscreen
picture. A window on a monitor beside the main one still goes to the system,
because only the main monitor's corner is known here. Leaving fullscreen puts
back the size and the place the window had.

Settings and the last channel are kept in `%APPDATA%\Rustich\config.conf`.

## Using it

The window has a tab strip, and a tab is a channel or a grid of them.

- Type a channel name or paste `twitch.tv/<channel>` and press Enter: it opens
  as a tab and starts. The `+` in the strip opens one too, and the recents are a
  click each; the last twelve are remembered, with *Remove* per row.
- The window has no title bar of its own: the strip is the handle. Drag the empty
  part of it to move the window, double click it to make the window big, and the
  `⋯` at its right end is *Minimize*, *Maximize* and *Close*. The edges and
  corners of the window still resize it.
- The strip floats over the picture rather than taking a row of its own, and
  slides away when the pointer is elsewhere — a strip of channel names is the one
  thing here that never changes for hours, and that is what burns into a screen.
  It comes back when the pointer reaches the top of the window, and picking a tab
  brings it down for a moment with the tab scrolled into sight. *Settings · Window
  · Tabs* keeps it down permanently if you would rather have that.
- The tab strip is alive in two small ways: an accent line glides under the tab
  that is showing, and picking a tab fades its picture in over a sixth of a
  second. Both stop asking for frames the moment they land, so a still window
  paints no more than it did before.
- Everything that can be pressed has the hand cursor — tabs, their `×`, the
  buttons in the bar, the picture, the checks in the settings — on macOS and
  Windows alike.
- Tabs are switches, not copies: `Ctrl+Tab` and `Ctrl+Shift+Tab` walk them, the
  `×` on a tab closes it, and closing the last one leaves the home screen. A tab
  that is not showing gives its player back, so ten open tabs are never ten
  decoders — at most four players are alive at once, and a tab you come back to
  keeps its place in the strip and starts again.
- The tabs themselves are remembered: they come back in the strip next time, and
  picking one starts it.
- Space pauses, `F` toggles fullscreen, `M` mutes, and `C`, `S` or `,` pick the
  right column: the chat, the watch time, the settings. A paused picture dims and
  shows a play glyph rather than looking like a stream that froze. Only the
  bar's own *Pause* and *Play* pause it, and Space with them: a click on the
  picture is a click on the window — bringing it to the front, or landing beside
  the bar — and a live stream paused by accident comes back minutes behind. In a
  grid, clicking a picture still gives that tile the sound.
- The shortcuts stay out of the way while a field has the keyboard, so typing a
  token cannot pause or mute anything.
- The controls fade out after three seconds of a still pointer and come back the
  moment it moves, and the heading over the column goes with them; only the
  chat's own lines stay, because they are what is being read. A paused picture
  keeps them up, and so does resting the pointer on the bar or reaching for the
  bottom of the picture — the bottom of the column beside it is reading chat, not
  asking for a bar. A column being open keeps nothing up: the chat used to pin
  the bar over the picture for as long as it was there. On a narrow window they
  wrap onto a second row instead of running off the edge.
- *Settings · Chat · Use Chatterino* hands the chat to Chatterino instead: `C`,
  the bar's *Chat* and the setting open the channel in that client's own window
  (`chatterino -c <channel>`), and this app never draws its column beside it.
  The stream keeps playing while the chat runs in a window of its own — in
  picture-in-picture and fullscreen too — and nothing here joins IRC at all, so
  no memory goes to messages that are shown somewhere else. Chatterino is not
  bundled: chatterino.com, and its Windows installer puts nothing on the `PATH`,
  so the folders an install lands in are looked through, and
  *Settings · Chat · Path* is there for a copy somewhere else. On macOS its app
  bundle is found in `Applications` by name. Asking twice for one channel does
  not open a second window on it.
- *PiP* (or `P`) puts the video in a 420×236 window without a title bar that
  stays on top of everything, in the bottom right: the strip, the column and the
  badge step aside, and a short bar of its own — pause, mute, expand, stop —
  appears when the pointer is over it. Since there is no title bar to grab, drag
  the grip of six dots at the left of those controls to move it. *Expand* or `P`
  puts the window back the size and place it came from, and the window keeps a
  smaller minimum while it is in picture-in-picture so the shrink is not clamped,
  leaves room for a taskbar at the bottom.
- The control bar has a volume slider next to Mute; the value is remembered.
- *Stop* gives a tab's players back but keeps its place in the strip; the `×` on
  the tab closes it for good.
- The window remembers the size and place it was left in, and the home screen
  puts the settings beside the channel list once the window is wide enough for
  both.

## The grid

Up to four channels in one tab: pick them on the home screen from the recents
(one click each) or type them in, then *Watch all*. It is built to stay cheap:

- every tile is capped below the single-channel quality — 720p for two tiles,
  480p for three or four — and a lower setting of your own is kept as it is;
- only the tile with the dot decodes audio at all; the others run with `aid=no`,
  so there are not four audio decoders playing three streams nobody hears;
- each tile is decoded and drawn at the size of its own cell (mpv renders into a
  texture of the cell's size) rather than at the size of the window, so four
  tiles are a quarter of the pixels each, and the arrangement that wastes the
  least picture is the one taken: two tiles sit side by side across a wide
  picture and one above the other in a tall one;
- one column, one chat, one watch-time panel and one settings panel, all for the
  tile in focus, so the emote textures stay one channel's worth;
- four channels is the ceiling, closing a tile drops its mpv instance, and a grid
  that ends up with one channel becomes a channel tab again, at full quality.

Click a tile — or press `1` to `4` — to give it the sound, the chat and the
controls; the tile with the purple edge and the dot is the one you hear. Its `×`
closes that channel, and a channel that ends says `stream ended` with a `reload`
beside it. An empty cell in a three-channel grid is where the fourth goes, and
the bar's *+ Channel* adds one. Watch time counts for the tile in focus, since
that is the one with the sound. *Compact* is a single-channel mode: a 420×236
window of four pictures would be four thumbnails.

## The right column

The chat, the watch time and the settings share one column on the right of the
picture, so no two of them can land on each other or on a tile: `C`, `S` and `,`
(or the bar's buttons) pick which one is open, and picking the open one closes
it. The picture is letterboxed beside the column rather than under it.

- Quality `Auto` starts at 720p and then follows what playback says rather than
  a guess at the link: a picture that plays for eight seconds without a rebuffer
  takes the next step up, up to 1080p, and one that stalls on its buffer gives
  a step back. The proxy's own download rate was that guess, and a handful of
  small live segments never measured a link's headroom — which is why `Auto` sat
  on 720p for the whole evening. The process's memory still has a ceiling
  (700 MB), past which it steps down whatever playback is doing. A variant
  picked by hand is kept across reloads, and a grid's cap is left behind when
  the grid becomes one channel.
- The bar has the same choice while a stream plays: `Auto` at the top of the
  quality selector, with the variant it settled on beside it, and the stream's
  own qualities under it. Picking one of those pins that tab (or that tile) to
  it, and picking `Auto` again hands it back.
- Settings holds the preferred quality, the ad switch, the chat switches, whether
  Chatterino is the chat and where it is, whether the tab strip hides itself,
  the volume and an optional Twitch OAuth token. Turbo or subscribed accounts get
  served far fewer ads server-side; the token just makes Twitch treat you as that
  account. Every row lines up the same way, so the panel reads as a list rather
  than as four different layouts stacked on top of each other.
- A different quality brings every open stream back on the new variant; the ad
  switch applies on the next playlist reload; volume and chat switches take
  effect at once. The settings are the same ones the home screen shows, so
  nothing has to be stopped to change them.

The window is dark and has no title bar; the cards and panels inside it keep
their soft rounding, and Twitch purple sits on the one button a screen is for,
with the platform's own UI font behind it — no skin, no theme setting to fiddle
with. The greys are picked so the small type clears the contrast a reader
needs, and there is one size and one radius scale rather than one per screen.

- The `Stats` screen draws watch time as a bar chart, with the channels behind
  it listed longest first, over `Today` (hour by hour), `Week` (the last seven
  days), `Month` (the last thirty), `Year` (the last twelve months) or `All`
  (everything recorded). A scale line over the chart says what the tallest bar
  comes to and whether a bar is an hour, a day or a month. Hover a bar for its
  figure, and every row has an *Open* button that opens it as its own tab.
  *Reset all* asks before it deletes anything. While watching, `S` or the bar's
  *Stats* button opens the same panel in the right column — the stream keeps
  playing beside it, and in a grid it counts the channel with the dot.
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

The chat is the right column, shared with the watch time and the settings, so it
never floats over the picture and nothing can land on top of it; `C` or its `×`
puts it away. One chat is kept per channel, three at a time, so switching tabs
or tiles back and forth does not rejoin IRC or fetch the emotes again. Each line
carries the time it arrived and the author's role (`HOST`, `MOD`, `VIP`, `SUB`),
and a name colour too dark to read on that panel is lifted until it is.
Scrolling up through the log stops it following new lines, so the next one
cannot pull the panel out from under what you are reading; scrolling back to the
bottom starts that again. A grid shows the chat of the tile with the dot.

Emotes come from 7TV, BetterTTV and FrankerFaceZ, both the global sets and the
channel's own, with the channel's winning when a name collides; Twitch's own
emotes are picked up from each message's `emotes` tag. Pictures are fetched when
an emote first appears and cached as textures (at most 400, 200 messages kept,
the last 80 drawn). Animated emotes actually animate: every frame is decoded into
one texture and shown through a moving window, up to 48 frames per emote and 60
animated emotes at a time; animated ones are fetched at 1x, which keeps all of
that to a few MB. If a picture has not arrived yet the word is shown.

New chat lines fade in where they land, over about a fifth of a second, and only
the newest eight do: a busy chat is twenty lines a second, and a screenful of
lines each sliding up into place is what makes that feel like stuttering. Nothing
moves but their opacity, so the lines above never shift and each row is laid out
once. A burst (joining a chat, switching channels) starts its lines a little
apart, but never more than a fifth of a second in total. Settings has a switch
for each: *Emotes · Animate them* (the frames) and *New lines · Fade in* (the
arrival).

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
  own window and says so under the tab strip. One channel draws straight into
  the window; a tile of a grid (and a channel beside the right column) draws
  into a texture its own size, which is copied into place, so four pictures cost
  a quarter of the pixels each.
- A tab that is not showing, and beyond the fourth one that is, gives its mpv
  instance back: opening ten tabs costs the same as four, and picking a cold tab
  starts it again. Its chat stays for the last three channels.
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
  buffering, whether frames are actually being drawn, the memory this process
  holds and the watch time counted for the channel) to stderr once a second.
- A window in the background asks for one frame every 250 ms instead of as fast
  as it can paint, so a minimised or hidden player does not spin the CPU. Every
  tab does the same, and the window only repaints when one of its pictures has a
  new frame.
- A multi view adds one mpv instance per tile, so the empty-window floor is
  shared but each tile brings its own decode buffers — that is why its tiles are
  capped at 720p or 480p and why the ones out of focus have no audio track. The
  memory table above is for one channel; `RUSTICH_DEBUG=1` prints the tile
  count with everything else if you want to measure a grid.
- The display no longer sleeps mid-stream. libmpv draws through the render API,
  so it never creates a player window and never runs mpv's own keep-awake logic;
  the app now holds one itself while something plays — `SetThreadExecutionState`
  on Windows, `caffeinate -d -i -w <pid>` on macOS, tied to the process so it
  cannot outlive the player.
- Stopping a stream or closing its tab used to take the whole app down. Two
  things did it: the player was destroyed without giving its mpv render context
  back first, which mpv calls undefined behaviour, and the frame that was on the
  screen at that moment still held a paint callback for the player that was gone.
  Now the render context is freed before the core it belongs to, a callback that
  outlives its player finds nothing to draw, and a player is let go at the start
  of the next frame rather than in the middle of the one that asked for it.
- Only live channels are supported — no VODs, no clips, no followed list. It is
  a player, not a client.
