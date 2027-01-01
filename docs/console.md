# Console commands

One per line on the USB CDC console or the CH343 UART (`help` lists them). They
are the same in both firmwares except where the table says so.

| Command | Does |
|---|---|
| `status` | PC state, bus load, backlights, door and LED; each panel's view, fps and KB/s; uptime and last reset, with the backtrace after a crash or hang; Wi-Fi and Discord; stats count; WoL MAC and USB state |
| `perf` | Load of each core, bus load, fps, GIF decode and drawing time, free internal RAM. Run it twice: it reports the time between the two calls, and stops measuring after 60 s without one |
| `pcstats [text]` | Stats received from the PC |
| `discord` | Connect to Discord again now. Also starts the bot again after Discord refused the token or the intents (Rust only) |
| `wifi [scan \| tx <2-20>]` | No argument: the link (network, channel, signal, IP). `scan`: up to 30 networks the board hears (channel, signal, security), then rejoins; a failed join logs its reason. `tx`: TX power cap in dBm until restart (boot value `NET_WIFI_TX_DBM`). The board scans every channel and joins the strongest AP of the SSID |
| `view <1\|2\|3> <pc\|media\|ai\|gif\|dash\|status\|stats\|metrics>` | What a panel shows (saved) |
| `face <1\|2\|3> <auto\|pc\|gif\|restart\|update\|media\|weather\|ai\|localai\|clock>` | Pin one face on a panel (saved: it stays across restarts until `auto`) |
| `shot <1\|2\|3>` | Screenshot of a panel, streamed as base64 on the CDC port |
| `pcsim <on\|off\|auto>` | Pretend the PC is on or off (LED, faces, backlights), for testing |
| `door <1-4> [ms]`, `reset`, `reboot` | Press a door button; pulse the motherboard reset (**resets the PC**); restart the board itself (the PC is not touched) |
| `presence [on\|off \| away on\|off\|auto \| seen yes\|no\|room\|unknown \| dry on\|off]` | The last desk check; `on\|off` turns detection on or off (saved); the other options are tests: fake the phone, fake a check (`room`: someone seen away from the desk), log lock, alert, posts, displays and sleep instead of doing them ([power-and-night.md](power-and-night.md#presence-at-the-desk)) |
| `push "<title>" "<content>" [-2..2]` | A Pushover notification (priority default 0; 2 = emergency, repeats until acknowledged), on the board's Pushover queue (title up to 95 bytes, content 479; `\"`, `\\` and `\n` escapes). PcHwCtl's `pchwctl push` sends it through the helper |
| `screenshot` | Post the PC's desktop to #logging for 5 min, then auto-delete (needs the service + a #logging webhook) |
| `mon <bright <n\|all> <0-100> \| power all on\|off>` | The PC's monitors, numbered from the left: brightness over DDC/CI, power through each model's method plus Windows' display off for `all` (done by PcHwCtl, which the PC service forwards to) |
| `hw <ping \| rgb ... \| fan ...>`, `ai <status \| model ... \| restart <name> \| ...>` | Raw PcHwCtl (RGB, fans) and LocalAIHost commands, relayed by the PC service |
| `night [on\|off\|start\|end\|low on\|low off\|status]` | Night mode: on/off = the automatic engage (saved); start/end = now, until input on the PC; low = low power mode |
| `wake [force \| mac <AA:BB:..>]`, `power <sleep\|hibernate\|restart\|shutdown\|lock>` | Wake-on-LAN and USB remote wake; power actions, carried out by PcHwCtl (`lock` locks the signed-in session) |
| `going <restart\|shutdown\|update_restart\|update_shutdown\|sleep\|clear>` | Tell the board what the PC is about to do |
| `bl <1\|2\|3\|all> <0-100\|on\|off>`, `display <on\|off>`, `led <auto\|on\|off\|sweep\|0-100>` | Backlights (saved); all panels dark until `display on` (not saved); status LED |
| `fps [budget <20-95> \| cap <1\|2\|3> <1-60\|off>]` | SPI budget and per-panel frame caps |
| `pcwarn [set <metric> <high\|crit> <v\|off\|default> \| avg <ms> \| reset \| demo [one] \| off]` | PC usage warning limits and averaging window (saved in NVS) |
| `vis [on\|off\|stats\|reset]` | Music border around the cover ([screens.md](screens.md)): on/off (saved, default on); `stats` (or no argument) = level stream counters (frames, rate, lost by seq, gap avg/max, >50 / >100 ms) and ring push counters (frames, push avg/max ms, gap max, >40 ms); `reset` clears them |
| `layout <show\|reload\|default\|begin\|data <b64>\|end>` | Dashboard layouts |
| `weather <show\|refresh\|demo [rain\|typhoon]\|clear\|storms\|home <lat>,<lon> [name]\|test-alert\|owm-check\|end-reset>` | Weather: state, refetch, 5-min demo, home place, a test alert, an OpenWeather merge test, reset the rain-end accuracy stats |
| `bench [all\|usage\|cpu\|mem\|flash\|spi\|faces\|usb <KB>\|psram [MB]]` | Memory use and stacks, speed tests, PSRAM stress. `faces` (Rust only) times the drawing of six faces, the median of 15 draws each. `all` leaves out `usb` and `psram` |
| `claude [now \| chat \| allow \| watch \| songs \| windows \| notes \| note <kind> <text>]` | The assistant ([assistant.md](assistant.md)): state, spend today, next look and check-in. `now`: look right away; `chat`: a check-in right away; `songs`, `windows`, `notes`: what it knows, on this console only; `note <owner\|pc\|system\|fact\|log\|remove> <text>`: change the notes; `allow`: it may sleep, hibernate and reset by itself; `watch`: only report what it would have done |
| `socks` | Free internal RAM and PSRAM. |
