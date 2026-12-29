//! The USB device Windows sees: descriptors, endpoints and class requests, for any embassy-usb driver.

use alloc::boxed::Box;

use embassy_usb::{
    Builder, Config, Handler,
    control::{InResponse, OutResponse, Recipient, Request, RequestType},
    driver::{Driver, EndpointAddress},
    msos::{CompatibleIdFeatureDescriptor, PropertyData, RegistryPropertyFeatureDescriptor},
    types::StringIndex,
};

use crate::pc_state::UsbEvent;

pub const PACKET: usize = 64;
pub const REPORT_LINE: u8 = 6;
pub const REPORT_LEVELS: u8 = 7;
pub const REPORT_SYSTEM: u8 = 1;
pub const LEVELS: usize = 12;
const STRINGS: [&str; 3] = ["ESP32 HID", "ESP32 CDC", "ESP32 Bulk"];
const FIRST_STRING: u8 = 4;
const HID_INTERFACE: u16 = 0;
const CDC_INTERFACE: u16 = 1;

const WINDOWS_8_1: u32 = 0x0603_0000;
const VENDOR_CODE: u8 = 1;
const INTERFACE_GUID: &str = "{39531AD1-55E5-4933-869D-123B4E7D172C}";
const CONTROL_BUFFER: usize = 256;

pub const REPORTS: [u8; 91] = [
    0x06, 0x00, 0xff, 0x09, 0x01, 0xa1, 0x01,
    0x85, REPORT_LEVELS, 0x09, 0x05, 0x15, 0x00, 0x25, 0xff, 0x75, 0x08, 0x95, 63, 0x91, 0x02,
    0x85, REPORT_LINE, 0x09, 0x02, 0x15, 0x00, 0x25, 0xff, 0x75, 0x08, 0x95, 63, 0x81, 0x02,
    0x09, 0x03, 0x15, 0x00, 0x25, 0xff, 0x75, 0x08, 0x95, 63, 0x91, 0x02,
    0x09, 0x04, 0x15, 0x00, 0x25, 0xff, 0x75, 0x08, 0x95, 63, 0xb1, 0x02,
    0xc0,
    0x05, 0x01, 0x09, 0x80, 0xa1, 0x01, 0x85, REPORT_SYSTEM, 0x15, 0x01, 0x25, 0x03, 0x95, 0x01, 0x75, 0x02,
    0x09, 0x81, 0x09, 0x82, 0x09, 0x83, 0x81, 0x00, 0x95, 0x01, 0x75, 0x06, 0x81, 0x01, 0xc0,
];
const HID: [u8; 9] = [9, 0x21, 0x11, 0x01, 0, 1, 0x22, REPORTS.len() as u8, 0];
const RESET_BAUD: u32 = 1200;

pub struct Endpoints<'d, D: Driver<'d>> {
    pub hid_out: D::EndpointOut,
    pub hid_in: D::EndpointIn,
    pub cdc_notify: D::EndpointIn,
    pub cdc_out: D::EndpointOut,
    pub cdc_in: D::EndpointIn,
    pub bulk_out: D::EndpointOut,
    pub bulk_in: D::EndpointIn,
}

pub fn device<D: Driver<'static>>(driver: D, serial: &'static str) -> (Builder<'static, D>, Endpoints<'static, D>) {
    let mut config = Config::new(0x303a, 0x1001);
    config.device_release = 0x0100;
    config.manufacturer = Some("Espressif Systems");
    config.product = Some("ESP32 PC Controller");
    config.serial_number = Some(serial);
    config.supports_remote_wakeup = true;
    config.max_power = 500;
    config.composite_with_iads = false;
    let buffer = || &mut Box::leak(Box::new([0; CONTROL_BUFFER]))[..];
    let mut builder = Builder::new(driver, config, buffer(), buffer(), buffer(), buffer());
    let strings = STRINGS.map(|_| Some(builder.string()));

    let mut hid = builder.function(3, 0, 0);
    let mut interface = hid.interface();
    let mut alt = interface.alt_setting(3, 0, 0, strings[0]);
    alt.descriptor(0x21, &HID[2..]);
    let hid_out = alt.endpoint_interrupt_out(address(0x01), PACKET as u16, 1);
    let hid_in = alt.endpoint_interrupt_in(address(0x81), PACKET as u16, 1);
    alt.descriptor(0x0b, &[1, 2, 2, 2, 0, 0]);
    drop(hid);

    let mut cdc = builder.function(2, 2, 0);
    let mut interface = cdc.interface();
    let mut alt = interface.alt_setting(2, 2, 0, strings[1]);
    alt.descriptor(0x24, &[0x00, 0x20, 0x01]);
    alt.descriptor(0x24, &[0x01, 0x00, 2]);
    alt.descriptor(0x24, &[0x02, 0x06]);
    alt.descriptor(0x24, &[0x06, 1, 2]);
    let cdc_notify = alt.endpoint_interrupt_in(address(0x82), PACKET as u16, 1);
    let mut interface = cdc.interface();
    let mut alt = interface.alt_setting(10, 0, 0, None);
    let cdc_out = alt.endpoint_bulk_out(address(0x03), Default::default());
    let cdc_in = alt.endpoint_bulk_in(address(0x83), Default::default());
    drop(cdc);

    builder.msos_descriptor(WINDOWS_8_1, VENDOR_CODE);
    let mut bulk = builder.function(0xff, 0, 0);
    bulk.msos_feature(CompatibleIdFeatureDescriptor::new("WINUSB", ""));
    bulk.msos_feature(RegistryPropertyFeatureDescriptor::new("DeviceInterfaceGUIDs", PropertyData::RegMultiSz(&[INTERFACE_GUID])));
    let mut interface = bulk.interface();
    let mut alt = interface.alt_setting(0xff, 0, 0, strings[2]);
    let bulk_out = alt.endpoint_bulk_out(address(0x04), Default::default());
    let bulk_in = alt.endpoint_bulk_in(address(0x84), Default::default());
    drop(bulk);

    (builder, Endpoints { hid_out, hid_in, cdc_notify, cdc_out, cdc_in, bulk_out, bulk_in })
}

fn address(number: u8) -> Option<EndpointAddress> {
    Some(EndpointAddress::from(number))
}

#[derive(Debug, PartialEq)]
pub enum Signal<'a> {
    Bus(UsbEvent),
    Terminal(bool),
    Download,
    Levels { seq: u8, levels: [u8; LEVELS] },
    Line(&'a [u8]),
}

pub fn report<'a>(id: u8, data: &'a [u8]) -> Option<Signal<'a>> {
    match (id, data) {
        (REPORT_LINE, _) => Some(Signal::Line(data)),
        (REPORT_LEVELS, [b'V', seq, levels @ ..]) => Some(Signal::Levels { seq: *seq, levels: *levels.first_chunk()? }),
        _ => None,
    }
}

pub struct Control<F> {
    signal: F,
    connected: bool,
    configured: bool,
    idle: u8,
    coding: [u8; 7],
    lines: (bool, bool),
    reset_step: u8,
}

impl<F: FnMut(Signal)> Control<F> {
    pub fn new(signal: F) -> Self {
        let mut coding = [0, 0, 0, 0, 0, 0, 8];
        coding[..4].copy_from_slice(&115_200_u32.to_le_bytes());
        Control { signal, connected: false, configured: false, idle: 0, coding, lines: (false, false), reset_step: 0 }
    }

    fn set_lines(&mut self, dtr: bool, rts: bool) {
        if self.lines == (dtr, rts) {
            return;
        }
        self.lines = (dtr, rts);
        self.reset_step = match (dtr, rts, self.reset_step) {
            (false, true, 0) => 1,
            (true, true, 1) => 2,
            (true, false, 2) => 3,
            (false, false, 3) => return (self.signal)(Signal::Download),
            _ => 0,
        };
        (self.signal)(Signal::Terminal(dtr));
    }
}

impl<F: FnMut(Signal)> Handler for Control<F> {
    fn reset(&mut self) {
        self.connected = false;
        self.configured = false;
    }

    fn configured(&mut self, configured: bool) {
        if self.configured == configured {
            return;
        }
        self.configured = configured;
        if configured {
            (self.signal)(Signal::Bus(UsbEvent::Started));
        } else {
            self.lines = (false, false);
            self.reset_step = 0;
            (self.signal)(Signal::Terminal(false));
            (self.signal)(Signal::Bus(UsbEvent::Stopped));
        }
    }

    fn suspended(&mut self, suspended: bool) {
        if self.connected {
            (self.signal)(Signal::Bus(if suspended { UsbEvent::Suspend } else { UsbEvent::Resume }));
        }
    }

    fn addressed(&mut self, _address: u8) {
        self.connected = true;
    }

    fn get_descriptor_requested(&mut self, _kind: u8, _index: u8, _length: u16) {
        self.connected = true;
    }

    fn get_string(&mut self, index: StringIndex, _language: u16) -> Option<&str> {
        let at = u8::from(index).checked_sub(FIRST_STRING)?;
        STRINGS.get(usize::from(at)).copied()
    }

    fn control_out(&mut self, request: Request, data: &[u8]) -> Option<OutResponse> {
        if (request.request_type, request.recipient) != (RequestType::Class, Recipient::Interface) {
            return None;
        }
        match (request.index, request.request) {
            (HID_INTERFACE, 0x09) => {
                let (id, data) = match (request.value as u8, data) {
                    (0, [id, rest @ ..]) => (*id, rest),
                    (id, [first, rest @ ..]) if *first == id && !rest.is_empty() => (id, rest),
                    (id, data) => (id, data),
                };
                if let Some(signal) = report(id, data) {
                    (self.signal)(signal);
                }
            }
            (HID_INTERFACE, 0x0a) => self.idle = (request.value >> 8) as u8,
            (CDC_INTERFACE, 0x20) => {
                self.coding = *data.first_chunk()?;
                if self.coding.first_chunk().map(|baud| u32::from_le_bytes(*baud)) == Some(RESET_BAUD) {
                    (self.signal)(Signal::Download);
                }
            }
            (CDC_INTERFACE, 0x22) => self.set_lines(request.value & 1 != 0, request.value & 2 != 0),
            (CDC_INTERFACE, 0x23) => {}
            _ => return Some(OutResponse::Rejected),
        }
        Some(OutResponse::Accepted)
    }

    fn control_in<'a>(&'a mut self, request: Request, buffer: &'a mut [u8]) -> Option<InResponse<'a>> {
        if request.recipient != Recipient::Interface {
            return None;
        }
        let reply: &[u8] = match (request.index, request.request_type, request.request, request.value >> 8) {
            (HID_INTERFACE, RequestType::Standard, Request::GET_DESCRIPTOR, 0x21) => &HID,
            (HID_INTERFACE, RequestType::Standard, Request::GET_DESCRIPTOR, 0x22) => &REPORTS,
            (HID_INTERFACE, RequestType::Class, 0x02, _) => {
                buffer[0] = self.idle;
                &buffer[..1]
            }
            (CDC_INTERFACE, RequestType::Class, 0x21, _) => &self.coding,
            _ => return Some(InResponse::Rejected),
        };
        Some(InResponse::Accepted(reply))
    }
}
