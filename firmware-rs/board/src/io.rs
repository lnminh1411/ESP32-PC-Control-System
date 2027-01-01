//! Door buttons, the PC reset line, lights, and the chip's own health.

use alloc::{format, string::String, vec::Vec};
use core::{
    ptr::write_volatile,
    sync::atomic::{
        AtomicBool, AtomicI16,
        Ordering::{Relaxed, SeqCst},
    },
};

use esp_hal::{
    delay::Delay,
    gpio::{AnyPin, DriveStrength, Level, Output, OutputConfig, OutputSignal},
    ledc::{
        LSGlobalClkSource, Ledc, LowSpeed,
        channel::{self, Channel, ChannelHW as _, ChannelIFace as _},
        timer::{self, Timer, TimerIFace as _},
    },
    peripherals::{ASSIST_DEBUG, INTERRUPT_CORE0, INTERRUPT_CORE1, IO_MUX, Interrupt, LEDC, LPWR, RMT, RTC_TIMER, SENS, SPI0, SYSTEM, TSENS},
    ram,
    rmt::{ConfigError, Rmt, RmtConfig, TxChannel, TxConfig},
    rtc_cntl::{Rtc, RwdtStage, RwdtStageAction, SocResetReason, reset_reason},
    system::{Cpu, software_reset},
    time::{Duration, Rate},
    trapframe::TrapFrame,
    tsens::{Config, TemperatureSensor},
};
use log::warn;
use logic::{Line, PANELS};
use settings::{PIN_BL_LIST, PIN_DOOR_LIST, PIN_LED, PIN_MOBO_RST};
use static_cell::StaticCell;

const TICKS_PER_MS: u32 = 320;
const HALF_TICKS: u32 = 0x7FFF;
const CODES: usize = 48;
const PULSE_RAM: *mut u32 = 0x6001_6800 as *mut u32;
const RESET_CHANNEL: usize = 0;
const DOOR_CHANNEL: usize = 1;

const LIGHT_HZ: Rate = Rate::from_khz(20);
const LONGEST_HANG: Duration = Duration::from_secs(20);
const RECORD_TIME: Duration = Duration::from_secs(2);
const SETTLE_MS: u32 = 3000;
const ECC_CHECK_MS: u64 = 10_000;
const SENSOR_SPINS: usize = 10_000;
const USUAL_CELSIUS: i16 = 45;

const _: () = assert!(CODES as u32 * 2 * HALF_TICKS / TICKS_PER_MS > Line::Door(0).limit_ms());

fn safe_output(pin: i32) -> Output<'static> {
    // SAFETY: settings gives every pin to one user, and this part alone drives the ones passed here.
    let pin = unsafe { AnyPin::steal(pin as u8) };
    Output::new(pin, Level::Low, OutputConfig::default())
}

pub struct Pulses {
    reset: Output<'static>,
    doors: [Output<'static>; PIN_DOOR_LIST.len()],
    sent: [bool; 2],
    _channels: [TxChannel<'static, esp_hal::Blocking>; 2],
}

impl Pulses {
    pub fn new(rmt: RMT<'static>) -> Result<Self, ConfigError> {
        static DRIVER: StaticCell<Rmt<'static, esp_hal::Blocking>> = StaticCell::new();
        let reset = safe_output(PIN_MOBO_RST);
        let doors = PIN_DOOR_LIST.map(safe_output);
        let driver = DRIVER.init(Rmt::new(rmt, RmtConfig::default())?);
        let config = TxConfig::default().with_tick_rate(Rate::from_khz(TICKS_PER_MS));
        // SAFETY: nothing else in the firmware uses the RMT, whose peripheral is owned above.
        let (first, second) = unsafe { (esp_hal::peripherals::RMT_CH0::steal(), esp_hal::peripherals::RMT_CH1::steal()) };
        let channels = [driver.tx_channel(first, config)?, driver.tx_channel(second, config)?];
        Ok(Self { reset, doors, sent: [false; 2], _channels: channels })
    }

    pub fn is_active(&self, line: Line) -> bool {
        let channel = channel_of(line);
        self.sent[channel] && !RMT::regs().int_raw().read().ch_tx_end(channel as u8).bit()
    }

    pub fn pulse(&mut self, line: Line, ms: u32) -> bool {
        if self.is_active(line) {
            return false;
        }
        match line {
            Line::PcReset => OutputSignal::RMT_SIG_0.connect_to(&self.reset),
            Line::Door(door) => {
                let Some(pressed) = usize::from(door).checked_sub(1).filter(|&d| d < self.doors.len()) else { return false };
                for door in &self.doors {
                    OutputSignal::RMT_SIG_1.disconnect_from(door);
                }
                OutputSignal::RMT_SIG_1.connect_to(&self.doors[pressed]);
            }
        }
        self.start(line, ms);
        true
    }

    #[allow(dead_code)]
    pub fn time_without_pins(&mut self, line: Line, ms: u32) {
        self.release_all();
        self.start(line, ms);
    }

    fn start(&mut self, line: Line, ms: u32) {
        let channel = channel_of(line);
        self.sent[channel] = true;
        send(channel, ms.min(line.limit_ms()));
    }

    pub fn release_all(&mut self) {
        for door in &mut self.doors {
            OutputSignal::RMT_SIG_1.disconnect_from(door);
            door.set_low();
        }
        OutputSignal::RMT_SIG_0.disconnect_from(&self.reset);
        self.reset.set_low();
    }
}

fn channel_of(line: Line) -> usize {
    match line {
        Line::PcReset => RESET_CHANNEL,
        Line::Door(_) => DOOR_CHANNEL,
    }
}

fn send(channel: usize, ms: u32) {
    let rmt = RMT::regs();
    let mut left = ms * TICKS_PER_MS;
    let mut half = || {
        let ticks = left.min(HALF_TICKS);
        left -= ticks;
        if ticks > 0 { ticks | 1 << 15 } else { 0 }
    };
    for code in 0..CODES {
        let word = half() | half() << 16;
        // SAFETY: inside this channel's 48 words of RMT memory, which no transmission is reading.
        unsafe { write_volatile(PULSE_RAM.add(channel * CODES + code), word) };
    }
    rmt.int_clr().write(|w| w.ch_tx_end(channel as u8).set_bit());
    rmt.ref_cnt_rst().write(|w| w.ch(channel as u8).set_bit());
    rmt.ch_tx_conf0(channel).modify(|_, w| w.tx_conti_mode().clear_bit().mem_tx_wrap_en().clear_bit().conf_update().set_bit());
    rmt.ch_tx_conf0(channel).modify(|_, w| w.mem_rd_rst().set_bit().apb_mem_rst().set_bit().tx_start().set_bit());
}

pub struct Lights {
    panels: [Channel<'static, LowSpeed>; PANELS],
    led: Channel<'static, LowSpeed>,
}

// SAFETY: only the LEDC's fixed register address keeps this from being Send, and one owner at a time writes there.
unsafe impl Send for Lights {}

impl Lights {
    pub fn new(ledc: LEDC<'static>) -> Self {
        static TIMER: StaticCell<Timer<'static, LowSpeed>> = StaticCell::new();
        let mut ledc = Ledc::new(ledc);
        ledc.set_global_slow_clock(LSGlobalClkSource::APBClk);
        let timer = TIMER.init(ledc.timer::<LowSpeed>(timer::Number::Timer0));
        let config = timer::config::Config {
            duty: timer::config::Duty::Duty10Bit,
            clock_source: timer::LSClockSource::APBClk,
            frequency: LIGHT_HZ,
        };
        timer.configure(config).expect("20 kHz at 10 bits divides 80 MHz");
        let timer: &'static Timer<'static, LowSpeed> = timer;
        let light = |number, pin, drive| {
            let mut channel = ledc.channel(number, safe_output(pin));
            let config = channel::config::Config { timer, duty_pct: 0, drive_mode: esp_hal::gpio::DriveMode::PushPull };
            channel.configure(config).expect("the timer runs");
            // SAFETY: every two-bit value is a drive strength.
            IO_MUX::regs().gpio(pin as usize).modify(|_, w| unsafe { w.fun_drv().bits(drive as u8) });
            channel
        };
        use channel::Number::{Channel0, Channel1, Channel2, Channel3};
        let numbers = [Channel0, Channel1, Channel2];
        let panels = core::array::from_fn(|i| light(numbers[i], PIN_BL_LIST[i], DriveStrength::_40mA));
        Self { panels, led: light(Channel3, PIN_LED, DriveStrength::_20mA) }
    }

    pub fn panel(&self, panel: usize, duty: u32) {
        self.panels[panel].set_duty_hw(duty);
    }

    pub fn led(&self, duty: u32) {
        self.led.set_duty_hw(duty);
    }
}

const BROWNOUT_MARK: u32 = 0x4252_4F57;
const CRASH_MARK: u32 = 0x4352_5348;
const HANG_MARK: u32 = 0x4841_4E47;

#[ram(unstable(rtc_fast, persistent))]
static mut WHY: [u32; 1] = [0];

fn mark(why: u32) {
    // SAFETY: a plain word, written only at boot before the second core runs and right before a restart.
    unsafe { write_volatile(&raw mut WHY, [why]) };
}

/// Failed starts in a row, and the last one's reason (1 crash, 2 watchdog, 3 brownout). Readable from download mode.
#[ram(unstable(rtc_fast, persistent))]
static mut FAILED_STARTS: [u32; 2] = [0; 2];
const FAILED_STARTS_MAX: u32 = 6;
pub const SETTLED_S: u32 = 60;

/// True when the firmware failed so often before `SETTLED_S` that the board should wait in download mode: a board that
/// restarts for ever never shows up on USB, and then only its BOOT button helps.
pub fn keeps_failing(reset: Reset) -> bool {
    let why = match reset {
        Reset::Crash => 1,
        Reset::Watchdog => 2,
        Reset::Brownout => 3,
        _ => 0,
    };
    // SAFETY: one core runs this early in boot, and any bits are valid words.
    let [count, _] = unsafe { (&raw const FAILED_STARTS).read_volatile() };
    let count = if why == 0 { 0 } else { count.saturating_add(1) };
    let give_up = count >= FAILED_STARTS_MAX;
    // SAFETY: as above.
    unsafe { write_volatile(&raw mut FAILED_STARTS, [if give_up { 0 } else { count }, why]) };
    give_up
}

pub fn settled() {
    // SAFETY: plain words that only the main loop writes once the board runs.
    unsafe { write_volatile(&raw mut FAILED_STARTS, [0; 2]) };
}

#[unsafe(no_mangle)]
extern "Rust" fn custom_halt() -> ! {
    mark(CRASH_MARK);
    software_reset()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reset {
    PowerOn,
    Restart,
    Crash,
    Watchdog,
    Brownout,
    Usb,
    Other,
}

impl Reset {
    pub fn text(self) -> &'static str {
        match self {
            Self::PowerOn => "power on",
            Self::Restart => "restart",
            Self::Crash => "crash",
            Self::Watchdog => "watchdog",
            Self::Brownout => "brownout (supply voltage dropped; restarted again once it settled)",
            Self::Usb => "USB reset",
            Self::Other => "other",
        }
    }
}

pub fn begin() -> Reset {
    use SocResetReason::*;
    arm_brownout();
    // SAFETY: one core runs this early in boot, and any bits are a valid word.
    let why = unsafe { (&raw const WHY).read_volatile() }[0];
    mark(0);
    match reset_reason(Cpu::ProCpu) {
        Some(SysBrownOut) => {
            Delay::new().delay_millis(SETTLE_MS);
            mark(BROWNOUT_MARK);
            software_reset()
        }
        Some(CoreSw | CpuSw) if why == BROWNOUT_MARK => Reset::Brownout,
        Some(CoreSw | CpuSw) if why == CRASH_MARK => Reset::Crash,
        Some(CoreSw | CpuSw) if why == HANG_MARK => Reset::Watchdog,
        Some(CoreSw | CpuSw) => Reset::Restart,
        Some(CoreMwdt0 | CoreMwdt1 | CoreRtcWdt | CpuMwdt0 | CpuMwdt1 | CpuRtcWdt | SysRtcWdt | SysSuperWdt) => Reset::Watchdog,
        Some(ChipPowerOn) => Reset::PowerOn,
        Some(CoreUsbUart | CoreUsbJtag) => Reset::Usb,
        _ => Reset::Other,
    }
}

fn arm_brownout() {
    const DETECTOR: (u8, u8, u8) = (0x61, 1, 5);
    const HIGHEST: u8 = 7;
    unsafe extern "C" {
        fn esp_rom_regi2c_write_mask(block: u8, host: u8, register: u8, high_bit: u8, low_bit: u8, value: u8);
    }
    let rtc = LPWR::regs();
    rtc.fib_sel().modify(|_, w| w.bod_rst().clear_bit());
    // SAFETY: both fields take any value of their width.
    rtc.brown_out().modify(|_, w| unsafe {
        w.brown_out_ana_rst_en().clear_bit().brown_out_int_wait().bits(2).brown_out_close_flash_ena().set_bit().brown_out_pd_rf_ena().set_bit().brown_out_cnt_clr().set_bit()
    });
    // SAFETY: as above.
    rtc.brown_out().modify(|_, w| unsafe { w.brown_out_cnt_clr().clear_bit().brown_out_rst_wait().bits(0x3FF).brown_out_rst_ena().set_bit().brown_out_rst_sel().set_bit() });
    let (block, host, register) = DETECTOR;
    // SAFETY: the ROM's documented call, on the brownout detector's threshold field.
    unsafe { esp_rom_regi2c_write_mask(block, host, register, 2, 0, HIGHEST) };
    rtc.brown_out().modify(|_, w| w.brown_out_ena().set_bit());
}

const CORES: usize = 2;
const STEPS: usize = 16;
const NMI: u8 = 14;
const OTHER_CORE_SPINS: u32 = 2_000_000;
const STACKS: core::ops::Range<u32> = 0x3FC8_8000..0x3FD0_0000;
const CODE: core::ops::Range<u32> = 0x4000_0000..0x4400_0000;

#[ram(unstable(rtc_fast, persistent))]
static mut TRAILS: [u32; CORES * STEPS] = [0; CORES * STEPS];
static RECORDED: [AtomicBool; CORES] = [const { AtomicBool::new(false) }; CORES];

#[ram]
fn record(core: usize, step: usize, address: u32) {
    if step < STEPS {
        // SAFETY: inside the array; each core writes its own part, and the other's only once that core is known to be stuck.
        unsafe { write_volatile((&raw mut TRAILS).cast::<u32>().add(core * STEPS + step), address) };
    }
}

#[unsafe(no_mangle)]
#[ram]
extern "C" fn level7_interrupt(frame: &TrapFrame) -> ! {
    let core = Cpu::current() as usize;
    let other = 1 - core;
    let (mut address, mut back, mut stack) = (frame.PC, frame.A0, frame.A1);
    for step in 0..STEPS {
        record(core, step, address);
        record(core, step + 1, 0);
        if back & 0x3FFF_FFFF == 0 || !STACKS.contains(&stack) || !stack.is_multiple_of(4) {
            break;
        }
        address = (back & 0x3FFF_FFFF | 0x4000_0000) - 3;
        // SAFETY: an aligned address in internal RAM; the words below a frame hold its caller's return address and stack.
        (back, stack) = unsafe { (((stack - 16) as *const u32).read_volatile(), ((stack - 12) as *const u32).read_volatile()) };
    }
    RECORDED[core].store(true, SeqCst);
    for _ in 0..OTHER_CORE_SPINS {
        if RECORDED[other].load(SeqCst) {
            break;
        }
    }
    if !RECORDED[other].load(SeqCst) {
        record(other, 0, ASSIST_DEBUG::regs().cpu(other).rcd_pdebugpc().read().bits());
        record(other, 1, 0);
    } else if core != 0 {
        loop {
            core::hint::spin_loop();
        }
    }
    mark(HANG_MARK);
    esp_hal::rom::software_reset()
}

pub fn take_trails(reset: Reset) -> Vec<String> {
    // SAFETY: called once at boot, long before the watchdog can write here; any words are valid.
    let trails = unsafe { (&raw const TRAILS).read_volatile() };
    // SAFETY: as above.
    unsafe { write_volatile(&raw mut TRAILS, [0; CORES * STEPS]) };
    if reset != Reset::Watchdog {
        return Vec::new();
    }
    let told = trails.chunks(STEPS).enumerate().filter_map(|(core, trail)| {
        let steps: Vec<String> = trail.iter().take_while(|at| CODE.contains(at)).map(|at| format!("0x{at:x}")).collect();
        (!steps.is_empty()).then(|| format!("crash: core {core} hung, backtrace {}", steps.join(" ")))
    });
    told.collect()
}

pub struct Watchdog(Rtc<'static>);

impl Watchdog {
    pub fn start(timer: RTC_TIMER<'static>) -> Self {
        let mut rtc = Rtc::new(timer);
        rtc.rwdt.set_timeout(RwdtStage::Stage0, LONGEST_HANG);
        rtc.rwdt.set_timeout(RwdtStage::Stage1, RECORD_TIME);
        rtc.rwdt.enable();
        rtc.rwdt.set_stage_action(RwdtStage::Stage1, RwdtStageAction::ResetSystem);
        rtc.rwdt.feed();
        LPWR::regs().int_ena().reset();
        rtc.rwdt.clear_interrupt();
        rtc.rwdt.listen();
        let source = Interrupt::RTC_CORE as usize;
        // SAFETY: 14 is the CPU's unmaskable interrupt, which only level7_interrupt serves and nothing else uses.
        INTERRUPT_CORE0::regs().core_0_intr_map(source).write(|w| unsafe { w.map().bits(NMI) });
        // SAFETY: as above.
        INTERRUPT_CORE1::regs().core_1_intr_map(source).write(|w| unsafe { w.map().bits(NMI) });
        Self(rtc)
    }

    pub fn follow_cores(&self) {
        SYSTEM::regs().cpu_peri_clk_en().modify(|_, w| w.assist_debug_clk_en().set_bit());
        SYSTEM::regs().cpu_peri_rst_en().modify(|_, w| w.assist_debug_rst().clear_bit());
        for core in 0..CORES {
            let cpu = ASSIST_DEBUG::regs().cpu(core);
            cpu.rcd_pdebugenable().write(|w| w.rcd_pdebugenable().set_bit());
            cpu.rcd_recording().write(|w| w.rcd_recording().set_bit());
        }
    }

    pub fn feed(&mut self) {
        self.0.rwdt.feed();
    }
}

pub struct ChipTemp(Option<TemperatureSensor<'static>>);

impl ChipTemp {
    pub fn new(sensor: TSENS<'static>) -> Self {
        Self(TemperatureSensor::new(sensor, Config::default()).inspect_err(|e| warn!("chip temperature: {e:?}")).ok())
    }

    pub fn celsius(&mut self) -> Option<f32> {
        let sensor = self.0.as_mut()?;
        if !sensor_answers() {
            power_sensor();
            return None;
        }
        let celsius = sensor.get_temperature().to_celsius()?;
        CELSIUS.store(celsius as i16, Relaxed);
        Some(celsius)
    }
}

static CELSIUS: AtomicI16 = AtomicI16::new(USUAL_CELSIUS);

fn sensor_answers() -> bool {
    let control = SENS::regs().sar_tsens_ctrl();
    control.modify(|_, w| w.sar_tsens_dump_out().set_bit());
    (0..SENSOR_SPINS).any(|_| control.read().sar_tsens_ready().bit_is_set())
}

fn power_sensor() {
    let sens = SENS::regs();
    sens.sar_tsens_ctrl().modify(|_, w| w.sar_tsens_dump_out().clear_bit().sar_tsens_power_up_force().set_bit().sar_tsens_power_up().set_bit());
    // SAFETY: 1 keeps the sensor powered, as esp-hal sets it when it starts the sensor.
    sens.sar_tsens_ctrl2().modify(|_, w| unsafe { w.sar_tsens_xpd_force().bits(1) });
}

#[unsafe(no_mangle)]
#[ram]
extern "C" fn phy_set_tsens_power(_radio_wants_it: bool) {}

#[unsafe(no_mangle)]
#[ram]
extern "C" fn phy_get_tsens_value() -> i16 {
    CELSIUS.load(Relaxed)
}

#[derive(Clone, Copy, Debug)]
pub struct Heap {
    pub internal_free: usize,
    pub psram_free: usize,
}

pub fn heap() -> Heap {
    use esp_alloc::{HEAP, MemoryCapability::{External, Internal}};
    Heap { internal_free: HEAP.free_caps(Internal.into()), psram_free: HEAP.free_caps(External.into()) }
}

pub struct EccWatch {
    checked_ms: u64,
    seen: u32,
}

impl EccWatch {
    pub fn start(now_ms: u64) -> Self {
        let spi = SPI0::regs();
        // SAFETY: one error is a valid threshold for the interrupt flag.
        spi.ecc_ctrl().modify(|_, w| unsafe { w.ecc_err_int_num().bits(1) });
        spi.spi_smem_ac().modify(|_, w| w.spi_smem_ecc_err_int_en().set_bit());
        spi.int_clr().write(|w| w.ecc_err().clear_bit_by_one());
        Self { checked_ms: now_ms, seen: 0 }
    }

    pub fn poll(&mut self, now_ms: u64, pc: &str) -> Option<String> {
        if now_ms.saturating_sub(self.checked_ms) < ECC_CHECK_MS {
            return None;
        }
        self.checked_ms = now_ms;
        let spi = SPI0::regs();
        if !spi.int_raw().read().ecc_err().bit() {
            return None;
        }
        self.seen += 1;
        let (at, address) = (spi.ecc_err_bit().read(), spi.ecc_err_addr().read().bits());
        spi.int_clr().write(|w| w.ecc_err().clear_bit_by_one());
        let (part, bit) = if at.ecc_byte_err().bit() { ("check byte", at.ecc_chk_err_bit().bits()) } else { ("data", at.ecc_data_err_bit().bits()) };
        Some(format!(
            "psram: ECC corrected a read error in the last 10 s, at PSRAM 0x{address:06x} {part} bit {bit} (PC {pc}, {} such spells since boot)",
            self.seen
        ))
    }
}
