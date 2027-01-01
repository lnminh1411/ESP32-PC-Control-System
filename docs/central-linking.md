# Central Linking Docs: PC Smart Control

> Redacted public copy, 2027-01-01. Left out: local folders, accounts, access rules and trust checks. The full version is kept privately; change that one first.

Written 2027-01-01. Only links between projects; inside of each project: its own repo. Code beats docs. No secret values, no locations; settings by key name only.

| Letter | Project | Code | Role |
|---|---|---|---|
| A | ESP32 PC Controller | [ESP32-PC-Control-System](https://github.com/lnminh1411/ESP32-PC-Control-System) | desk board firmware + Windows helper, hub of all links |
| B | PC Hardware Controller | [PC-Hardware-Control-Service](https://github.com/lnminh1411/PC-Hardware-Control-Service) | service `PcHwCtl`: fans, RGB, sensors, power, monitors, presence camera |
| C | Local LLM | [local-llm-stack](https://github.com/lnminh1411/local-llm-stack) | service `LocalAIHost`: local model, OpenClaw Discord agent, Open WebUI |
| D | ESP32 Human Presence Radar | [ESP32-Human-Presence-Radar](https://github.com/lnminh1411/ESP32-Human-Presence-Radar) | presence add-on board; no firmware, no live link |
| E | Discord Agent Bridge | [Discord-Agent-Bridge](https://github.com/lnminh1411/Discord-Agent-Bridge) | service `AgentBridge`: Claude Code + agy in Discord |

## Contents

1. Overview. 2. Link summary. 3. Helper to PcHwCtl (B). 4. Helper to LocalAIHost (C). 5. Build-time links. 6. Ports. 7. Change one side, check the other. Then sections kept by each project's own session (`## <project> links`).

## 1. Overview

ESP32 board (project A) = main one; B, C, D, E serve or extend it. Board never touches PC directly: `!` request over USB to ESP32-Helper, helper calls PcHwCtl (B) or LocalAIHost (C), answers + stats go back as `@` lines. Board asks Claude API itself over Wi-Fi: assistant comments, suggests, may act through its own rules (facts come from helper; notes, songs, window titles in board flash). Without PC, board still runs alone: Discord bot, weather, phone location, wake and reset of PC.

- B, C: PC-side services. Never talk to each other; same pipe framing only.
- D: add-on sensor for board. Dashed = decided, not built.
- E: companion. Shares board's Discord bot token, no direct link.

Inside of each project: its own repo.

```mermaid
flowchart TB
  subgraph A["A: ESP32 PC Controller (main project)"]
    FW["<b>ESP32-S3 board</b><br/>screens, Discord panels, rules, power control"]
    SVC["<b>ESP32-Helper</b>, Windows service<br/>only bridge between board and PC"]
    FW <==>|"USB: @ stats down, ! requests up"| SVC
  end
  RAD["<b>D: ESP32 Human Presence Radar</b><br/>add-on sensor board, not built"]
  LAH["<b>C: Local LLM</b><br/>LocalAIHost service: model, OpenClaw agent, Open WebUI"]
  HW["<b>B: PC Hardware Controller</b><br/>PcHwCtl service: fans, RGB, sensors, power, monitors, presence"]
  DISC(["Discord"])
  CL(["Claude API"])
  MOBO(["PC motherboard"])
  BR["<b>E: Discord Agent Bridge</b><br/>AgentBridge service: Claude Code + agy"]
  FW -->|"WoL, USB wake, optos"| MOBO
  FW <-->|"bot"| DISC
  FW -->|"assistant: HTTPS"| CL
  SVC <-->|"pipe LocalAIHost, HTTP :8080"| LAH
  SVC <-->|"pipe PcHwCtl, state.txt"| HW
  FW <-.->|"planned: ESP-NOW"| RAD
  HW <-.->|"planned: USB"| RAD
  HW -->|"screenshot webhook"| DISC
  LAH <-->|"own bot"| DISC
  DISC <-->|"same bot token as board"| BR
  style A fill:#dbeafe,stroke:#1d4ed8,stroke-width:3px,color:#0f172a
  style FW fill:#1d4ed8,stroke:#1e3a8a,stroke-width:3px,color:#ffffff
  style RAD stroke-dasharray: 5 5
```

| Process | Repo | Role |
|---|---|---|
| ESP32-S3 firmware, Rust `firmware-rs` | A | panels, Discord bot, weather, presence rules, power control, USB link, assistant (Claude API) |
| `ESP32-Helper.exe` service `ESP32PcStats` | A | USB link, stats, relays to B/C, night pass, cover art, text render, Claude usage, crash log, music levels HID report 7 |
| `ESP32-Helper.exe --user` | A | media, cover art, input idle, foreground app, front window title, Spotify playlist, private window check, Antigravity quota, Claude token refresh, audio loopback (music border) |
| `pchwctl.exe` service `PcHwCtl` | B | fans, RGB, LHM sensors, power actions/plans, Lasso rules, state file, pipe, screenshot upload |
| `pchwctl.exe display-agent` | B | DDC/CI, webcam presence + depth zone (YOLO26x, YOLO26x-depth, OpenVINO), screen capture |
| `LocalAIHost.exe` service `LocalAIHost` | C | child supervisor, control pipe |
| `llama-wake.py` + `ai_hub.py` | C | wake-on-demand proxy, idle unload, status hub |
| `llama-server.exe` | C | model, 1 slot, E-cores |
| OpenClaw + ExecGuard, ContentGuard, StatusReporter | C | Discord agent + guards |
| Open WebUI | C | browser chat |
| `agent-bridge.exe service` `AgentBridge` | E | Discord gateway, claude + agy child processes, SQLite state |

## 2. Link summary

| Link | Transport | Payload | Sec |
|---|---|---|---|
| Board-helper | USB VID `303A`: WinUSB bulk itf 3 EP `0x04`/`0x84`, else vendor HID report 6 64 B, else CDC | down `@auth @s @t @e @a @x`; up `!auth !power !shot !pres !hw !ai !mon !night !art !txt` | A doc §2.1 |
| Helper to board, music | HID output report 7, 64 B, 30/s while audio: side channel if WinUSB main, between main reports if HID main | `[0x07][0x56 'V'][seq][6 len][6 vol]` | A doc §2.1 |
| Helper to PcHwCtl | `\\.\pipe\PcHwCtl`, 1 UTF-8 line in, 1 JSON line out | `power do`, `screenshot`, `presence`, `rgb`, `fan`, `display`, `lasso`/`aff`/`eco`/`proc`, `power plan`/`caps`/`status`, `subscribe sensors` (+ `!push` lines) | 3 |
| PcHwCtl to helper | `state file`, 1 s poll | `hw.*`, renamed `mon.*`, `pc.*` | 3 |
| Helper to LocalAIHost | `\\.\pipe\LocalAIHost`, same framing | `ping status model restart stop start gateway guard` | 4 |
| LocalAIHost to helper | HTTP `http://127.0.0.1:8080/_gate/ai/flat`, 1 s | `ai.*` key=value | 4 |
| Helper halves | 2 anonymous pipes | `F` feeds, `A` cover art, `V` music levels, `L` log | A doc §3.3 |
| PcHwCtl service-agent | `\\.\pipe\PcHwCtl-display-<32 hex>` per launch | `list bright power input sleep wake presence shot` | B doc |
| Board-Discord | gateway + REST TLS | panels, tabs, alerts | A doc §2.2 |
| Board to Claude API | HTTPS `api.anthropic.com` `/v1/messages`, board only, key `ANTHROPIC_API_KEY` in firmware | PC state, trends, songs, window titles, city, events, notes text out; headline, message, one deed, notes in | A doc §2.3 |
| Board as OpenClaw bot | REST only, second token, no gateway | assistant messages without buttons; 401/403/404: board bot | A doc §2.2 |
| PcHwCtl to Discord | webhook POST, later DELETE | secret screenshots; webhook from helper per request | 3 |
| OpenClaw-Discord | repo C bot | chat agent; separate from board bot | C doc |
| Board-Agent Bridge | shared bot token, two gateway sessions, no direct link | global cmds + `ab:` ids (bridge), guild `/actions` (board); 👀 reaction; `auto-delete 300s` notices | Discord Agent Bridge links |
| Board to PC hardware | WoL UDP 9/7, USB remote wakeup, opto power/RST | wake, hard reset | A doc §3.2 |

Repo D: no live link, no product firmware. Planned links: "ESP32 Human Presence Radar links" below.

## 3. Helper to PcHwCtl (B)

### Main pipe

- `\\.\pipe\PcHwCtl` (`ipc.pipeName`; `\\.\pipe\`/`\pipe\` stripped) = service name, used by helper pid check.
- Byte mode, 4 instances, async, `FirstPipeInstance` first.
- UTF-8, request per `\n` (`\r`, BOM U+FEFF stripped), one compact JSON line back. Max 4096 bytes, else `{"ok":false,"error":"Line exceeds 4096 bytes."}` + close.
- `{"ok":true,"data":...}` / `{"ok":false,"error":"<message>"}`; case-insensitive; `Unknown command '<x>'.`
- `CommandProcessor.Execute` never throws. Failed `subscribe` stays request mode.
- `subscribe`: ack `{"ok":true,"data":{"subscribed":true}}`, `{"ok":true,"data":<state>}` per tick. `subscribe sensors`: ack `{"ok":true,"data":{"subscribed":"sensors"}}`, blocks `seq=<n>\nts=<unix ms>\n<key>=<value>\n...\n\n` (empty = missing, newest only, 3 s silence = stale).

### Verbs

From `CommandProcessor.cs` / `DisplayCommands.cs`. Action verbs: `{"ok":true,"data":null}`. Off: `<Feature> is off (config <section>.enabled).`

| Request | Data / effect |
|---|---|
| `ping` | `{pong:true}` |
| `get state` | `{fans:{<fan>:{pct,target,temp,rpm,missing,curve,override:{pct,expiresInS}|null,zeroRpm,parked}}, rgb:{brightness,groups:{<g>:{rule,override}},devices:{<dev>:"ok"|"faulted: ..."}}, displays:{status,monitors}|null, lasso:{rules,eco}|null, power:{plan,display,displayBy,system,systemBy,execution,executionBy}|null}` |
| `get sensors` | `{seq, ts, values:{key: number (2 dp)|null, textKey: string}}`; `No sensor snapshot yet.`; other `get <x>`: `Unknown get target` |
| `subscribe` / `subscribe sensors` | streams; `subscribe <other>`: `Usage: subscribe [sensors]` |
| `push <b64 t> <b64 c> [p]` | `{subscribers:n}`; `!push <b64> <b64> [p]` between feed blocks to subscribers; 95/479 B, p -2..2; no sub = error; `pchwctl push [-p N]`; no delivery ack |
| `fan set <fan|all> <pct 0-100> [ttl]` | ttl >= 1, default `ipc.overrideTtlS`, capped `ipc.maxTtlS` |
| `fan curve <fan|all> <curve>` / `fan release <fan|all>` | switch / clear override + curve |
| `fan zerorpm <fan|all> <on|off|default>` | persisted; needs `zeroRpm` block |
| `rgb set <group|all> <#RRGGBB> [ttl]`, `rgb mode <group|all> <off|static|breathing|rainbow|gradient> [#RRGGBB] [ttl]`, `rgb brightness <0-100>` (persisted), `rgb release <group|all>` | null |
| `release <fan|group|all>` | undocumented; `all` clears fans + RGB overrides |
| `display list` | `{status, monitors:[{id,name,main,bright,power,input,powerMethod}]}` cached |
| `display bright|power|input <n|all> <arg>`, `display sleep|wake` | errors `brightness is 0-100`, `power is on or off`, `input code is a number, e.g. 0x11 or 17` |
| `aff set <exe> <cpus>`, `aff clear <exe>` | `{result, changed}` |
| `aff list` | `{rules:[{name,cpus}]}` |
| `lasso save|load <profile>` / `lasso profiles` | `{result, changed}` / `{profiles:[...]}` |
| `eco on <exe>`, `eco off <exe|all>` / `eco list` | `{result, changed}` / `{eco:[...]}` |
| `proc top [1-50]` | `{processes:[{exe, cores (2 dp), instances}]}`, default 5 |
| `power plan` | `{plans:[{name,guid,active}]}` |
| `power plan night|day|<name|guid>` | `{plan, guid}`; `power.nightPlan`/`power.dayPlan`; multi-word ok |
| `power caps` | `{sleep, hibernate}` |
| `power do <sleep|hibernate|restart|shutdown|lock> [delayMs 0-10000]` | `{action, accepted:true}` or reason; numeric action rejected |
| `power status` | `{going:{kind,by,why,code,user,id,at}, lastDown:{kind,at,by,why}, wake:{from,at,sleptAt,by}|null, update:{pending,pendingBy,running}, lastDo:{action,outcome,why,at}|null}` |
| `vpn` | `{kind, by, stack, exit:{ip,loc,warp}, checkedAt, tracedAt}` |
| `presence` | `{present: yes|no|unknown, conf: 0-1 (3 dp), luma: 0-255 (1 dp), why, device, ms, zone: desk|near|room|-, depth: raw (3 dp)}`; "Presence check is off (config presence.enabled)." |
| `tune [status]`/`list`/`set <profile>`/`stable` | `{profile, active, unstable, why, at, waiting}`; list `{profiles}`; not relayed by helper yet |
| `screenshot <nonce> <webhook>` | `{nonce, accepted, why}`; `why` `-`, `busy`, `webhook`, `display`, `locked`, `capture`, `agent`, `off`; "Screenshots are off (config screenshot.enabled)." |

### Board line to PcHwCtl mapping

Pipe `HWCTL_PIPE` = `PcHwCtl`. Errors `err PcHwCtl not running`, `err <ExceptionType>`. `PipeClient` reuses connection (night).

| Board line (USB HID, from firmware) | Helper code | PcHwCtl request(s) | Back to the board |
|---|---|---|---|
| `!hw <hexid 1-8> <command>` | `HandleHwLine` | verbatim if `ping`, `rgb ...`, `fan set|curve|release|zerorpm ...`, `tune`, `tune status|stable`, `tune set <p>`; else `err only rgb, fan and tune commands are allowed`; `err busy` | `hw.reply` = `<id> ok` / `<id> err <why>`, 30 s |
| `!shot <hexnonce 1-16>` | `HandleShotLine` | `screenshot <nonce> <webhook>` (`SHOT_WEBHOOK`, never on USB, Discord prefix required), 15 s | log `captured` / `declined: <why>` |
| `!pres <seconds>|now|0` | `HandlePresLine` / `PresLoop` (`Presence.cs`) | `presence`, 70 s, board cadence (`!pres <s>` every 30 s; stop 90 s after last) | `pc.present` = `<n> <yes|no|unknown> <why> <conf %>` (`pipe` if unreachable) |
| `!mon <hexid> bright <n|all> <pct>` / `power <n|all> on|off|sleep|wake` | `HandleMonLine` | `display bright ...`; off `display power <t> off` (+`display sleep` all); on (`display wake` all) + `display power <t> on`; `display sleep|wake`; 10 s, serialized | `monctl.reply` = `<id> ok|err ...`, 30 s |
| `!power <action> <nonce>` | `HandlePowerLine` | `power do <action> <delayMs>` (1500; 8000 sleep/hibernate, then `display wake` + `display power all on`) | `power.ack` = `<action> <nonce>` / `error <nonce> <why>`, 10 s |
| `!night 1|0` | `Night.cs` | `lasso save day`, `aff list`, `aff set <exe> <cores>`, `eco on <exe>`, `power plan night`; undo `lasso load day`, `aff set|clear`, `eco off <exe|all>`, `power plan day`; `proc top 50`; `power caps` per minute | night stats |
| (always) | `Feed.cs` | `subscribe sensors` (backoff to 30 s); `get sensors` for `--list` | sensor keys; `!push` -> board `push "t" "c" [p]`, queue 20, after `@e` |
| CLI `--going` | `PcStats.cs` | `power status` | console |

State: `stats.ini` `@source hw file:///<state file> 1000`; `BoardKey`: `hw.mon.*` to `mon.*`, `hw.update_running` to `pc.update`, `hw.(disp|sys|exec)_req*`, `hw.going*`, `hw.last_down*`, `hw.wake_*`, `hw.update_pending*`, `hw.power_do*`, `hw.vpn*`, `hw.exit_*`, `hw.tune_*` to `pc.*`. `tune list` every 10 min -> `pc.tune_list0..n-1` (`|`-joined, <=120 B, cut between names) + `pc.tune_list_n`. No presence there.

Timeouts: `HOST_HWCTL_TIMEOUT_MS` (2000 ms) for `!hw`, `!power`, `power caps`, `proc top`, `get sensors`, `power status`; night `lasso load` etc. 15 s; feed connect 1 s, stale 3 s.

## 4. Helper to LocalAIHost (C)

### A. ESP32 helper (`ESP32-Helper.exe`) -> LocalAIHost control pipe
- Board `!ai <id> <command>` (`firmware-rs/link/src/relay.rs`), regex `^!ai\s+([0-9a-fA-F]{1,8})\s+(.+)$`; verbs `ping status model restart stop start gateway guard` else `err not allowed: <verb>`; queue 4 (`err busy`), serial.
- `aictl.reply` = `<id> ok[ <info>]` | `<id> err <message>`, 120 bytes, 30 s; background `ok started`; status `ok model=<state> ctx=<n>k|- want=<n>k idle=<min> keep=on|off busy=0|1 down=<child:state,...>|none last=<action>:<result>|-` (`running`/`external` not down; spaces `_`).
- Discord "Local Agent Control" (`firmware-rs/net/src/panel.rs`): status 8000 ms, actions 12000 ms; buttons `model load`, `model unload`, `model unload force`*, `model reload`*, `gateway warm`, `model ctx default`, `model ctx heavy`, `restart gateway`*, `restart webui`, `restart wake-proxy`, `guard check`, `model idle 0`/`model idle <LOCAL_AI_IDLE_MIN, 20>`, `model keepawake on|off` (* confirm). All match server.

### A. ESP32 helper -> status hub (HTTP, read-only)
- `stats.ini` `@source ai http://127.0.0.1:8080/_gate/ai/flat 1000`; `ai.*` forwarded (`@s` numbers, `@t` strings); `ai.ok` 1 if answer <3 s else 0 + `ai.*` dropped; `llm_ram_mb = @proc_mb llama-server`.
- Keys (`ai_hub.py flat()`): `ai.model` `ai.model_name` `ai.phase` `ai.phase_name` `ai.active` `ai.elapsed_s` `ai.gen_tok_s` `ai.prompt_tok_s` `ai.gen_tokens` `ai.prompt_tokens` `ai.tool` `ai.tool_state` (running|done|error|empty) `ai.tool_s` `ai.step` `ai.step_max` `ai.job` `ai.job_state` `ai.guard` `ai.guard_name` `ai.guard_detail` `ai.guard_trips` `ai.agent` `ai.client` `ai.unload_in_s` `ai.ctx` `ai.sleep_blocked` `ai.gpu_util` `ai.vram_mb` `ai.gpu_temp` `ai.gpu_power_w` `ai.requests` `ai.errors`. Passive, no wake, no auth.

### Discord
- Gateway :18789 = Discord agent; ExecGuard approvals owner DMs; ContentGuard Discord only. Board bot reaches repo C only via helper pipe.

### B. PcHwCtl
- No runtime link; same pipe framing; helper shares `PipeClient`.

## 5. Build-time links

- Helper constants: HOST_HWCTL_PIPE "PcHwCtl" (`\\.\pipe\PcHwCtl`, HOST_HWCTL_TIMEOUT_MS 2000); HOST_LOCALAI_PIPE "LocalAIHost" (`\\.\pipe\LocalAIHost`, HOST_LOCALAI_TIMEOUT_MS 20000, force unload ~8 s); HostSettings.HWCTL_PIPE, HostSettings.LOCALAI_PIPE.
- Names matching B: HW_RGB_GROUPS (all, main, ram), HW_FAN_TARGETS (all, case, cpu-fans, rear-fan, front-fans, gpu-amd, gpu-nvidia), HW_FAN_CASE_KEYS, HW_FAN_SHOWN.
- Names tied to C: LOCAL_AI_MODEL_NAME ("Occamy-1.0"), LOCAL_AI_MODEL_FULL, LOCAL_AI_IDLE_MIN.
- stats.ini beside exe: `@feed [<feed key>]` hardware keys from PcHwCtl feed on `\\.\pipe\PcHwCtl`; silent 3 s: empty (NaN on board). Sensor per key = PcHwCtl feed.keys, feed.every.
- fw_rs.py flash stops/starts ESP32PcStats; COM12 (MI_01); ROM VID 0x303A PID 0x1001 (MI_00).
- Moved to PcHwCtl: power actions, going detection (3f84071); screenshots (fdc367a, helper relays `!shot` as `screenshot <nonce> <webhook>`); LHM reads.

## 6. Ports

| Port | Owner | Reach |
|---|---|---|
| 8080 | C wake proxy + hub | 127.0.0.1; helper reads `/_gate/ai/flat` |
| 8081 | C llama-server | 127.0.0.1 |
| 18789 | C OpenClaw gateway | 127.0.0.1 |
| 8338 | C Open WebUI | 127.0.0.1 |
| 80, mDNS 5353 | A board | LAN |

## 7. Change one side, check the other

| Change | Also touch |
|---|---|
| PcHwCtl verb, state key, feed key | A helper `PcStats.cs`, `Feed.cs`, `Night.cs`, `Presence.cs`; board stat key users |
| LocalAIHost verb | A helper allowlist in `PcStats.cs`, board Local Agent tab |
| `ai.*` hub key | C `ai_hub.py`, A `faces` AI face |
| RGB group, fan name in B config | `HW_RGB_GROUPS`, `HW_FAN_TARGETS`, `HW_FAN_CASE_KEYS`, `HW_FAN_SHOWN` |
| Model name in C | `LOCAL_AI_MODEL_NAME`, `LOCAL_AI_MODEL_FULL`, `LOCAL_AI_IDLE_MIN` |
| Deed or reading the assistant uses (`lock`, sleep, screenshot; `pc.*`, `media.*`, `idle.*`) | A `net/assistant.rs`; stat keys from B via `state.txt` |
| Graphics card, project added or removed | assistant notes on board (`claude note pc/system ...`), `PC_GPU1_LABEL`, `PC_GPU2_LABEL` |
| NyAIka bot token (C) | board `DISCORD_CHECKINS_TOKEN`: posts assistant messages as that bot |
| Word list ContentGuard (C) `terms-base.txt`, `custom-terms.txt` | A `firmware-rs/net/src/guard_terms.txt`: own copy, sorted, lower case, mild words out; reflash |
| Board bot token, channel ids | E keeps own copy: `config.toml` `token`, `owner_id`, `guild_id`, `ch_claude`, `ch_agy`; update both, restart AgentBridge |

## Discord Agent Bridge links

| Link | Transport | Payload | Direction |
|---|---|---|---|
| Bridge - ESP32 board | none direct; shared bot token, two Discord gateway sessions | 👀 reaction, `auto-delete` footer, `ab:` ids | both, through Discord |
| Bridge - PcHwCtl, Local LLM, Presence Radar | none | - | - |

Board contract (board: `firmware-rs/net/src/bot.rs`, `gateway.rs`, since commit `e34ee93`):
- Commands: bridge global, board guild `/actions` only. Board leaves other slash commands, `ab:` components/modals, autocomplete to bridge.
- Board reads guild messages (intents 1<<9, 1<<10) when DISCORD_CH_CLAUDE or DISCORD_CH_AGY set (or its #act relay on).
- Owner message in #claude / #antigravity: PC not on -> "PC is off" at once; PC on, no bridge 👀 in 20 s -> "Agent bridge unreachable". Max 1 notice per channel per 60 s.
- Notice footer exact `auto-delete 300s`: board deletes after 300 s; bridge sweep (start + every 600 s) deletes leftovers.
- GDD channels (bridge `ch_gdd`, `ch_gdd_humans`): board does not watch them, no PC-off notice there.
- Discord values live twice: board `settings.h` `DISCORD_*`, bridge `config.toml`. No file link since 2027-01-01.
- Change to token, channel keys, footer text, 👀 or `ab:` prefix: change both repos.

## ESP32 Human Presence Radar links

| Link, decided, not built | Transport | Notes |
|---|---|---|
| Radar to ESP32 board | ESP-NOW | LMK + sequence counter; follows board's Wi-Fi channel |
| Radar to PcHwCtl, not helper | USB WinUSB vendor bulk | VID `0x303A`, PID `0x8F52`, GUID `{3195A967-946A-4344-A4CD-F95D1D1FA31E}` reserved |

- Before PID `0x8F52` is used: helper serial fallback and `fw_rs.py` must filter on PID.
- Today SuperMini enumerates `303A:1001`, same as main board in download mode: pick port by USB serial, never by VID.
- Source: radar repo `docs/design.md`.
