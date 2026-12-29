//! Line assembly for one port: UART, CDC, the bulk pipe or HID.

use alloc::{borrow::Cow, string::String, vec::Vec};

const LINE_MAX: usize = 1279;

#[derive(Default)]
pub struct Lines {
    held: Vec<u8>,
    done: bool,
}

impl Lines {
    pub fn next<'a>(&'a mut self, bytes: &mut &[u8]) -> Option<Cow<'a, str>> {
        if self.done {
            self.held.clear();
            self.done = false;
        }
        while let Some((&byte, rest)) = bytes.split_first() {
            *bytes = rest;
            match byte {
                b'\r' | b'\n' if !self.held.is_empty() => {
                    self.done = true;
                    break;
                }
                b'\r' | b'\n' | 0 => {}
                _ if self.held.len() < LINE_MAX => self.held.push(byte),
                _ => {}
            }
        }
        self.done.then(|| String::from_utf8_lossy(&self.held))
    }
}
