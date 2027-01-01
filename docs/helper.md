# PC helper (ESP32-Helper.exe)

The Windows side: it feeds the board the PC's stats, media and AI quota, and
carries the board's commands to PcHwCtl and LocalAIHost. The full reference
is [host/pc_stats/README.md](../host/pc_stats/README.md); this page is the
overview.

`host/pc_stats` builds one program, `ESP32-Helper.exe`, a self-contained
single-file .NET 10 exe (needs the .NET 10 SDK to build, nothing to run;
hardware sensors come from PcHwCtl's sensor feed, `E:\PC Hardware
Controller`, the only LibreHardwareMonitor reader on the PC). It runs as two
processes:

- **The Windows service** (SYSTEM, session 0): reads PcHwCtl's sensor feed
  and state file and Windows performance counters, forwards the board's power,
  screenshot, presence, RGB, fan, monitor and night mode commands to PcHwCtl
  and its local AI commands to LocalAIHost, polls the local AI status hub and
  Claude's usage, and streams everything to the board over a WinUSB bulk pipe
  (no driver install; vendor HID, then CDC serial as fallbacks; the COM port
  stays free unless serial is in use). It also renders
  non-Latin text for the board, sends cover art, and forwards the music
  border's levels as HID report 7 (thread `audio_tx`).
- **The user-session half** (`--user`, started and restarted by the service
  in the signed-in user's session, as that user): media info from Windows'
  media session (Spotify, browsers), Antigravity quota, the Claude Code login
  refresh, and what the PC plays (WASAPI loopback, 6 band lengths and volumes 30 times a
  second for the cover's music border, thread `esp32_audio` on the E-cores).
  Session 0 can't see media sessions, quota processes or the user's audio,
  hence the second process. The two talk over anonymous pipes. Screenshots and the
  camera check are PcHwCtl's, in its own agent in that session.

## Details worth knowing

- **CPU load** uses `% Processor Time`. `% Processor Utility` (what Task
  Manager shows) is scaled by clock speed and goes past 100% when the CPU
  boosts.
- **GPU load** is averaged over ~2 s on the board. At idle clocks the
  RTX 3050 reports bursty utilisation: it renders the desktop and wallpaper
  at 210-315 MHz, so the raw value jumps between 0 and 50%.
- **Claude usage** comes from the same endpoint Claude Code uses. The
  helper refreshes the Claude Code login shortly before it expires and
  writes the new token back to `~/.claude/.credentials.json`, so the card
  keeps working when Claude Code is not running.
- **Antigravity quota:** the 5-hour Flash window comes from Google's API
  with agy's stored login (the OAuth client is read out of `agy.exe`), and
  from a running Antigravity client's local language server when there is
  one. The weekly Gemini window is only shown in agy's
  own `/usage` panel, so every 10 minutes the helper runs `agy` in a pseudo
  console, types `/usage` and reads the result. It then removes the lines
  this adds to agy's prompt history. The panel shows only the signed-in
  account, so each account keeps its own last reading (saved across
  restarts), and the board's card follows the signed-in account
  (`agy.active`) even when no agy client is running. While agy has no
  sign-in in Credential Manager the read is paused (starting agy then opens
  a Google sign-in page each time) and `agy.err=signed_out` goes to the
  board; it resumes within a minute of signing in.
- **Songs for the assistant:** `media.share` is 1 when the song may be sent to
  Claude: it plays in Spotify, or in Brave while no Brave window is private.
  The helper reads Brave's profile button to tell; if it can't, the answer
  is no.
- **Crashes:** new program crashes and hangs, hardware errors and display
  driver resets in the Windows event log go to the board as `pc.fault`.
- **Playlist:** `media.list` names the playlist or album Spotify plays from.
  The id comes from Spotify's own `list_player_play_request` file and the name
  from the matching link in its window. If the window doesn't show it, the
  helper asks Spotify's public oEmbed page, which knows public lists only.
- **Window titles:** `pc.win` is the title of the window in front. It is empty
  for a private window in a Chromium browser, for any other browser, and for
  password managers. Spotify counts as just "Spotify".
- **Pushover from the PC:** `pchwctl push "<title>" "<content>"` comes in on
  PcHwCtl's sensor feed as `!push <base64 title> <base64 content>`; the
  helper sends it to the board as its console command `push "..." "..."`
  with the next write (at most 20 waiting while the link is down), and the
  board queues it to Pushover. Nothing confirms delivery back to PcHwCtl.
- **Restarts, shutdowns and Windows updates** are detected by PcHwCtl (the
  System event log and the update registry keys); the service passes its
  state on as `pc.going*`, `pc.last_down*`, `pc.update_pending` and
  `pc.update` (installing right now). The board keeps its Updating faces
  until `pc.update` goes back to 0 and the PC is back. While PcHwCtl is down
  the board gets `none` / 0 / `unknown` rather than stale values.
- Tokens are never logged.

## Build and install

```bat
host\pc_stats\build.cmd
powershell -ExecutionPolicy Bypass -File host\pc_stats\install.ps1
```

`build.cmd` needs the .NET 10 SDK. It turns the `HOST_*` settings, plus
`DISCORD_SHOT_WEBHOOK` and `LINK_KEY`, into `Settings.g.cs` first (no other
secret reaches the exe), then publishes `build\ESP32-Helper.exe`.
`install.ps1` (elevated) copies it to
`C:\Program Files\ESP32 PC Controller\pc_stats\`, copies the two panel fonts
into its `fonts` folder, keeps an existing `stats.ini` and `agy_quota.ini`
unless given `-ForceConfig`, limits the folder to SYSTEM and Administrators,
and sets up the `ESP32PcStats` service to start automatically and restart on
failure. The service limits `C:\ProgramData\ESP32PcStats` the same way.

**Trust.** The helper sends no stats and ignores the board's `!` lines until
the board proves it holds `LINK_KEY`: the helper sends `@auth <nonce>` every
2 s, the board answers `!auth <HMAC-SHA256 first 16 bytes, hex>`. A rogue
Espressif USB device can't drive power, lock or screenshots without the key.
Before writing to the PcHwCtl or LocalAIHost pipe, the helper checks the pipe's
server process is that service's process (a squatted pipe name gets nothing).
Fonts load only from `C:\Windows\Fonts` and the install `fonts` folder.
`uninstall.ps1` removes it again; the log in `C:\ProgramData\ESP32PcStats`
stays.

See [host/pc_stats/README.md](../host/pc_stats/README.md) for `stats.ini`, the
wire protocol, the night pass, install (`install.ps1`, elevated) and
command-line options.
