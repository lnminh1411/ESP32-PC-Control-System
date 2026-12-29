//! The console on UART0, the CH343 port.

use alloc::boxed::Box;

use embassy_executor::Spawner;
use embassy_time::Timer;
use esp_hal::{
    Async,
    gpio::{AnyPin, Pin},
    peripherals::UART0,
    uart::{Config, ConfigError, Uart, UartRx, UartTx},
};

use crate::usb::Queue;

const RX: usize = 32 * 1024;
const TX: usize = 8 * 1024;
const PIECE: usize = 128;

#[derive(Clone, Copy)]
pub struct Console {
    received: &'static Queue,
    printed: &'static Queue,
}

impl Console {
    pub fn start(spawner: Spawner, uart: UART0<'static>, rx: impl Pin + 'static, tx: impl Pin + 'static) -> Result<Self, ConfigError> {
        let (rx, tx): (AnyPin, AnyPin) = (rx.degrade(), tx.degrade());
        let config = Config::default().with_baudrate(settings::UART_BAUD as u32);
        let (input, output) = Uart::new(uart, config)?.with_rx(rx).with_tx(tx).into_async().split();
        let console = Self { received: Box::leak(Box::new(Queue::new(RX))), printed: Box::leak(Box::new(Queue::new(TX))) };
        spawner.spawn(receive(input, console.received).unwrap());
        spawner.spawn(send(output, console.printed).unwrap());
        Ok(console)
    }

    pub fn read(&self, buffer: &mut [u8]) -> usize {
        self.received.pop(buffer)
    }

    pub fn print(&self, text: &str) -> bool {
        self.printed.push(text.as_bytes(), true) == text.len()
    }
}

pub fn print_now(text: &str) {
    unsafe extern "C" {
        fn uart_tx_one_char(byte: u8) -> i32;
    }
    for byte in text.bytes() {
        // SAFETY: the ROM's call, which waits for room in the console's FIFO and writes the byte.
        unsafe { uart_tx_one_char(byte) };
    }
}

#[embassy_executor::task]
async fn receive(mut uart: UartRx<'static, Async>, received: &'static Queue) {
    let mut piece = [0; PIECE];
    loop {
        match uart.read_async(&mut piece).await {
            Ok(count) => {
                received.push(&piece[..count], false);
            }
            Err(_) => Timer::after_millis(1).await,
        }
    }
}

#[embassy_executor::task]
async fn send(mut uart: UartTx<'static, Async>, printed: &'static Queue) {
    let mut piece = [0; PIECE];
    loop {
        let count = printed.pop(&mut piece);
        if count == 0 {
            printed.added.wait().await;
            continue;
        }
        let mut left = &piece[..count];
        while !left.is_empty() {
            let Ok(sent) = uart.write_async(left).await else { break };
            left = &left[sent..];
        }
    }
}
