# Firmware

The board runs the Rust firmware in `firmware-rs/`. It uses esp-hal, esp-rtos
and embassy, with no ESP-IDF underneath. It replaced a
C++ firmware on ESP-IDF, removed on 2027-01-01 (last commit with it: 81cf3f9).

Building and flashing:
[build-and-flash.md](build-and-flash.md). Settings: [settings.md](settings.md).
Speed and memory: [benchmark.md](benchmark.md). Rules for changing the
code: [firmware-rs/PORTING.md](../firmware-rs/PORTING.md).

## Crates

All but `board` need no hardware, and their tests run on the PC.

| Crate | Does |
|---|---|
| `gfx` | Drawing on an RGB565 canvas, the fonts, RGB444 packing and the search for changed areas |
| `faces` | The faces ([screens.md](screens.md)) and which one each view picks, the frame scheduler with its SPI budget, dashboard layouts ([layouts.md](layouts.md)), GIF decoding, cover art, PC-rendered text, the music ring |
| `link` | The PC helper's protocol: stats, the `@auth` challenge, relays to PcHwCtl and LocalAIHost, USB descriptors, the console parser ([console.md](console.md)), PC warnings, log redaction |
| `net` | Discord ([discord.md](discord.md)), HTTP, WebSocket and MQTT parsing, phone location, Pushover, Wake-on-LAN packets, the clock, the web server's routes |
| `logic` | The rules: power, restart and update detection, night mode and desk presence ([power-and-night.md](power-and-night.md)), door buttons, lights, weather ([weather.md](weather.md)) |
| `settings` | Turns `settings.h` into Rust constants at build time |
| `testwhy` | Prints why a test exists when it fails |
| `board` | Everything that touches the chip: USB, panels, Wi-Fi, sockets, flash, watchdog, the main loop |

The rules never touch hardware. They return a list of actions, and
`board/src/app.rs` carries them out.

## Display pipeline

- **Dirty rectangles:** the flush task compares each canvas with what is
  already on the glass in 8-row bands and sends only the changed
  rectangles, so a changed number costs about 1 KB and a static face costs
  nothing.
- **Event-driven redraw with an SPI budget:** faces redraw when their data
  changes or their own timer is due (the marquee at 25 fps, the clock once
  a second), and a token bucket keeps the shared bus under 95%. GIFs slow
  down instead of dropping frames when the bus is busy. `fps` shows and
  tunes it.
- **RGB444 on the wire** (12 bits per pixel, 25% less data than RGB565). A GIF
  that plays on one panel only goes out as RGB565, for smoother colours. When a second
  GIF starts or stops, the panel changes mode and gets its whole picture again.
- **Two cores:** core 1 draws and decodes GIFs, core 0 diffs and sends. A GIF
  on one panel keeps its own frame times (20 fps, 2 MB/s). On all three
  panels each plays at about 15 fps, the 40 MHz wire 82-84% busy.

## Other behaviour

- **Door buttons B1-B4** (GPIO39-42): 500 ms presses, one at a time, with a
  500 ms gap enforced in firmware (the board has no hardware interlock). A
  hardware timer (RMT) ends each press, after 5 s at most, even if both
  cores hang.
- **Motherboard reset** (GPIO1): 200 ms pulse, only on the `reset` command,
  never at boot. The same timer ends it, after 1 s at most. All opto pins are driven LOW first thing at boot.
- **PC power state** from the module's own USB link, with a 30 s guard
  against the brief USB dropout at power-on. While any panel is on an auto
  view (`pc`, `media`, `ai`) the backlights stay on and show the PC-off
  faces; with none on an auto view they turn off when the PC sleeps or
  shuts down.
- **Brownout settle:** a boot after a brownout waits 3 s, then restarts once
  the supply is steady, so PSRAM starts on a clean rail. The log names it as
  the restart reason.
- **Status LED** (GPIO2, PWM). `led <0-100>` is perceptual brightness,
  capped at 35% duty.

  | LED | Means |
  |---|---|
  | Quick pulses, 100 ms | Loading: the board is booting, or the PC is on but its stats have not arrived yet |
  | Solid | Board and PC online |
  | Quick pulses, 200 ms | PC restarting or updating |
  | Slow breathing (3 s fade in and out) | PC asleep or off |

## Threads

| Thread | Core | Stack | Does |
|---|---|---|---|
| `devices` | 0 | 12 KB | USB, the CH343 UART, sending to the panels, the music ring (priority 5, above the other thread on core 0) |
| main | 0 | about 23 KB | Wi-Fi and every connection. A TLS handshake blocks it for about 1 s |
| app | 1 | 48 KB | The main loop: console, stats, rules, Discord bot, weather, drawing, GIF decoding, saved settings |

The Wi-Fi driver adds its own small threads on core 0. The cores pass
messages through queues. Only the music levels and a few counters are shared,
behind locks or as atomics.

## Memory

Ordinary allocations go to PSRAM first (7680 KB with ECC). About 172 KB of internal
RAM is also heap, for the radio and for whatever has to be fast, and 138 KB of
it is free with everything running. The data cache uses 64-byte lines, which
took a face from 21 to 17 ms.

## Saved data

- **Settings** (views, faces, brightness, night mode, home, budgets) are in
  the NVS partition in ESP-IDF's format, under fixed
  names. If the partition is unusable, the firmware erases it once and
  starts on defaults.
- **`layout.json` and saved text images** are in the `ffat` partition, in a small
  format of the firmware's own.

The partition table (`firmware-rs/partitions.csv`) has one 6.9 MB app slot, 1 MB
`ffat`, 8 MB `gifs`, 20 KB NVS and an unused 64 KB `coredump`.
There is no OTA.

## Crashes and hangs

- **Panic or CPU exception:** the message and backtrace stay in RTC memory over
  the restart. The next boot logs them as `crash: ...`, `status` repeats them,
  and Discord gets "Board restarted after crash".
- **Hang:** if the main loop stops for 20 s, or the network core for 40 s and
  then the watchdog's 20 s, the watchdog saves a backtrace of both cores and
  restarts the board. The next boot logs `crash: core 0 hung, backtrace ...`
  and the same for core 1.

There is no core dump. To turn the addresses into source lines, run
`xtensa-esp32s3-elf-addr2line -e <the board ELF> <addresses>` with the ELF of
the build that is on the board. The tool is in the `esp` Rust toolchain.

## Known limits

- esp-hal comes from a local clone with a patch for PSRAM ECC that upstream has
  not merged ([firmware-rs/patches](../firmware-rs/patches)). Without the clone the board
  does not build ([build-and-flash.md](build-and-flash.md#what-the-build-needs)).
- An expired TLS certificate is accepted. A
  certificate from an unknown issuer or for another host is refused.
- The restart after a brownout has not been tried at a real PC power-on.

## PSRAM hardening

PSRAM runs at 40 MHz with ECC. Until 2026-10-28 it ran at 80 MHz without
ECC, and from 10-25 to 10-28 the board kept crashing.

**The crashes.** Every one hit data kept in PSRAM: a lwIP timer pointer with
one bit flipped (`0x3c6dda68` read back as `0x3d6dda68`), free-list pointers
in the PSRAM heap, TLS records failing their MAC check, and the socket VFS
function pointers. Most were cache errors (exccause 0x47). The heap canaries
next to the damage were intact, a pattern test (`bench psram 2`) found no bad
words with the board idle, and two code sweeps fixed 11 bugs but none that
wrote into those structures.

**The bitflip.** At 14:43 on 10-28 the PC was woken, and the board browned
out and restarted. The new run's first message, "Board restarted after
brownout (supply voltage dropped)", reached Discord as "Boird resuasted agter
browno}t ({upply)vom|age!droypee)". Each wrong letter is the right one with a
single bit turned from 0 to 1. The string is correct in flash, so its copy in
PSRAM had gone bad. Seconds later a debug heap guard (since removed) found three PSRAM canaries
overwritten, one with the start of a Discord gateway message, and the board
crashed. The cause is electrical: the board runs from the motherboard's 5 V,
which sags as the PC powers on ([power-and-night.md](power-and-night.md#power-on-brownout))
and dips under load.

**Why 40 MHz.** At 80 MHz, ESP-IDF tunes the MSPI read timing at every boot.
A boot after a brownout runs that tuning while the supply is still low, and
the board keeps that timing for the whole run, which fits the garbled boot.
At 40 MHz there is no tuning (IDF only tunes above 40 MHz) and each bit has
twice the time on the bus, so a dip in the supply has more margin before reads
go wrong. That matters because some crashes came 7 to 20 minutes into a run
with the PC on and no power event, which a bad boot tuning does not explain.

**The rest of the fix** (commit f366c8b):
- ECC corrects single-bit errors. 512 KB of the 8 MB holds the check bits,
  leaving 7680 KB. The
  firmware checks the hardware's error flag every 10 s and logs
  `psram: ECC corrected ...` with the PC state. The chip's error
  counter is no use for this: it stays at 0.
- A brownout boot restarts once more after 3 s (above).
- Wi-Fi TX power is capped at 8 dBm to draw less from the shared 5 V.

**Cost:** PSRAM bandwidth roughly halves (copy 15 MB/s instead of 31), and a
full panel frame took the earlier C++ firmware 33-37 ms instead of 28-29 ms. The numbers are in
[benchmark.md](benchmark.md).
