//! The USB device on the OTG port: HID, serial console and the bulk pipe to the PC helper.

use alloc::{boxed::Box, collections::VecDeque};
use core::{
    cell::RefCell,
    fmt::Write,
    pin::pin,
    sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
};

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_sync::{
    blocking_mutex::{Mutex as Lock, raw::CriticalSectionRawMutex},
    channel::Channel,
    mutex::Mutex,
    signal::Signal as Notice,
};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embassy_usb::{
    UsbDevice,
    driver::{Driver as UsbDriver, Endpoint, EndpointIn, EndpointOut},
};
use esp_hal::{
    delay::Delay,
    efuse,
    gpio::{AnyPin, Flex},
    peripherals::{GPIO19, GPIO20, LPWR, SYSTEM, USB_DEVICE, USB_FS},
    system::software_reset,
    usb::otg::{Usb as Otg, embassy_usb_device::Driver},
};
use link::{
    pc_state::UsbEvent,
    usb::{Control, LEVELS, PACKET, REPORT_LINE, REPORT_SYSTEM, Signal, device, report},
};
use static_cell::{ConstStaticCell, StaticCell};

const HID_RX: usize = 24576;
const CDC_RX: usize = 4096;
const BULK_RX: usize = 8192;
const CDC_TX: usize = 8 * 1024;
const COPY_MAX: usize = 256;
const SHORT_PACKET: usize = PACKET - 1;
const OUT_BUFFER: usize = 4 * PACKET;
const BULK_ACTIVE_MS: u32 = 3000;
const LOCK: Duration = Duration::from_millis(100);
const REPORT: Duration = Duration::from_millis(50);
const BULK_LINE: Duration = Duration::from_millis(200);
const PRINT_ALL: Duration = Duration::from_secs(2);
const WAKE: Duration = Duration::from_millis(200);
const AWAKE: Duration = Duration::from_millis(50);

type Raw = CriticalSectionRawMutex;
type Out = <Driver<'static> as UsbDriver<'static>>::EndpointOut;
type In = <Driver<'static> as UsbDriver<'static>>::EndpointIn;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    Cdc,
    Bulk,
    Hid,
}

pub struct Levels {
    pub seq: u8,
    pub levels: [u8; LEVELS],
}

pub struct Queue {
    bytes: Lock<Raw, RefCell<VecDeque<u8>>>,
    max: usize,
    pub added: Notice<Raw, ()>,
    taken: Notice<Raw, ()>,
}

impl Queue {
    pub fn new(max: usize) -> Self {
        Queue { bytes: Lock::new(RefCell::new(VecDeque::with_capacity(max))), max, added: Notice::new(), taken: Notice::new() }
    }

    pub fn push(&self, data: &[u8], whole: bool) -> usize {
        let fits = self.bytes.lock(|bytes| {
            let mut bytes = bytes.borrow_mut();
            let room = self.max - bytes.len();
            let fits = if whole && room < data.len() { 0 } else { room.min(data.len()) };
            bytes.extend(&data[..fits]);
            fits
        });
        if fits > 0 {
            self.added.signal(());
        }
        fits
    }

    async fn push_all(&self, mut data: &[u8], arrived: &Notice<Raw, ()>) {
        while !data.is_empty() {
            let added = self.push(data, false);
            data = &data[added..];
            arrived.signal(());
            if added == 0 {
                self.taken.wait().await;
            }
        }
    }

    pub fn pop(&self, buffer: &mut [u8]) -> usize {
        let taken = self.bytes.lock(|bytes| {
            let mut bytes = bytes.borrow_mut();
            let count = bytes.len().min(buffer.len()).min(COPY_MAX);
            buffer.iter_mut().zip(bytes.drain(..count)).for_each(|(to, from)| *to = from);
            count
        });
        if taken > 0 {
            self.taken.signal(());
        }
        taken
    }

    fn clear(&self) {
        self.bytes.lock(|bytes| bytes.borrow_mut().clear());
        self.taken.signal(());
    }
}

struct Shared {
    cdc: Queue,
    bulk: Queue,
    hid: Queue,
    console: Queue,
    arrived: Notice<Raw, ()>,
    events: Channel<Raw, (UsbEvent, u64), 8>,
    levels: Channel<Raw, Levels, 4>,
    hid_in: Mutex<Raw, In>,
    bulk_in: Mutex<Raw, In>,
    bulk_ms: AtomicU32,
    terminal: AtomicBool,
    configured: AtomicBool,
    suspended: AtomicBool,
    waking: AtomicBool,
    wake: Notice<Raw, ()>,
    woke: Notice<Raw, bool>,
    download: Notice<Raw, ()>,
}

#[derive(Clone, Copy)]
pub struct Usb(&'static Shared);

fn keep_latest<T, const N: usize>(channel: &Channel<Raw, T, N>, value: T) {
    if channel.is_full() {
        let _ = channel.try_receive();
    }
    let _ = channel.try_send(value);
}

async fn write(endpoint: &mut In, data: &[u8], limit: Duration) -> bool {
    matches!(with_timeout(limit, endpoint.write_transfer(data, true)).await, Ok(Ok(())))
}

impl Shared {
    fn signal(&self, signal: Signal) {
        match signal {
            Signal::Bus(event) => {
                match event {
                    UsbEvent::Started => {
                        self.configured.store(true, Relaxed);
                        self.suspended.store(false, Relaxed);
                    }
                    UsbEvent::Stopped => self.configured.store(false, Relaxed),
                    UsbEvent::Resume => self.suspended.store(false, Relaxed),
                    UsbEvent::Suspend => self.suspended.store(true, Relaxed),
                }
                if event == UsbEvent::Started || !self.waking.load(Relaxed) {
                    keep_latest(&self.events, (event, Instant::now().as_millis()));
                }
            }
            Signal::Terminal(open) => {
                self.terminal.store(open, Relaxed);
                if !open {
                    self.console.clear();
                }
            }
            Signal::Download => self.download.signal(()),
            Signal::Levels { seq, levels } => keep_latest(&self.levels, Levels { seq, levels }),
            Signal::Line(data) => {
                for part in data.split(|byte| *byte == 0) {
                    self.hid.push(part, false);
                }
                self.arrived.signal(());
            }
        }
    }

    fn ready(&self) -> bool {
        self.configured.load(Relaxed) && !self.suspended.load(Relaxed)
    }
}

impl Usb {
    pub fn start(spawner: Spawner, usb: USB_FS<'static>, dp: GPIO20<'static>, dm: GPIO19<'static>) -> Usb {
        static OUT: ConstStaticCell<[u8; OUT_BUFFER]> = ConstStaticCell::new([0; OUT_BUFFER]);
        static SERIAL: StaticCell<heapless::String<12>> = StaticCell::new();
        static SHARED: StaticCell<Shared> = StaticCell::new();

        leave_bus();
        let serial = SERIAL.init(heapless::String::new());
        for byte in efuse::base_mac_address().as_bytes() {
            let _ = write!(serial, "{byte:02X}");
        }
        let (mut builder, ends) = device(Driver::new(Otg::new_fs(usb, dp, dm), OUT.take(), Default::default()), serial);
        let shared: &'static Shared = SHARED.init(Shared {
            cdc: Queue::new(CDC_RX),
            bulk: Queue::new(BULK_RX),
            hid: Queue::new(HID_RX),
            console: Queue::new(CDC_TX),
            arrived: Notice::new(),
            events: Channel::new(),
            levels: Channel::new(),
            hid_in: Mutex::new(ends.hid_in),
            bulk_in: Mutex::new(ends.bulk_in),
            bulk_ms: AtomicU32::new(0),
            terminal: AtomicBool::new(false),
            configured: AtomicBool::new(false),
            suspended: AtomicBool::new(false),
            waking: AtomicBool::new(false),
            wake: Notice::new(),
            woke: Notice::new(),
            download: Notice::new(),
        });
        builder.handler(Box::leak(Box::new(Control::new(|signal: Signal| shared.signal(signal)))));
        spawner.spawn(run(builder.build(), shared).unwrap());
        spawner.spawn(receive_hid(ends.hid_out, shared).unwrap());
        spawner.spawn(receive_cdc(ends.cdc_out, shared).unwrap());
        spawner.spawn(receive_bulk(ends.bulk_out, shared).unwrap());
        spawner.spawn(send_console(ends.cdc_in, shared).unwrap());
        spawner.spawn(download(shared).unwrap());
        Usb(shared)
    }

    pub async fn arrived(&self) {
        self.0.arrived.wait().await;
    }

    pub fn read(&self, port: Port, buffer: &mut [u8]) -> usize {
        match port {
            Port::Cdc => self.0.cdc.pop(buffer),
            Port::Bulk => self.0.bulk.pop(buffer),
            Port::Hid => self.0.hid.pop(buffer),
        }
    }

    pub fn event(&self) -> Option<(UsbEvent, u64)> {
        self.0.events.try_receive().ok()
    }

    pub async fn levels(&self) -> Levels {
        self.0.levels.receive().await
    }

    pub async fn send_line(&self, line: &str) -> bool {
        let shared = self.0;
        if !shared.ready() {
            return false;
        }
        let heard = shared.bulk_ms.load(Relaxed);
        if heard != 0 && (Instant::now().as_millis() as u32).wrapping_sub(heard) < BULK_ACTIVE_MS {
            let Ok(mut endpoint) = with_timeout(LOCK, shared.bulk_in.lock()).await else { return false };
            return write(&mut endpoint, line.as_bytes(), BULK_LINE).await;
        }
        let Ok(mut endpoint) = with_timeout(LOCK, shared.hid_in.lock()).await else { return false };
        for part in line.as_bytes().chunks(PACKET - 1) {
            let mut packet = [0; PACKET];
            packet[0] = REPORT_LINE;
            packet[1..=part.len()].copy_from_slice(part);
            if !shared.ready() || !write(&mut endpoint, &packet, REPORT).await {
                return false;
            }
        }
        true
    }

    pub async fn system_control(&self, usage: u8) -> bool {
        let shared = self.0;
        let Ok(mut endpoint) = with_timeout(LOCK, shared.hid_in.lock()).await else { return false };
        if !shared.ready() || !write(&mut endpoint, &[REPORT_SYSTEM, usage], REPORT).await {
            return false;
        }
        Timer::after(REPORT).await;
        shared.ready() && write(&mut endpoint, &[REPORT_SYSTEM, 0], REPORT).await
    }

    pub fn suspended(&self) -> bool {
        self.0.suspended.load(Relaxed)
    }

    pub async fn remote_wakeup(&self) -> bool {
        if !self.suspended() {
            return false;
        }
        self.0.woke.reset();
        self.0.wake.signal(());
        let sent = with_timeout(WAKE, self.0.woke.wait()).await.unwrap_or(false);
        self.0.wake.reset();
        sent
    }

    pub fn terminal(&self) -> bool {
        self.0.terminal.load(Relaxed)
    }

    pub fn print(&self, text: &str) -> bool {
        self.terminal() && self.0.console.push(text.as_bytes(), true) == text.len()
    }

    pub async fn print_all(&self, text: &str) -> bool {
        let printed = async {
            while !self.print(text) {
                if !self.terminal() || text.len() > CDC_TX {
                    return false;
                }
                self.0.console.taken.wait().await;
            }
            true
        };
        with_timeout(PRINT_ALL, printed).await.unwrap_or(false)
    }
}

#[embassy_executor::task]
async fn run(mut device: UsbDevice<'static, Driver<'static>>, shared: &'static Shared) {
    loop {
        device.run_until_suspend().await;
        if let Either::First(()) = select(device.wait_resume(), shared.wake.wait()).await {
            continue;
        }
        shared.waking.store(true, Relaxed);
        let sent = device.remote_wakeup().await.is_ok();
        shared.woke.signal(sent);
        if sent {
            let mut running = pin!(device.run_until_suspend());
            let slept = select(&mut running, Timer::after(AWAKE)).await;
            shared.waking.store(false, Relaxed);
            if let Either::Second(()) = slept {
                shared.signal(Signal::Bus(UsbEvent::Resume));
                running.await;
            }
        }
        shared.waking.store(false, Relaxed);
    }
}

async fn receive(endpoint: &mut Out, packet: &mut [u8; PACKET]) -> usize {
    loop {
        match endpoint.read_transfer(packet).await {
            Ok(count) => return count,
            Err(_) => endpoint.wait_enabled().await,
        }
    }
}

#[embassy_executor::task]
async fn receive_hid(mut endpoint: Out, shared: &'static Shared) {
    let mut packet = [0; PACKET];
    loop {
        let count = receive(&mut endpoint, &mut packet).await;
        if let Some((id, data)) = packet[..count].split_first()
            && let Some(signal) = report(*id, data)
        {
            shared.signal(signal);
        }
    }
}

#[embassy_executor::task]
async fn receive_cdc(mut endpoint: Out, shared: &'static Shared) {
    let mut packet = [0; PACKET];
    loop {
        let count = receive(&mut endpoint, &mut packet).await;
        shared.cdc.push_all(&packet[..count], &shared.arrived).await;
    }
}

#[embassy_executor::task]
async fn receive_bulk(mut endpoint: Out, shared: &'static Shared) {
    let mut packet = [0; PACKET];
    loop {
        let count = receive(&mut endpoint, &mut packet).await;
        shared.bulk_ms.store((Instant::now().as_millis() as u32).max(1), Relaxed);
        shared.bulk.push_all(&packet[..count], &shared.arrived).await;
    }
}

#[embassy_executor::task]
async fn send_console(mut endpoint: In, shared: &'static Shared) {
    let mut part = [0; SHORT_PACKET];
    loop {
        let count = shared.console.pop(&mut part);
        if count == 0 {
            shared.console.added.wait().await;
        } else if endpoint.write_transfer(&part[..count], false).await.is_err() {
            endpoint.wait_enabled().await;
        }
    }
}

#[embassy_executor::task]
async fn download(shared: &'static Shared) {
    shared.download.wait().await;
    enter_downloader();
}

fn leave_bus() {
    USB_DEVICE::regs().conf0().modify(|_, w| w.usb_pad_enable().clear_bit());
    // SAFETY: no USB core drives the pins here: the serial one just let go, the OTG one is held in reset or not started.
    let mut pins = unsafe { [Flex::new(AnyPin::steal(19)), Flex::new(AnyPin::steal(20))] };
    for pin in &mut pins {
        pin.set_low();
        pin.set_output_enable(true);
    }
    Delay::new().delay_millis(10);
    for pin in &mut pins {
        pin.set_output_enable(false);
    }
}

pub fn enter_downloader() -> ! {
    let delay = Delay::new();
    SYSTEM::regs().perip_rst_en0().modify(|_, w| w.usb_rst().set_bit());
    SYSTEM::regs().perip_clk_en0().modify(|_, w| w.usb_clk_en().clear_bit());
    SYSTEM::regs().perip_clk_en1().modify(|_, w| w.usb_device_clk_en().set_bit());
    SYSTEM::regs().perip_rst_en1().modify(|_, w| w.usb_device_rst().clear_bit());
    LPWR::regs().usb_conf().modify(|_, w| {
        w.sw_hw_usb_phy_sel().clear_bit();
        w.sw_usb_phy_sel().clear_bit();
        w.usb_pad_enable().clear_bit()
    });
    let serial = USB_DEVICE::regs();
    serial.conf0().modify(|_, w| w.phy_sel().clear_bit().usb_pad_enable().clear_bit());
    leave_bus();
    serial.int_clr().write(|w| w.usb_bus_reset().clear_bit_by_one());
    serial.conf0().modify(|_, w| w.pad_pull_override().clear_bit().dp_pullup().set_bit().usb_pad_enable().set_bit());
    for _ in 0..1000 {
        if serial.int_raw().read().usb_bus_reset().bit_is_set() {
            break;
        }
        delay.delay_millis(1);
    }
    LPWR::regs().option1().write(|w| w.force_download_boot().set_bit());
    software_reset()
}
