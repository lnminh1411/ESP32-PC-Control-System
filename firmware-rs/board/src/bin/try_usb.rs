//! Try-out for the USB link: answers the helper's challenge, echoes parsed commands, prints what arrives. Acts on nothing.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;

use embassy_executor::Spawner;
use embassy_time::{Duration, Instant, with_timeout};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    peripherals::LPWR,
    psram::{Psram, PsramConfig, PsramMode, SpiRamFreq},
    ram,
    rtc_cntl::{Rtc, RwdtStage, RwdtStageAction},
    timer::timg::TimerGroup,
};
use link::{Received, console, lines::Lines, log::clean, pc_state::PcState, receive, stats::Stats};
use usb::{Levels, Port, Usb};

#[allow(dead_code)]
#[path = "../io.rs"]
mod io;
#[allow(dead_code)]
#[path = "../usb.rs"]
mod usb;

esp_bootloader_esp_idf::esp_app_desc!();

const CHECK: Duration = Duration::from_millis(20);
const REPORT_MS: u64 = 5000;
const RUN: esp_hal::time::Duration = esp_hal::time::Duration::from_secs(100);
const SECOND: u32 = 0x7E57_05B2;

#[ram(unstable(rtc_fast, persistent))]
static mut STARTED: u32 = 0;

fn second_start() -> bool {
    let flag = &raw mut STARTED;
    // SAFETY: only this call touches the flag, once, before any task runs.
    let second = unsafe { flag.read_volatile() } == SECOND;
    // SAFETY: as above.
    unsafe { flag.write_volatile(if second { 0 } else { SECOND }) };
    second
}

#[embassy_executor::task]
async fn count_levels(usb: Usb) {
    let (mut frames, mut lost, mut last) = (0_u32, 0_u32, None::<u8>);
    loop {
        let Levels { seq, levels } = usb.levels().await;
        frames += 1;
        lost += last.map_or(0, |last| u32::from(seq.wrapping_sub(last).wrapping_sub(1)));
        last = Some(seq);
        if frames.is_multiple_of(150) {
            usb.print(&format!("levels: {frames} frames, {lost} lost, last {levels:?}\n"));
        }
    }
}

#[esp_hal::main]
async fn main(spawner: Spawner) {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    if second_start() {
        LPWR::regs().usb_conf().modify(|_, w| w.sw_hw_usb_phy_sel().clear_bit().sw_usb_phy_sel().clear_bit());
        loop {
            esp_hal::delay::Delay::new().delay_millis(1000);
        }
    }
    let mut rtc = Rtc::new(p.RTC_TIMER);
    rtc.rwdt.set_timeout(RwdtStage::Stage0, RUN);
    rtc.rwdt.set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetCore);
    rtc.rwdt.enable();
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0);
    let config = PsramConfig { mode: PsramMode::OctalSpi, ram_frequency: SpiRamFreq::Freq40m, ecc: true, ..Default::default() };
    let psram = Psram::new(p.PSRAM, config);
    esp_alloc::psram_allocator!(&psram);

    let usb = Usb::start(spawner, p.USB_FS, p.GPIO20, p.GPIO19);
    spawner.spawn(count_levels(usb).unwrap());

    let mut ports = [Port::Cdc, Port::Bulk, Port::Hid].map(|port| (port, Lines::default(), 0_usize));
    let (mut stats, mut pc, mut report_ms, mut asked) = (Stats::default(), PcState::default(), 0, 0.0);
    let mut buffer = [0; 256];
    loop {
        let _ = with_timeout(CHECK, usb.arrived()).await;
        let now_ms = Instant::now().as_millis();
        while let Some((event, at_ms)) = usb.event() {
            usb.print(&format!("{}\n", pc.usb(event, at_ms).1));
        }
        for (port, lines, total) in &mut ports {
            loop {
                let count = usb.read(*port, &mut buffer);
                if count == 0 {
                    break;
                }
                *total += count;
                let mut bytes = &buffer[..count];
                while let Some(line) = lines.next(&mut bytes) {
                    match receive(&line, &mut stats, settings::LINK_KEY, now_ms) {
                        Some(Received::Answer(answer)) if *port == Port::Cdc => {
                            usb.print(&answer);
                        }
                        Some(Received::Answer(answer)) => {
                            usb.send_line(&answer).await;
                        }
                        Some(Received::Command(command)) => {
                            usb.print(&format!("{}\n", clean(format!("{port:?}: {:?}", console::parse(command)))));
                        }
                        Some(Received::Cover(line) | Received::TextImage(line)) if !line[3..].starts_with("d ") => {
                            usb.print(&format!("{line}\n"));
                        }
                        _ => {}
                    }
                }
            }
        }
        let art = stats.at(now_ms).num("media.art_id");
        if art > 0.0 && art != asked && usb.send_line(&format!("!art {art}\n")).await {
            asked = art;
        }
        if now_ms >= report_ms {
            report_ms = now_ms + REPORT_MS;
            let (numbers, texts) = stats.counts();
            let bytes = ports.each_ref().map(|p| p.2);
            usb.print(&format!("pc {} | {numbers} numbers, {texts} texts, {} | cdc, bulk, hid bytes {bytes:?}\n", pc.get().name(), stats.at(now_ms).state()));
        }
    }
}
