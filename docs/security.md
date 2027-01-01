# Security

Audit of 2026-11-02 (four passes: board network, board local, helper, secrets
and scripts). What was fixed is in the code and the other docs; this page keeps
the risks left open on purpose and what to check if an attack is suspected.

## Accepted risks

| Risk | Why it stays |
|---|---|
| `E:\` lets any signed-in account write the repo (settings.h, build scripts, `install.ps1`, PcHwCtl / LocalAIHost sources) | `E:\` is the coding partition. Checked when an attack is suspected (below) instead of locked down. |
| ROM download mode and no flash encryption / secure boot eFuses | Anyone with the board in hand can read settings.h's secrets off flash. Burning eFuses is one-way and ends USB flashing as used here. |
| The board console (UART, CDC, vendor, HID) has no login | It takes physical access or a local process; the worst it can do is power the PC off. A local process can also fake a presence answer. |

| With the assistant on, PC data goes to Anthropic | Every request carries the PC's state, its load, temperatures and usage over the last 24 hours and 14 days, program names, crash lines, songs and playlists, window titles of the last 24 hours, the city the phone is in, announcements, the weather and the whole notes.md. The board's IP address, its keys and exact positions are left out. An empty `ANTHROPIC_API_KEY` stops all of it. Texts with adult words or slurs are hidden first ([assistant.md](assistant.md#content-guard)). |
| Text from the PC (a song title, a crash line, notes.md) can try to steer Claude | Claude can only name one of ten actions, and the board checks each one itself. It can also add lines to notes.md, which you can read and delete. |
| Notes, songs and window titles lie unencrypted in the board's flash | Someone with the board in hand can read them. Window titles are deleted after 24 hours; private browser windows and password managers are never recorded. |

## Where secrets live

| Secret | In |
|---|---|
| Discord token, Wi-Fi, MQTT, Pushover, OWM / Tomorrow keys, `ANTHROPIC_API_KEY`, `OTA_PASS`, `OWNTRACKS_SECRET`, `LINK_KEY` | `firmware-rs/settings/settings.h` (git-ignored), compiled into the board firmware |
| `DISCORD_SHOT_WEBHOOK`, `LINK_KEY` | Also compiled into `ESP32-Helper.exe`; install folder is SYSTEM + Administrators only |

## If an attack is suspected

1. `E:\` ACLs: `icacls E:\` and `icacls "E:\ESP32 PC Controller"`; look for
   accounts other than yours, SYSTEM and Administrators with write access.
2. `git status` and `git log -p -5` in this repo, PcHwCtl and LocalAIHost: any
   change you didn't make, above all in `install.ps1`, `build.cmd`,
   `gen_settings.ps1`, `scripts/`, `idf_patches/`.
3. settings.h: modified time, and that no key points somewhere new (webhooks,
   `MQTT_URI`, `WOL_TARGET`).
4. Installed exes against fresh builds: `Get-FileHash` on
   `C:\Program Files\ESP32 PC Controller\pc_stats\ESP32-Helper.exe`, PcHwCtl's
   and LocalAIHost's exes; `sc.exe qc` for each service's binary path.
5. `icacls "C:\Program Files\ESP32 PC Controller\pc_stats"` and
   `icacls C:\ProgramData\ESP32PcStats`: SYSTEM and Administrators only.
6. Helper log: `board: line before the link key check`, `board: wrong link
   key answer`, `pipe is not served by the ... service`, unrecognized board lines.
7. Rotate: Discord token and webhook, `OTA_PASS`, `LINK_KEY`,
   `OWNTRACKS_SECRET` (phone too), MQTT and Pushover credentials, `ANTHROPIC_API_KEY`; rebuild and
   flash the board, rebuild and install the helper.
