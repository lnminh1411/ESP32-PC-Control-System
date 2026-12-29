//! Try-out for the screens: three faces with sample values, GIFs beside the music ring, GIFs everywhere, then timings. Idles after 100 s.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String, vec::Vec};

use base64::{Engine, prelude::BASE64_STANDARD};
use display::{Display, Now};
use embassy_executor::Spawner;
use embassy_time::{Instant, Timer};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    interrupt::Priority,
    psram::{Psram, PsramConfig, PsramMode, SpiRamFreq},
    ram,
    system::Stack,
    timer::timg::TimerGroup,
};
use esp_rtos::embassy::{Executor, InterruptExecutor};
use faces::{Clock, Cyclone, Rain, Scene, Stats, View, diag::{Listing, Status}, pc, screens::Presence};
use files::{Files, Part, SharedFlash};
use io::Lights;
use log::info;
use logic::{Action, PWM_MAX, Saved};
use music::Music;
use static_cell::{ConstStaticCell, StaticCell};

#[path = "../bench.rs"]
#[allow(dead_code)]
mod bench;
#[path = "../display.rs"]
#[allow(dead_code)]
mod display;
#[path = "../files.rs"]
#[allow(dead_code)]
mod files;
#[path = "../io.rs"]
#[allow(dead_code)]
mod io;
#[path = "../music.rs"]
#[allow(dead_code)]
mod music;
#[path = "../panels.rs"]
#[allow(dead_code)]
mod panels;

esp_bootloader_esp_idf::esp_app_desc!();

const FACES_MS: u64 = 20_000;
const RING_MS: u64 = 40_000;
const GIFS_MS: u64 = 60_000;
const END_MS: u64 = 100_000;
const REPORT_MS: u64 = 5_000;
const ART: u32 = 7;
const SIDE: usize = 144;

struct Defaults;

impl Saved for Defaults {
    fn u8(&mut self, space: &str, key: &str) -> Option<u8> {
        let panel = ["view0", "view1", "view2"].iter().position(|k| space == "disp" && *k == key)?;
        Some([View::Pc, View::Media, View::Ai][panel] as u8)
    }

    fn i8(&mut self, _: &str, _: &str) -> Option<i8> {
        None
    }

    fn u32(&mut self, _: &str, _: &str) -> Option<u32> {
        None
    }

    fn str(&mut self, _: &str, _: &str) -> Option<String> {
        None
    }

    fn blob(&mut self, _: &str, _: &str) -> Option<Vec<u8>> {
        None
    }
}

const NUMBERS: [(&str, f64); 31] = [
    ("uptime", 17894.0),
    ("cpu_load", 54.0),
    ("cpu_clock", 5290.0),
    ("cpu_temp", 48.0),
    ("ram_used", 35.3),
    ("ram_free", 28.2),
    ("ram_load", 55.6),
    ("gpu1_load", 12.0),
    ("gpu1_temp", 32.0),
    ("gpu1_clock", 64.0),
    ("gpu1_vram", 2020.0),
    ("gpu1_vramt", 8176.0),
    ("gpu2_load", 3.0),
    ("gpu2_temp", 27.0),
    ("gpu2_clock", 210.0),
    ("gpu2_vram", 430.0),
    ("gpu2_vramt", 6144.0),
    ("cpu_fan", 1301.0),
    ("sys_fan", 1110.0),
    ("gpu1_fan", 1479.0),
    ("gpu2_fan", 1616.0),
    ("c_used", 411.0),
    ("c_total", 920.0),
    ("net_down", 2_400_000.0),
    ("net_up", 180_000.0),
    ("media.ok", 1.0),
    ("media.playing", 1.0),
    ("media.art_id", ART as f64),
    ("media.pos_s", 61.0),
    ("media.len_s", 240.0),
    ("media.vol", 40.0),
];
const TEXTS: [(&str, &str); 4] =
    [("media.title", "A sample title that is too long to fit"), ("media.artist", "Sample artist"), ("media.source", "Sample"), ("pc.vpn", "none")];

struct Sample;

impl Stats for Sample {
    fn num(&self, key: &str) -> f64 {
        NUMBERS.iter().find(|n| n.0 == key).map_or(f64::NAN, |n| n.1)
    }

    fn text(&self, key: &str) -> &str {
        TEXTS.iter().find(|t| t.0 == key).map_or("", |t| t.1)
    }
}

impl Listing for Sample {
    fn numbers(&self) -> usize {
        NUMBERS.len()
    }

    fn number_at(&self, i: usize) -> (&str, f64) {
        NUMBERS[i]
    }

    fn texts(&self) -> usize {
        TEXTS.len()
    }

    fn text_at(&self, i: usize) -> (&str, &str) {
        TEXTS[i]
    }

    fn fresh(&self) -> bool {
        true
    }
}

struct Serial;

impl bench::Host for Serial {
    fn log(&mut self, line: &str) {
        info!("{line}");
    }

    fn feed(&mut self) {}

    async fn print(&mut self, _: &str) -> bool {
        false
    }

    fn chip_temp(&mut self) -> f32 {
        f32::NAN
    }
}

fn now(seq: u32, rain: &Rain<'static>, cyclone: &Cyclone<'static>, show: impl FnOnce(Now<Sample>)) {
    let now_ms = Instant::now().as_millis();
    let presence = Presence { pc_on: true, ..Default::default() };
    let scene = Scene {
        now_ms,
        stats: &Sample,
        seq,
        clock: None::<Clock>,
        presence,
        going_age_ms: 0,
        warnings: &[],
        warn_average_ms: 0,
        levels: Default::default(),
        weather: None,
        rain,
        cyclone,
    };
    let status = Status { uptime_s: now_ms / 1000, ..Default::default() };
    show(Now { scene, status, pc_off: false, going_holds_screens: false, chip_temp: f32::NAN });
}

fn send_cover(display: &mut Display) {
    let pixels: Vec<u8> = (0..SIDE * SIDE)
        .step_by(2)
        .flat_map(|i| {
            let (r, g) = ((i / SIDE * 16 / SIDE) as u8, (i % SIDE * 16 / SIDE) as u8);
            [r << 4 | g, 0x80 | r, g << 4 | 8]
        })
        .collect();
    let cover = &mut display.faces.cover;
    cover.line(&format!("@a begin {ART} {SIDE} {SIDE} 444"));
    for part in pixels.chunks(384) {
        cover.line(&format!("@a d {}", BASE64_STANDARD.encode(part)));
    }
    let crc = esp_hal::rom::crc::crc32_le(0, &pixels);
    cover.line(&format!("@a end {ART} {crc:08x}"));
}

#[embassy_executor::task]
async fn play(music: Music) {
    let mut seq = 0_u8;
    loop {
        let phase = Instant::now().as_millis() / 40;
        music.put(seq, &core::array::from_fn(|band| 90 + ((phase as usize + band * 37) % 160) as u8));
        seq = seq.wrapping_add(1);
        Timer::after_millis(33).await;
    }
}

fn try_files(display_files: &mut Files<Part>) {
    let data: Vec<u8> = (0..9001_u32).map(|i| (i * 7) as u8).collect();
    let started = Instant::now();
    let wrote = display_files.write("try.bin", &data);
    let ms = started.elapsed().as_millis();
    let same = display_files.read("try.bin").as_deref() == Some(&data[..]);
    let gone = display_files.remove("try.bin") && display_files.read("try.bin").is_none();
    info!("files: wrote 9001 B {wrote} in {ms} ms, read back {same}, removed {gone}");
}

#[embassy_executor::task]
async fn show(mut display: Display, flash: Option<&'static SharedFlash>) {
    let (rain, cyclone) = (Rain::default(), Cyclone::default());
    let mut perf = bench::Perf::default();
    let (mut stage, mut reported, mut passes) = (0, 0, 0_u32);
    send_cover(&mut display);
    loop {
        let ms = Instant::now().as_millis();
        let next = [FACES_MS, RING_MS, GIFS_MS].iter().filter(|&&at| ms >= at).count();
        if next != stage {
            stage = next;
            match stage {
                1 => [0, 2].into_iter().for_each(|panel| display.set_view(panel, View::Gif)),
                2 => display.set_view(1, View::Gif),
                _ => break,
            }
            info!("stage {stage}");
        }
        let mut soon = false;
        now((ms / 500) as u32, &rain, &cyclone, |now| {
            let outcome = display.service(&now);
            soon = outcome.soon;
            for action in outcome.actions {
                if let Action::Log(line) = action {
                    info!("{line}");
                }
            }
        });
        passes += 1;
        if ms - reported >= REPORT_MS {
            reported = ms;
            info!("{passes} passes");
            passes = 0;
            for line in perf.report(&display).into_iter().chain(display.fps()).chain(display.music().report()) {
                info!("{line}");
            }
        }
        if soon {
            embassy_futures::yield_now().await;
        } else {
            Timer::after_millis(2).await;
        }
    }
    let started = Instant::now();
    let shot = display.shot(1).await;
    info!("shot: {} pixels in {} ms", shot.len(), started.elapsed().as_millis());
    let scene_ms = Instant::now().as_millis();
    let scene = Scene {
        now_ms: scene_ms,
        stats: &Sample,
        seq: 0,
        clock: None,
        presence: Presence { pc_on: true, ..Default::default() },
        going_age_ms: 0,
        warnings: &[],
        warn_average_ms: 0,
        levels: Default::default(),
        weather: None,
        rain: &rain,
        cyclone: &cyclone,
    };
    let now = Now { scene, status: Status::default(), pc_off: false, going_holds_screens: false, chip_temp: f32::NAN };
    for panel in 0..panels::COUNT {
        display.set_view(panel, [View::Pc, View::Media, View::Ai][panel]);
    }
    while Instant::now().as_millis() < scene_ms + 1000 {
        display.service(&now);
        Timer::after_millis(2).await;
    }
    bench::run("all", &mut Serial, &mut display, flash, &now).await;
    while Instant::now().as_millis() < END_MS {
        Timer::after_millis(100).await;
    }
    info!("done, idle");
}

#[esp_rtos::main]
async fn main(_spawner: Spawner) {
    static STACK: ConstStaticCell<Stack<32768>> = ConstStaticCell::new(Stack::new());
    static CORE0: StaticCell<InterruptExecutor<2>> = StaticCell::new();
    static CORE1: StaticCell<Executor> = StaticCell::new();

    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    esp_log::init_usb!(p);
    let config = PsramConfig { mode: PsramMode::OctalSpi, ram_frequency: SpiRamFreq::Freq40m, ecc: true, ..Default::default() };
    let psram = Psram::new(p.PSRAM, config);
    esp_alloc::psram_allocator!(&psram);
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: esp_bootloader_esp_idf::RECLAIMED_MEMORY_SIZE);
    esp_rtos::start_with_idle_hook(TimerGroup::new(p.TIMG0).timer0, bench::idle);

    let lights = Lights::new(p.LEDC);
    let flash = files::share(p.FLASH);
    let mut store = flash.map(|f| Files::open(Part::new(f, files::FILES), files::FILES));
    if let Some(store) = &mut store {
        try_files(store);
    }
    let core0 = CORE0.init(InterruptExecutor::new(p.FROM_CPU_INTR2)).start(Priority::Priority2);
    let config =
        pc::Config { gpu1_label: "GPU 1", gpu2_label: "GPU 2", drive_label: "C:", drive_warn_pct: 80.0, drive_bad_pct: 92.0 };
    let display = Display::start(core0, p.SPI2, p.DMA_CH0, config, &mut Defaults, store);
    core0.spawn(play(display.music()).unwrap());

    let stack = STACK.take();
    bench::watch_stacks(stack);
    esp_rtos::start_second_core(p.CPU_CTRL, stack, move || {
        CORE1.init(Executor::new()).run(|spawner| spawner.spawn(show(display, flash).unwrap()));
    });
    Timer::after_millis(600).await;
    (0..panels::COUNT).for_each(|panel| lights.panel(panel, PWM_MAX * 60 / 100));
    Timer::after_millis(END_MS).await;
    (0..panels::COUNT).for_each(|panel| lights.panel(panel, 0));
    core::future::pending::<()>().await;
}
