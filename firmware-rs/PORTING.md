# Working on the Rust firmware

The board runs this firmware. It replaced a C++ firmware, removed on 2027-01-01 (last commit with it: 81cf3f9). Keep the USB protocol, `settings.h` and saved settings as they are: the PC helper and boards in use depend on them. What each part does: [docs/firmware.md](../docs/firmware.md).

## Layout

| Folder | Holds |
|---|---|
| `gfx/` | Canvas, fonts, RGB444 and RGB565 packing |
| `faces/` | Faces, views, frame scheduler, layouts, GIF decoding, cover art, text images, music ring |
| `link/` | PC protocol, USB descriptors, console parser, PC warnings |
| `net/` | Discord, HTTP, WebSocket, MQTT, phone location, Pushover, Wake-on-LAN, clock, web routes |
| `logic/` | Power, night, presence, door and reset, lights, weather |
| `settings/` | `settings.h`, its defaults and example, turned into constants |
| `gifs/` | GIF sources, `gifs.json` and the built pack `gifs.bin` |
| `layouts/` | An example dashboard layout |
| `partitions.csv` | The flash map, for `fw_rs.py flash --full` |
| `testwhy/` | The `why!` test guard |
| `board/` | Hardware, tasks and the glue. Its own workspace, built with the `esp` toolchain |
| `patches/` | The PSRAM ECC patch for esp-hal |
| `vendor/` | mbedtls-rs with one local change (`PATCHES.md`) |

## Where code runs

| Core | Thread | Work |
|---|---|---|
| 0 | `devices`, priority 5, 12 KB stack | USB, UART, panel DMA, music ring |
| 0 | main | Wi-Fi, HTTPS, Discord, MQTT, time, web server. A TLS handshake blocks it for about 1 s |
| 1 | app, 48 KB stack | Main loop: console, PC values, rules, bot, weather, drawing, GIF decoding, saved settings |

- Do not use an interrupt executor. It runs tasks on the stack of whichever thread is active, and the Wi-Fi driver's stacks are too small for them.
- `Display::service` draws at most one canvas or decodes one GIF frame per call. Nothing in the main loop may wait longer than one draw. Only `shot` and `bench` do, and `bench` feeds the watchdog.
- Boot order: output pins low, `io::begin()`, watchdog, PSRAM with ECC at 40 MHz, heaps, saved settings, lights, USB, panels, GIF pack, then Wi-Fi. Keep the pins first and Wi-Fi last.
- Heaps: PSRAM first, then the internal regions.
- Only `Pulses` in `board/src/io.rs` drives the door and reset pins. The RMT hardware times each pulse. Keep its limits and compile-time checks.

## Crates

- `gfx`, `faces`, `link`, `net` and `logic` are `#![no_std]`, with `alloc`, without hardware or globals. They may depend on `gfx` and `settings`, not on each other. Time comes in as an argument (`now_ms: u64`). Decisions go out as return values or an `Action`, and `board` carries them out. For HTTP, the host crate builds the request and parses the reply, and `board` moves the bytes.
- PC values: `num(&self, key) -> f64` (NaN means unknown or stale) and `text(&self, key) -> &str`.
- JSON: `serde_json` with `default-features = false, features = ["alloc"]`.
- Internal RAM is scarce (Wi-Fi, DMA, stacks). Big buffers come from the caller or from `alloc`, which is PSRAM. Never put one on a stack.
- Constants from `settings.h` are `settings::KEY`, with the same names. A value that is a plain word (`VIEW_METRICS`) is a `&str`.
- `board` uses esp-hal 1.3 from `K:/scratch/rust-board/esp-hal`: upstream commit `019c337` plus the patch in `patches/`, which is not merged upstream. Do not change that clone without updating the patch file.
- The `ffat` partition holds the layout and text images in a format of our own (`board/src/files.rs`). Keep key names and value types in the NVS partition: boards in use hold them.

## Rules

- Rust 1.101.0 on the PC, the `esp` toolchain (1.100.0) for the board. Edition 2024. Release builds are optimized for size, except the crates listed in `board/Cargo.toml`, which draw, decode or move data and stay at `opt-level = 3`. Keep hot code out of `board/`, or in functions that `gfx` or `faces` compile. No LTO: the image crashes at start.
- One `//!` line per file. No other comments except `// SAFETY:` on every `unsafe`. Names carry the meaning.
- Smallest correct code. Reuse helpers.
- Optimization only with numbers from before and after ([docs/benchmark.md](../docs/benchmark.md)).
- Tests guard past fixes and verified behaviour. Never write tests along with new code. First line: `let _why = testwhy::why!("<commit or 'verified'>: <symptom>; <fix>");`. Show that the test fails without the fix. Golden images in `faces/tests/` come from the C++ firmware's screens.
- A failing test means the code is wrong, unless the feature itself changed. Never weaken or delete one to get past it.
- Try-out programs for one part are in `board/src/bin/try_*.rs` and pull their modules in with `#[path = "../x.rs"] mod x;`. They must build.
- Done means `test` and `lint` pass and the board image builds.

## Known limits

- Expired TLS certificates are accepted.
- There is no core dump. Panics and hangs leave backtraces, logged at the next boot.
- The radio library switches the chip temperature sensor by itself. `io.rs` overrides those calls; never wait for the sensor without a limit.
- `embassy-net` can wake only one task that waits for an address. Use `wifi::online()` in every task except `keep_joined`.
- The restart after a brownout has not been tried at a real PC power-on.

## Build

```bash
python scripts/fw_rs.py test
python scripts/fw_rs.py lint
python scripts/fw_rs.py build
python scripts/fw_rs.py flash
```

Options work before or after the action: `python scripts/fw_rs.py --slot other --bin try_io build`. `--slot` gives a second build its own folder. Do not add other target folders or debug builds of the board: they are large. Setup and flashing: [docs/build-and-flash.md](../docs/build-and-flash.md).

## Never

- Open or print `firmware-rs/settings/settings.h`, `Settings.g.cs`, `config.env`, `pchwctl.json`, any generated `settings.rs`, or any token, key, webhook or password. No home coordinates or place names in code, tests or reports.
- Share a board image or ELF, or a backup of the app region. They contain the secrets from `settings.h`.
- Pulse the PC reset line, power the PC off, or send real Discord posts and pushes as a test without the user's yes. The console command `reset` resets the PC; `reboot` restarts the board.
