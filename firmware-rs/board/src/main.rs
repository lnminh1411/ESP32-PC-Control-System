//! Boot order, the executors of both cores, the log, and what is known about the last crash.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};
use core::{
    fmt::{self, Write},
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use embassy_executor::{SendSpawner, Spawner};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel, signal::Signal};
use embassy_time::{Instant, Timer};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    peripherals::{GPIO19, GPIO20, GPIO43, GPIO44, UART0, USB_FS, WIFI},
    psram::{Psram, PsramConfig, PsramMode, SpiRamFreq},
    ram,
    rng::{Rng, Trng},
    system::{Cpu, Stack},
    timer::timg::TimerGroup,
};
use esp_rtos::{
    embassy::Executor,
    thread::{self, ThreadSpawner},
};
use log::{LevelFilter, Log, Metadata, Record, info};
use static_cell::StaticCell;

use app::{App, Parts};
use display::Display;
use faces::pc;
use files::{Files, Part};
use io::{ChipTemp, Lights, Pulses, Reset, Watchdog};
use logic::Rules;
use store::Store;
use uart::Console;
use usb::Usb;

mod app;
mod bench;
mod bot;
mod display;
mod files;
mod http;
mod io;
mod music;
mod panels;
mod store;
mod uart;
mod usb;
mod wifi;

esp_bootloader_esp_idf::esp_app_desc!();

const INTERNAL_HEAP: usize = 108 * 1024;
const APP_STACK: usize = 48 * 1024;
const DEVICES_STACK: usize = 12 * 1024;
const DEVICES_PRIORITY: usize = 5;
const LINES_MAX: usize = 64;
const NOTES: usize = 1024;

pub static LINES: Channel<CriticalSectionRawMutex, String, LINES_MAX> = Channel::new();
pub static LINES_LOST: AtomicU32 = AtomicU32::new(0);
pub static NETWORK_CORE_S: AtomicU32 = AtomicU32::new(0);
static OPEN: Signal<CriticalSectionRawMutex, (Usb, Option<Console>, SendSpawner)> = Signal::new();

#[ram(unstable(rtc_fast, persistent))]
static mut CRASH: [u8; NOTES] = [0; NOTES];
#[ram(unstable(rtc_fast, persistent))]
static mut CRASH_LENGTH: u32 = 0;

struct CrashNotes;

impl Write for CrashNotes {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        uart::print_now(text);
        // SAFETY: only the panicking core writes here, and it restarts the chip afterwards.
        let (used, notes) = unsafe { ((&raw const CRASH_LENGTH).read_volatile() as usize, (&raw mut CRASH).as_mut()) };
        let Some(notes) = notes else { return Ok(()) };
        let room = notes.get_mut(used..).unwrap_or_default();
        let count = room.len().min(text.len());
        room[..count].copy_from_slice(&text.as_bytes()[..count]);
        // SAFETY: as above.
        unsafe { (&raw mut CRASH_LENGTH).write_volatile((used.min(NOTES) + count) as u32) };
        Ok(())
    }
}

fn take_crash_notes(reset: Reset) -> Vec<String> {
    // SAFETY: called once at boot, before the logger and the second core run; any bytes are valid.
    let (length, notes) = unsafe { ((&raw const CRASH_LENGTH).read_volatile() as usize, (&raw const CRASH).read_volatile()) };
    // SAFETY: as above.
    unsafe { (&raw mut CRASH_LENGTH).write_volatile(0) };
    let trails = io::take_trails(reset);
    if reset != Reset::Crash {
        return trails;
    }
    let text = String::from_utf8_lossy(&notes[..length.min(NOTES)]);
    let (frames, words): (Vec<&str>, Vec<&str>) = text.lines().filter(|l| !l.trim_matches('=').is_empty()).partition(|l| l.starts_with("0x"));
    let mut lines: Vec<String> = words.iter().map(|line| format!("crash: {line}")).collect();
    if !frames.is_empty() {
        lines.push(format!("crash: backtrace {}", frames.join(" ")));
    }
    lines
}

struct Logger;

impl Log for Logger {
    fn enabled(&self, _: &Metadata) -> bool {
        true
    }

    fn log(&self, record: &Record) {
        if record.target().starts_with("esp_backtrace") {
            let _ = writeln!(CrashNotes, "{}", record.args());
        } else if LINES.try_send(format!("{}", record.args())).is_err() {
            LINES_LOST.fetch_add(1, Relaxed);
        }
    }

    fn flush(&self) {}
}

struct Ports {
    usb: USB_FS<'static>,
    dp: GPIO20<'static>,
    dm: GPIO19<'static>,
    uart: UART0<'static>,
    rx: GPIO44<'static>,
    tx: GPIO43<'static>,
}

#[embassy_executor::task]
async fn open_ports(ports: Ports) {
    // SAFETY: this task runs in the executor that polls it, and the spawner stays there.
    let spawner = unsafe { Spawner::for_current_executor() }.await;
    let uart = Console::start(spawner, ports.uart, ports.rx, ports.tx).inspect_err(|e| info!("uart: no console ({e:?})")).ok();
    let usb = Usb::start(spawner, ports.usb, ports.dp, ports.dm);
    spawner.spawn(app::send_to_pc(usb).unwrap());
    OPEN.signal((usb, uart, spawner.make_send()));
}

fn start_network(spawner: Spawner, radio: WIFI<'static>) {
    let Some(radio) = wifi::start(radio) else { return };
    spawner.spawn(wifi::run(radio.runner).unwrap());
    spawner.spawn(wifi::keep_joined(radio.controller, radio.stack).unwrap());
    let net = match Trng::try_new().map_err(|e| format!("{e:?}")).and_then(|random| http::Net::new(radio.stack, random).map_err(|e| format!("{e}"))) {
        Ok(net) => net,
        Err(why) => return info!("net: no TLS ({why}), Discord, weather and location are off"),
    };
    spawner.spawn(http::network_time(net).unwrap());
    spawner.spawn(http::rest(net).unwrap());
    spawner.spawn(http::errands(net).unwrap());
    spawner.spawn(http::wake_calls(net).unwrap());
    if !settings::ANTHROPIC_API_KEY.is_empty() {
        spawner.spawn(http::claude(net).unwrap());
    }
    spawner.spawn(http::phone_location(net).unwrap());
    spawner.spawn(http::web_server(net).unwrap());
    spawner.spawn(http::local_name(net).unwrap());
    if !settings::DISCORD_TOKEN.is_empty() {
        spawner.spawn(http::discord_gateway(net).unwrap());
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    let pulses = Pulses::new(p.RMT).expect("the RMT clock divides");
    let reset = io::begin();
    if io::keeps_failing(reset) {
        usb::enter_downloader();
    }
    let watchdog = Watchdog::start(p.RTC_TIMER);

    let config = PsramConfig { mode: PsramMode::OctalSpi, ram_frequency: SpiRamFreq::Freq40m, ecc: true, ..Default::default() };
    let psram = Psram::new(p.PSRAM, config);
    esp_alloc::psram_allocator!(&psram);
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: esp_bootloader_esp_idf::RECLAIMED_MEMORY_SIZE);
    esp_alloc::heap_allocator!(size: INTERNAL_HEAP);
    let crash = take_crash_notes(reset);
    if log::set_logger(&Logger).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
    esp_rtos::start_with_idle_hook(TimerGroup::new(p.TIMG0).timer0, bench::idle);

    let flash = files::share(p.FLASH);
    let mut store = Store::new(flash);
    let rules = Rules::load(&mut store, Rng::new().random());
    let lights = Lights::new(p.LEDC);

    static DEVICES: StaticCell<thread::Stack<DEVICES_STACK>> = StaticCell::new();
    let ports = Ports { usb: p.USB_FS, dp: p.GPIO20, dm: p.GPIO19, uart: p.UART0, rx: p.GPIO44, tx: p.GPIO43 };
    ThreadSpawner::from_static(DEVICES.init(thread::Stack::new())).with_name("devices").with_priority(DEVICES_PRIORITY).with_pinned_to(Cpu::ProCpu).spawn(
        move || {
            static EXECUTOR: StaticCell<Executor> = StaticCell::new();
            EXECUTOR.init(Executor::new()).run(|spawner| spawner.spawn(open_ports(ports).unwrap()));
        },
    );
    let (usb, uart, devices) = OPEN.wait().await;

    let labels = pc::Config {
        gpu1_label: settings::PC_GPU1_LABEL,
        gpu2_label: settings::PC_GPU2_LABEL,
        drive_label: settings::PC_DRIVE_LABEL,
        drive_warn_pct: settings::PC_DRIVE_WARN_PCT.into(),
        drive_bad_pct: settings::PC_DRIVE_BAD_PCT.into(),
    };
    let files = flash.map(|flash| Files::open(Part::new(flash, files::FILES), files::FILES));
    let display = Display::start(devices, p.SPI2, p.DMA_CH0, labels, &mut store, files);
    let chip = ChipTemp::new(p.TSENS);
    devices.spawn(app::feed_music(usb, display.music()).unwrap());
    let parts = Parts { pulses, watchdog, reset, crash, lights, store, rules, display, flash, chip, usb, uart };

    static STACK: StaticCell<Stack<APP_STACK>> = StaticCell::new();
    let stack = STACK.init(Stack::new());
    bench::watch_stacks(stack);
    esp_rtos::start_second_core(p.CPU_CTRL, stack, move || {
        // here, not before: it reads the saved songs and windows, which overflowed the first core's stack: that one only gets
        // the RAM that is left over
        let app = App::new(parts);
        static EXECUTOR: StaticCell<Executor> = StaticCell::new();
        EXECUTOR.init(Executor::new()).run(|spawner| spawner.spawn(app::run(spawner, app).unwrap()));
    });

    start_network(spawner, p.WIFI);
    loop {
        NETWORK_CORE_S.store(Instant::now().as_secs() as u32, Relaxed);
        Timer::after_secs(1).await;
    }
}
