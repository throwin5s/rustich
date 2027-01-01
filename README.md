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

## Install

Releases carry a double-click installer for each platform, and each one already
contains libmpv: no Homebrew, no Rust, nothing else to install first.

**macOS 15 or newer, Apple Silicon.** Open `Rustich-macos-arm64.dmg` and drag
*Rustich* onto *Applications*. The build is signed ad hoc rather than notarised,
so the first launch needs right-click → *Open*, or — on macOS 15 and later,
which hides that shortcut — *System Settings → Privacy & Security → Open
Anyway*. `xattr -dr com.apple.quarantine /Applications/Rustich.app` does the
same from a terminal. There is no Intel build in the releases yet.

**Windows 10/11 (x64).** Run `Rustich-windows-x64-setup.exe`. It installs for
the current user only — no administrator prompt — into
`%LOCALAPPDATA%\Programs\Rustich`, with a Start-menu shortcut, an optional
desktop one and an uninstaller in *Settings → Apps*. The zip beside it is the
portable folder, and the file the built-in updater downloads.

Neither installer is code-signed, so each platform asks once: SmartScreen before
the Windows setup runs (see [Windows](#windows)), Gatekeeper on the app's first
launch (right-click above).

## Requirements

- Rust (stable). On Windows that means the MSVC toolchain (the rustup default)
  with Visual Studio Build Tools, which the TLS library's C code needs.
- libmpv, at runtime only — nothing to link against. The installers carry it;
  a build from source wants `brew install mpv` on macOS, your distribution's
  libmpv on Linux, and on Windows a DLL next to `rustich.exe`.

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

The interface is the same as on macOS: the same Watch, Stats and Settings
screens, the same player bar, and the same tab strip. Two things follow the
platform: the title bar is the standard Windows one, and the text uses the
bundled Inter font instead of Apple's SF Pro.

Releases carry a per-user installer, and it already contains libmpv:

1. Download `Rustich-windows-x64-setup.exe` from
   [Releases](https://github.com/throwin5s/rustich/releases) and run it. It
   installs into `%LOCALAPPDATA%\Programs\Rustich` without an administrator
   prompt, creates a **Rustich** Start-menu folder and shortcut, registers
   *App Paths*, and adds an entry in *Settings → Apps*. Press Windows and type
   **Rustich** to find and launch it.
2. The zip beside it is the portable folder: unzip it anywhere and run
   `rustich.exe` (or `rustich.exe tarik` to start on a channel). It is also the
   file the built-in updater downloads. On first launch the portable copy adds
   the same Start-menu shortcut and registration, so Windows Search finds it
   too.

**The SmartScreen pop-up.** Windows shows "Windows protected your PC" because the
installer and the executable are not code-signed — a certificate costs money and
needs identity validation, so they are not signed. Click *More info → Run anyway*,
or clear the mark that downloading put on the file first:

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
  as a tab and starts. **New tab** opens a channel too. Recent channels on the
  home screen are chips: click one to open it, click its **×** to forget it, or
  **Clear** to empty the list after it asks.
- **Past broadcasts** on the home screen lists a channel's recent streams: type
  the channel and select **Show VODs**, then **Watch**. A past broadcast opens
  in its own tab with a seek bar, **-10 s** and **+10 s**. Its tab is called
  `<channel> · VOD`, it is not restored next time, and changing quality keeps
  the place in the broadcast. Chat replay is not available: the Chat panel says
  so instead of joining the live chat. Watch time still counts for the channel.
- The top of the Watch screen previews the last three channels watched, each
  playing muted at 720p or below in a small player, since it is only a
  thumbnail. A click opens the channel, and they run only while that screen is
  showing: opening a tab or switching to Stats or Settings lets them go.
- The window has no frame of its own. On macOS the red, yellow and green
  buttons sit over the top-left of the strip, which starts after them, and
  dragging the strip's empty space moves the window; elsewhere the strip is
  still the handle. Picture-in-picture keeps its own title bar.
- The tab strip stays visible in a normal window. In fullscreen, you can set it
  to hide and move the pointer to the top of the window to show it again.
- The top strip is one quiet toolbar the height of the window's own buttons:
  Home and new-tab icon buttons, the tabs as pills with the showing one marked,
  and any short status note at the right. Picking a tab still fades its picture
  in over a sixth of a second and stops asking for frames the moment it lands,
  so a still window paints no more than it did before.
- Everything that can be pressed has the hand cursor — tabs, their **Close**
  buttons, the buttons in the bar, the picture, the checks in the settings — on macOS and
  Windows alike.
- Tabs are switches, not copies: `Ctrl+Tab` and `Ctrl+Shift+Tab` walk them, the
  **Close** on a tab closes it, and closing the last one leaves the home screen. A tab
  that is not showing gives its player back, so ten open tabs are never ten
  decoders — at most four players are alive at once, and a tab you come back to
  keeps its place in the strip and starts again.
- The tabs themselves are remembered: they come back in the strip next time, and
  picking one starts it.
- **Home** in the tab strip takes you back to the channel picker without closing
  your tabs.
- **Go live** in the bar (and in picture-in-picture), or `L`, brings the picture
  to the real stream's newest moment. Live playback uses one continuous stream
  stitched from Twitch's segments, so there are no HLS segment waits between
  them and the picture plays well under a second behind the broadcast, with a
  small buffer that keeps ordinary network jitter from turning into a rebuffer.
  **Go live** reconnects at the next live boundary when the picture has fallen
  behind; a live stream also does this by itself after a rebuffer or when
  playback resumes from a pause, while the pause itself is left where it is.
  The line under the strip says when there was nothing to skip.
- Space pauses, `F` toggles fullscreen, `M` mutes, and `C`, `S` or `,` pick the
  right column: the chat, the watch time, the settings. A paused picture dims and
  shows a play glyph rather than looking like a stream that froze. Only the
  bar's own *Pause* and *Play* pause it, and Space with them: a click on the
  picture is a click on the window — bringing it to the front, or landing beside
  the bar — and a click on a live stream no longer pauses it by accident (which
  used to leave it behind). In a grid, clicking a picture still gives that tile
  the sound.
- The shortcuts stay out of the way while a field has the keyboard, so typing a
  token cannot pause or mute anything.
- Player controls fade away when you are not using them, in a window as much as
  in fullscreen: they are there while the pointer moves over the picture, rest in
  the strip along its bottom where the bar lives, or a picture is paused, and
  they come back the moment the pointer returns to the picture. Moving the pointer
  to the chat beside it is not using them. They wrap at narrow widths. The channel
  badge stays in a window; fullscreen hides it with the controls. The chat heading
  and **Close chat** stay visible.
- *Settings · Chat · Use Chatterino* hands the chat to Chatterino instead: `C`,
  the bar's *Chat* and the setting open the channel in that client's own window
  (`chatterino -c <channel>`), and this app never draws its column beside it.
  The stream keeps playing while the chat runs in a window of its own — in
  picture-in-picture and fullscreen too — and nothing here joins IRC at all, so
  no memory goes to messages that are shown somewhere else. Chatterino is not
  bundled: chatterino.com, and its Windows installer puts nothing on the `PATH`,
  so the folders an install lands in are looked through, and
  *Settings · Chat · Path* is there for a copy somewhere else. On macOS its app
  bundle is found by macOS, and *Path* takes a `.app` bundle or an executable.
  While a chat Rustich opened is still running, asking
  for the same channel does not open a second window. You can reopen it after
  closing it.
- **Picture-in-picture** (or `P`) shrinks the video to a 420×236 window that
  stays on top without moving it to another display. Drag the title bar to move
  it. **Expand** or `P` restores the previous window size and position.
- The control bar is one row of icon buttons — play/pause, **Go live** (or
  -10 s / +10 s on a past broadcast), mute with a volume slider, chat, watch
  time, settings, fullscreen and the **More** menu — each with its shortcut in
  a tooltip. The volume is remembered.
- **Stop playback** keeps the tab in the strip. **Close** removes the tab.
- The app remembers the window size. The system picks a visible position on
  launch. Open **Settings** from Watch or the player's **More** menu.

## The grid

Up to four channels in one tab: pick them on the home screen from the recents
(one click each) or type them in, then choose **Watch grid**. It is built to stay cheap:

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
controls; the tile with the purple edge and the dot is the one you hear. Its
**Remove** closes that channel, and a channel that ends says `stream ended` with a `reload`
beside it. An empty cell in a three-channel grid is where the fourth goes, and
the bar's *+ Channel* adds one. Watch time counts for the tile in focus, since
that is the one with the sound. **Picture-in-picture** is for a single channel:
a 420×236 window of four pictures would be four thumbnails.

## The right column

The chat, the watch time and the settings share one column on the right of the
picture, so no two of them can land on each other or on a tile: `C`, `S` and `,`
(or the bar's buttons) pick which one is open, and picking the open one closes
it. The picture is letterboxed beside the column rather than under it.

- Quality `Auto` starts at 720p and then follows what playback says rather than
  a guess at the link: a picture that plays half a minute without a rebuffer
  takes the next step up, up to 1080p, and one that stalls on its buffer gives
  a step back. The proxy's own download rate was that guess, and a handful of
  small live segments never measured a link's headroom — which is why `Auto` sat
  on 720p for the whole evening. A step reopens the player, and a player that
  has just opened is filling its first buffer rather than failing to keep up, so
  the first dozen seconds are not read, a stall has to last, and the variant
  that stalled is left out of reach for four minutes. Without that the picture
  answered its own step-down by stalling again, and walked itself down a
  quality at a time. The process's memory still has a ceiling
  (700 MB), past which it steps down during playback. Reloading keeps the
  current quality, including a variant picked by hand or an Auto choice.
  A grid's cap is left behind when
  the grid becomes one channel.
- The bar has the same choice while a stream plays: `Auto` at the top of the
  quality selector, with the variant it settled on beside it, and the stream's
  own qualities under it. Picking one of those pins that tab (or that tile) to
  it, and picking `Auto` again hands it back.
- Settings holds the preferred quality, the ad switch, the chat switches, whether
  Chatterino is the chat and where it is, whether the tab strip hides in
  fullscreen, the volume and an optional Twitch OAuth token. Turbo or subscribed accounts get
  served far fewer ads server-side; the token just makes Twitch treat you as that
  account. Every row lines up the same way, so the panel reads as a list rather
  than as four different layouts stacked on top of each other.
  On macOS and Windows, Rustich saves the token in Keychain or Credential
  Manager. It moves an old token out of `config.conf` only after the system
  store accepts it. If the store is locked or not available, Rustich keeps the
  old token and reports the problem under Account. New token changes that
  cannot be saved last only until Rustich closes. Linux has no credential store
  integration: new tokens last for the session, and an old token stays in
  `config.conf` until you clear the Token field. On macOS and Windows, if the
  two stores have different tokens, Rustich uses the system token and keeps the
  old one until you save a change in the Token field. Copies of an old
  `config.conf` may still contain the token; revoke it if a copy was exposed.
- A different quality brings every open stream back on the new variant; the ad
  switch applies on the next playlist reload; volume and chat switches take
  effect at once. The settings are the same ones the home screen shows, so
  nothing has to be stopped to change them.

The app is dark; the cards and panels inside it keep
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

## Sync

Settings, favorites, recent channels and watch time can stay the same on more
than one device. **Settings · Sync** has two ways to do it; pick one on every
device.

### Wi-Fi sync (same network)

This works like Rustga's device sync: no account, no server, no cloud drive.
The devices talk to each other directly while both are open on the same Wi-Fi.

1. On the first device, turn on **Sync over Wi-Fi on this network** and select
   **Show a 6-digit code**.
2. On the second device, turn on the same switch, type the 6-digit code, and
   select **Link**.

The code works for two minutes and one pairing. Keep it private: anyone on the
same network who types it can sync with that device. Five wrong codes cancel
it; show a new one to try again. After pairing, a device that typed the code
says **Paired with <name>** and syncs about every three seconds, and when you
select **Sync now** or change something. The device that showed the code waits
for its paired devices. **Leave** forgets the pairing on that device; local
settings, favorites and watch time stay.

Both devices need to allow Rustich on the local network: on macOS, allow the
Local Network prompt (or *System Settings → Privacy & Security → Local
Network*); on Windows, allow Rustich through Windows Firewall when asked. The
UDP broadcast that finds the device with the code uses port 47617, and the
sync connection uses TCP 47617.

Wi-Fi sync is encrypted. At pairing, the two devices make a one-time secret
with an X25519 key exchange and mix it with the 6-digit code to make the
pairing keys. A device on the Wi-Fi that does not know the code cannot read or
change the pairing. Pairing then gives both devices the same random 256-bit
group key, and every sync message is encrypted and checked with AES-256-GCM
using keys made from that group key. The small UDP messages that find the other
device carry no code and no sync data, and the Twitch token never goes into the
sync document. A device that knows the code while it is shown can pair, so keep
the code to yourself.

### Folder sync

Turn on **Sync through a shared folder** on each device and type the same
folder path into **Folder** on all of them. The folder must copy between the
devices: OneDrive, Dropbox, Google Drive, a network share, a USB stick carried
between computers, or any folder kept in sync by a tool of your own. The folder
must already exist. Paths starting with `~/` are read from your home folder.

Rustich keeps one file there, `rustich-sync.json`:

- settings (quality, volume, mute, ads, chat animation, tab hiding, live
  alerts, updates and debug menu), each with the time it was last changed, so
  the newest change wins; a device that turns sync on takes the file's values
  the first time instead of overwriting them with its own defaults;
- favorites and recent channels, with a removal remembered as well as an
  addition, so removing a favorite or recent channel on one device removes it
  on the others;
- watch time per device. Each device publishes its own totals and every device
  shows the sum, so two devices watching at once add up instead of replacing
  each other. **Reset all** on the Stats screen clears this device's own record;
  other devices keep theirs until they are reset too.

Both ways use the same merge rules. The Twitch token, the Chatterino path, the
Twitch client ID, open tabs, the grid list and the window size stay on each
device. Folder sync runs about every twenty seconds and at once after a change;
its file is plain JSON in your cloud drive, so anyone who can open that folder
can read it. Without Wi-Fi sync or a shared folder nothing is sent anywhere,
and both are off by default. The Settings panel shows whether the last sync
worked and when.

## Updates

Rustich asks this repository's releases for a newer build on launch — Settings
has a switch for that and a *check now* button, and `rustich --check` prints the
same thing from a terminal. The repository is public, so the check needs no
token and no sign-in.

When a newer build is found, an **Update** button appears in the strip and the
Settings panel shows the version. On Windows the update installs itself: it
downloads `rustich-windows-x64.zip` with progress, checks the download against
the release's size, SHA-256 checksum and zip structure, then hands it to a
small script that unpacks it into a staging folder once the app has exited,
verifies `rustich.exe` is there, replaces the files, refreshes the Start-menu
shortcut and App Paths entry, and starts the new build — a running
`rustich.exe` cannot be replaced from inside itself. On macOS it downloads the disk image and opens it, then quits, because
the copy in Applications cannot be replaced while it runs: drag the new app over
and the update is done. On Linux the releases carry no binary, so the check only
tells you; *release page* opens the download and you rebuild from source.

## Packaging

The two installers live in [`packaging/`](packaging) and are published by
[`.github/workflows/build.yml`](.github/workflows/build.yml) on a push to main:

- `bash packaging/macos/make-dmg.sh` builds `dist/Rustich.app` and
  `dist/Rustich-macos-<arch>.dmg`. It takes libmpv from Homebrew and copies
  libmpv and every library it loads into the bundle, pointing their install
  names at `@loader_path` so the Mac the app lands on needs no Homebrew. Then it
  signs the bundle ad hoc, because there is no certificate in this repository.
- `packaging/windows/rustich.iss` is an Inno Setup 6 script. It installs the
  `package/` folder the workflow stages, for the current user; Inno Setup is
  preinstalled on GitHub's Windows runners, so CI needs nothing extra. The
  libmpv DLL has to be in that folder or the compiler stops, which is
  deliberate: an installer without the player is not worth shipping.

The minimum macOS in the bundle is read from the libraries it copies rather
than guessed, because Homebrew builds each one for the macOS that built it; that
is also why the release job runs on `macos-15` rather than `macos-latest`, so
the disk image it publishes opens on more than the newest Mac. A build made on a
newer Mac will say so in its own `Info.plist`.

`cargo build --release` on its own still produces a plain binary that finds a
system libmpv; only the installers carry one.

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

The player and navigation icons are drawn from **Font Awesome Free 6.7.2 Solid**,
bundled as a font (`assets/fa-solid-900.ttf`, licence in
`assets/FontAwesome-LICENSE.txt`), so they render the same on every platform.

A font you drop into `<settings>/fonts/` still beats both:
`%APPDATA%\Rustich\fonts` on Windows,
`~/Library/Application Support/Rustich/fonts` on macOS and
`~/.config/rustich/fonts` on Linux — any `.ttf` or `.otf` there becomes the UI
font, alphabetically first if there are several. That is the only way to get
real SF Pro on Windows, and it needs a copy you are licensed to use.

## Chat and emotes

For Twitch’s own interface, enable **Settings → Chat → Official Twitch chat in browser**. Press **C** or click Chat on a live stream to open the focused channel’s popout. Sign in to Twitch and enable the 7TV extension in your default browser. This uses your browser account, not Rustich’s sign-in.

Rustich shows the channel's real Twitch chat without asking you to sign in. To
post from your account, select **Sign in with Twitch** in Chat or on the Watch
screen. Open the Twitch link and approve access in your browser. Sign-in lasts
until you close Rustich or sign out. It is separate from the optional playback token.

**Live now** shows your Twitch follows and your Rustich favorites, with the live
channels first and the rest under **Other channels**. Select a channel to watch
it. Open **Channel actions** to save or remove a Rustich favorite, or to follow
or unfollow on Twitch. Select **Refresh status** after you change follows.
Favorites stay saved if you sign out, but live status needs sign-in.

While Rustich is open, a channel you follow or saved as a favorite going live
shows a toast over the window — top right unless **Settings · Live alerts** puts
it in another corner or the middle. It expands from a slim bar, plays a short
chime, and opens the channel when clicked. The same settings switch the toast
and its sound off, and **Test alert** shows one with the position and sound
picked. Under **Settings · Debug** a test alert can name any
channel, play the chime by itself, clear the alerts on screen, or check live
status now; **Show while watching** keeps a **Debug** menu in the tab strip
while a tab is open, and stays on next time Rustich starts. No notification permission is asked: Rustich paints the toast itself,
so it also shows in fullscreen, and notices only arrive while the app is running.

For builds without a Twitch app ID, register a **Public** app in the [Twitch
Developer Console](https://dev.twitch.tv/console/apps). Enter its Client ID under
**Set up Twitch sign-in**, or set `RUSTICH_TWITCH_CLIENT_ID` before building or
running Rustich. For release builds in GitHub Actions, use a repository variable
with the same name. Do not use a Client Secret.

The chat is the right column, shared with the watch time and the settings, so it
never floats over the picture and nothing can land on top of it; `C` or
**Close chat** puts it away. One chat is kept per channel, three at a time, so switching tabs
or tiles back and forth does not rejoin IRC or fetch the emotes again. Each line
carries the time it arrived, the author's badges and their name in the colour
Twitch gives it. Badges are small filled pills in their own colours rather than
words the size of the message — `HOST`, `MOD`, `VIP`, `SUB`, `PRIME`, `BITS`,
`ARTIST`, `STAFF` — with the months behind a subscriber's shown on hover, and
the name after them is one galley, so the colon sits against it and the panel
keeps a column of names however long they are. Someone on 7TV with a badge of
their own carries that too, fetched when their name is first seen. A `/me` line
is drawn in the speaker's colour instead of as a sentence. The line under the
pointer lightens, so it is easy to keep your place in a chat that will not stop
moving, and the time sits in a column of its own so the names line up down the
panel. A long message wraps under its own name instead of back to the edge, an
emote is a little larger than the text around it, and a name colour too dark to
read on that panel is brightened along its own hue until it is — a red name
stays red rather than washing out to pink, and a name Twitch sent no colour for
is given one from the same palette Twitch uses for those, by a hash of the
person, so it stays the same colour from one line to the next. The channel's
name heads the panel with a dot while the socket is up, a hairline under it, and
the log scrolling on its own from the bottom; each channel keeps its own place
in the log.
Scrolling up through the log stops it following new lines, so the next one
cannot pull the panel out from under what you are reading; scrolling back to the
bottom starts that again. A grid shows the chat of the tile with the dot.

Emotes come from 7TV, BetterTTV and FrankerFaceZ, both the global sets and the
channel's own, with the channel's winning when a name collides; Twitch's own
emotes are picked up from each message's `emotes` tag. Pictures are fetched when
an emote first appears and cached as textures (at most 400 of them and 200
badges, 200 messages kept, the last 80 drawn). Animated emotes actually animate: every frame is decoded into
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
- drops `#EXTINF` segments whose title contains "Amazon", and turns
  `#EXT-X-TWITCH-PREFETCH` entries into ordinary segments so mpv can use the
  same live edge as Twitch's low-latency player,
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
  own window and says so in the tab strip. One channel draws straight into
  the window; a tile of a grid (and a channel beside the right column) draws
  into a texture its own size, which is copied into place, so four pictures cost
  a quarter of the pixels each.
- A tab that is not showing, and beyond the fourth one that is, gives its mpv
  instance back: opening ten tabs costs the same as four, and picking a cold tab
  starts it again. Its chat stays for the last three channels.
- Most of the memory above the empty-window floor is mpv's demuxer cache. mpv
  ships with 150 MiB of cache and 50 MiB of seek-back history; `src/mpv.rs` sets
  32 MiB, 0 and 12 seconds of look-ahead instead, which is still a few segments
  ahead. Those three numbers are the knob if you want it smaller or safer on a
  bad connection.
- Playback hitches had three causes, all fixed: the proxy used to hold its lock
  while it fetched the playlist (so a segment request could wait behind a
  network round trip), the look-ahead was 6 seconds, and mpv's properties were
  read 120 times a second from the frame path. Now the fetch happens outside the
  lock, the look-ahead is 12 seconds, and state is polled four times a second.
- The proxy no longer waits on Twitch while mpv waits on the proxy: a thread of
  its own refreshes the playlist four times a second and a failed fetch leaves
  the last good playlist in place rather than ending the stream. Twitch's
  `#EXT-X-TWITCH-PREFETCH` entries — the segments being produced right now,
  announced before they exist on the CDN — are pulled ahead into slots as the
  bytes arrive, and the local `/live.ts` endpoint stitches the kept segments
  into one continuous MPEG-TS stream starting at the next live boundary. A
  continuous stream has no segment boundary for mpv's HLS demuxer to wait on,
  and with `cache-pause` turned off for live playback mpv plays the bytes as
  they arrive; a short play-ahead buffer, measured once Twitch starts sending
  the first segment, keeps the picture from stalling on delivery jitter. That
  is what puts the picture well under a second behind the broadcast instead of
  a segment or more. **Go live**, a rebuffer or a
  pause that has fallen behind reloads `/live.ts`, which starts again at the
  next boundary. Past broadcasts still use the HLS playlist with
  `#EXT-X-TARGETDURATION` set to the real segment length. A channel opened
  during a preroll ad has no kept segment to serve until the ad is over, so
  the request waits for the ad instead of failing with an empty stream.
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
- Live channels and their past broadcasts (VODs) are supported. Clips are not.
  A past broadcast's playlist is fetched once and served through the same local
  proxy, including its fMP4 init segment, so seeking stays on Rustich's own
  local connection; ad segments marked in the playlist are dropped the same way
  as for a live stream.
