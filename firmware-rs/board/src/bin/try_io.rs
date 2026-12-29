//! Try-out for the board's own hardware: lights fade, health and saved settings print. Pulses only the RMT, with no pin on it.

#![no_std]
#![no_main]

extern crate alloc;

use embassy_executor::Spawner;
use embassy_time::{Instant, Timer};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    psram::{Psram, PsramConfig, PsramMode, SpiRamFreq},
    ram,
    timer::timg::TimerGroup,
};
use io::{ChipTemp, EccWatch, Lights, Pulses, Watchdog};
use log::info;
use logic::{Line, PANELS, PWM_MAX, Saved as _};
use store::Store;

#[allow(dead_code)]
#[path = "../files.rs"]
mod files;
#[allow(dead_code)]
#[path = "../io.rs"]
mod io;
#[allow(dead_code)]
#[path = "../store.rs"]
mod store;

esp_bootloader_esp_idf::esp_app_desc!();

#[esp_rtos::main]
async fn main(_spawner: Spawner) {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    esp_log::init_usb!(p);
    let mut pulses = Pulses::new(p.RMT).expect("the RMT clock divides");
    let reset = io::begin();
    let lights = Lights::new(p.LEDC);
    let mut watchdog = Watchdog::start(p.RTC_TIMER);

    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: esp_bootloader_esp_idf::RECLAIMED_MEMORY_SIZE);
    let config = PsramConfig { mode: PsramMode::OctalSpi, ram_frequency: SpiRamFreq::Freq40m, ecc: true, ..Default::default() };
    let psram = Psram::new(p.PSRAM, config);
    esp_alloc::psram_allocator!(&psram);
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0);

    let mut ecc = EccWatch::start(Instant::now().as_millis());
    let mut temperature = ChipTemp::new(p.TSENS);
    let mut store = Store::new(files::share(p.FLASH));
    info!("reset: {}", reset.text());
    info!("saved: bl0 {:?}, led {:?}, night {:?}", store.u8("disp", "bl0"), store.u8("led", "pct"), store.u8("night", "on"));

    pulses.release_all();
    for (line, ms) in [(Line::PcReset, 200), (Line::Door(1), 5000), (Line::Door(1), 60_000)] {
        let started = Instant::now();
        pulses.time_without_pins(line, ms);
        while pulses.is_active(line) {
            watchdog.feed();
            Timer::after_millis(1).await;
        }
        info!("pulse {line:?} {ms} ms asked: {} ms", started.elapsed().as_millis());
    }

    let mut duty = 0;
    loop {
        watchdog.feed();
        duty = (duty + 8) % PWM_MAX;
        (0..PANELS).for_each(|panel| lights.panel(panel, duty));
        lights.led(duty);
        if duty < 8 {
            info!("{:?} C, {:?}", temperature.celsius(), io::heap());
        }
        if let Some(line) = ecc.poll(Instant::now().as_millis(), "unknown") {
            info!("{line}");
        }
        Timer::after_millis(20).await;
    }
}
