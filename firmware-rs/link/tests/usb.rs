//! The USB descriptors against the bytes in the C++ firmware's image.

use std::{cell::RefCell, collections::VecDeque, future::pending, rc::Rc};

use embassy_usb_driver::*;
use link::usb;

const DEVICE: &str = "12011002ef0201403a300110000101020301";
const CONFIGURATION: &str = "09028200040100a0fa090400000203000004092111010001225b000705010340000107058103400001080b010202020000090401000102020005052400200105240100020424020605240601020705820340000109040200020a00000007050302400000070583024000000904030002ff0000060705040240000007058402400000";
const PLATFORM_CAPABILITY: &str = "1c100500df60ddd88945c74c9cd2659d9e648a9f00000306b2000100";
const MS_OS_20: &str = "0a00000000000306b200080001000000a800080002000300a0001400030057494e555342000000000000000000008400040007002a0044006500760069006300650049006e00740065007200660061006300650047005500490044007300000050007b00330039003500330031004100440031002d0035003500450035002d0034003900330033002d0038003600390044002d003100320033004200340045003700440031003700320043007d0000000000";
const REPORTS: &str = "0600ff0901a10185070905150025ff7508953f910285060902150025ff7508953f81020903150025ff7508953f91020904150025ff7508953fb102c005010980a101850115012503950175020981098209838100950175068101c0";

type Replies = Rc<RefCell<Vec<Vec<u8>>>>;

struct Wire {
    setups: VecDeque<[u8; 8]>,
    replies: Replies,
}

struct Pipe(EndpointInfo);

impl Endpoint for Pipe {
    fn info(&self) -> EndpointInfo {
        self.0
    }
    async fn wait_enabled(&mut self) {}
    fn is_enabled(&self) -> bool {
        true
    }
    async fn set_stalled(&mut self, _: bool) {}
    fn is_stalled(&self) -> bool {
        false
    }
}

impl EndpointIn for Pipe {
    async fn write_transfer(&mut self, _: &[u8], _: bool) -> Result<(), EndpointError> {
        Ok(())
    }
}

impl EndpointOut for Pipe {
    async fn read_transfer(&mut self, _: &mut [u8]) -> Result<usize, EndpointError> {
        pending().await
    }
}

impl Driver<'static> for Wire {
    type EndpointOut = Pipe;
    type EndpointIn = Pipe;
    type Bus = Wire;

    fn max_speed(&self) -> Speed {
        Speed::Full
    }
    fn alloc_endpoint_in(&mut self, c: &EndpointConfig) -> Result<Pipe, EndpointAllocError> {
        Ok(Pipe(EndpointInfo::new(c.addr.unwrap(), c.ep_type, c.max_packet_size, c.interval)))
    }
    fn alloc_endpoint_out(&mut self, c: &EndpointConfig) -> Result<Pipe, EndpointAllocError> {
        self.alloc_endpoint_in(c)
    }
    fn start(self, _: u16) -> Wire {
        self
    }
}

impl Bus for Wire {
    async fn enable(&mut self) {}
    async fn disable(&mut self) {}
    async fn poll(&mut self) -> Event {
        match self.setups.pop_front() {
            Some(setup) => Event::Setup(setup),
            None => pending().await,
        }
    }
    fn control_max_packet_size(&self) -> usize {
        64
    }
    async fn control_data_out(&mut self, _: &mut [u8]) -> Result<usize, EndpointError> {
        Ok(0)
    }
    async fn control_data_in(&mut self, data: &[u8], _: bool) -> Result<(), EndpointDisabledError> {
        self.replies.borrow_mut().push(data.to_vec());
        Ok(())
    }
    async fn control_accept(&mut self) {}
    async fn control_reject(&mut self) {
        self.replies.borrow_mut().push(Vec::new());
    }
    async fn control_accept_set_address(&mut self, _: u8) {}
    async fn endpoint_set_enabled(&mut self, _: EndpointAddress, _: bool) {}
    fn endpoint_is_enabled(&mut self, _: EndpointAddress) -> bool {
        true
    }
    async fn endpoint_set_stalled(&mut self, _: EndpointAddress, _: bool) {}
    fn endpoint_is_stalled(&mut self, _: EndpointAddress) -> bool {
        false
    }
    async fn remote_wakeup(&mut self) -> Result<(), Unsupported> {
        Ok(())
    }
}

fn ask<const N: usize>(setups: [[u8; 8]; N]) -> [String; N] {
    let replies = Replies::default();
    let (mut builder, _endpoints) = usb::device(Wire { setups: setups.into(), replies: replies.clone() }, "0123456789AB");
    builder.handler(Box::leak(Box::new(usb::Control::new(|_| {}))));
    let mut device = builder.build();
    assert!(embassy_futures::poll_once(device.run()).is_pending());
    let hex = replies.borrow().iter().map(|r| r.iter().map(|b| format!("{b:02x}")).collect()).collect::<Vec<String>>();
    hex.try_into().unwrap()
}

fn descriptor(kind: u8, index: u8) -> [u8; 8] {
    [0x80, 6, index, kind, 0, 0, 0xff, 0]
}

#[test]
fn descriptors_match_the_cpp_firmware() {
    let _why = testwhy::why!("verified: bytes read from the C++ firmware's carrier.elf (2026-12-21); Windows and the helper find the board by them");
    let [device, configuration, bos, ms_os_20, reports, hid] = ask([
        descriptor(1, 0),
        descriptor(2, 0),
        descriptor(15, 0),
        [0xc0, 1, 0, 0, 7, 0, 0xff, 0],
        [0x81, 6, 0, 0x22, 0, 0, 0xff, 0],
        [0x81, 6, 0, 0x21, 0, 0, 0xff, 0],
    ]);
    assert_eq!(device, DEVICE);
    assert_eq!(configuration, CONFIGURATION);
    assert!(bos.ends_with(PLATFORM_CAPABILITY), "{bos}");
    assert_eq!(ms_os_20, MS_OS_20);
    assert_eq!(reports, REPORTS);
    assert_eq!(hid, "092111010001225b00");
}

#[test]
fn strings_match_the_cpp_firmware() {
    let _why = testwhy::why!("verified: string table of firmware/main/usb.cpp, indexes 1 to 6; device names in Windows come from them");
    let want = ["Espressif Systems", "ESP32 PC Controller", "0123456789AB", "ESP32 HID", "ESP32 CDC", "ESP32 Bulk"];
    let got = ask([1, 2, 3, 4, 5, 6].map(|index| descriptor(3, index)));
    for (got, want) in got.iter().zip(want) {
        let utf16: String = want.bytes().map(|b| format!("{b:02x}00")).collect();
        assert_eq!(*got, format!("{:02x}03{utf16}", 2 + 2 * want.len()));
    }
}
