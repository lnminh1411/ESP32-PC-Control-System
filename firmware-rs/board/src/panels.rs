//! The three ST7789 panels on one SPI bus: start-up, and canvases, GIF frames and the music ring packed straight into DMA buffers.

use alloc::{boxed::Box, vec};
use core::ops::Range;

use embassy_futures::yield_now;
use embassy_time::{Instant, Timer};
use esp_hal::{
    Async,
    dma::DmaTxBuf,
    dma_tx_buffer,
    gpio::{AnyPin, DriveStrength, Level, Output, OutputConfig},
    peripherals::{DMA_CH0, SPI2},
    spi::{
        Mode,
        master::{Config, Spi, SpiDma, SpiDmaTransfer},
    },
    time::Rate,
};
use faces::{gif::Pack, palette::GIF_KEY, vis::{FRAME_MS, Ring, to_444}};
use gfx::{Rect, wire::{self, Dirty}};
use settings::*;

use crate::music::Music;

pub const COUNT: usize = PIN_CS_LIST.len();
pub const W: usize = TFT_W as usize;
pub const H: usize = TFT_H as usize;
pub const PIXELS: usize = W * H;
pub const FRAME_BYTES: usize = PIXELS / 2 * 3;

const CHUNK: usize = W * 32 * 2;
const ROW: usize = wire::row_bytes(W);
const STRIP: usize = 8 * wire::BAND;
const MAX_AREAS: usize = (STRIP / wire::BAND).div_ceil(2);

const SLPOUT: u8 = 0x11;
const INVON: u8 = 0x21;
const DISPON: u8 = 0x29;
const CASET: u8 = 0x2A;
const RASET: u8 = 0x2B;
const RAMWR: u8 = 0x2C;
const MADCTL: u8 = 0x36;
const COLMOD: u8 = 0x3A;
const RAMCTRL: u8 = 0xB0;
const RGB444: u8 = 0x53;
const RGB565: u8 = 0x55;

enum Bus {
    Idle(SpiDma<'static, Async>, DmaTxBuf),
    Sending(SpiDmaTransfer<'static, Async, DmaTxBuf>),
}

pub struct Panels {
    bus: Option<Bus>,
    spare: Option<DmaTxBuf>,
    dc: Output<'static>,
    cs: [Output<'static>; COUNT],
    _rst: [Output<'static>; COUNT],
    selected: Option<usize>,
    pub wait_us: u64,
    pub bytes: [usize; COUNT],
}

fn output(pin: i32, level: Level, strength: DriveStrength) -> Output<'static> {
    // SAFETY: each pin number in settings.h is used by one part only, and this one takes it once.
    let pin = unsafe { AnyPin::steal(pin as u8) };
    Output::new(pin, level, OutputConfig::default().with_drive_strength(strength))
}

impl Panels {
    pub async fn new(spi: SPI2<'static>, dma: DMA_CH0<'static>) -> Self {
        let cs = PIN_CS_LIST.map(|p| output(p, Level::High, DriveStrength::_20mA));
        let mut rst = PIN_RST_LIST.map(|p| output(p, Level::Low, DriveStrength::_20mA));
        Timer::after_millis(20).await;
        rst.iter_mut().for_each(Output::set_high);
        Timer::after_millis(150).await;

        let config = Config::default().with_frequency(Rate::from_hz(SPI_HZ as u32)).with_mode(Mode::_0);
        let spi = Spi::new(spi, config)
            .unwrap()
            .with_sck(output(PIN_SCK, Level::Low, DriveStrength::_40mA))
            .with_mosi(output(PIN_MOSI, Level::Low, DriveStrength::_40mA))
            .with_dma(dma)
            .into_async();

        let mut panels = Self {
            bus: Some(Bus::Idle(spi, dma_tx_buffer!(CHUNK).unwrap())),
            spare: Some(dma_tx_buffer!(CHUNK).unwrap()),
            dc: output(PIN_DC, Level::High, DriveStrength::_40mA),
            cs,
            _rst: rst,
            selected: None,
            wait_us: 0,
            bytes: [0; COUNT],
        };
        for i in 0..COUNT {
            panels.command(i, SLPOUT, &[]).await;
        }
        Timer::after_millis(100).await;
        for i in 0..COUNT {
            panels.command(i, RAMCTRL, &[0x00, 0xF0]).await;
            if PANEL_INVERT_LIST[i] {
                panels.command(i, INVON, &[]).await;
            }
            panels.command(i, COLMOD, &[RGB444]).await;
            panels.command(i, MADCTL, &[PANEL_MADCTL_LIST[i] as u8]).await;
            panels.command(i, DISPON, &[]).await;
        }
        Timer::after_millis(100).await;
        panels
    }

    async fn idle(&mut self) -> (SpiDma<'static, Async>, DmaTxBuf) {
        match self.bus.take() {
            Some(Bus::Idle(spi, buf)) => (spi, buf),
            Some(Bus::Sending(mut transfer)) => {
                let started = Instant::now();
                transfer.wait_for_done().await;
                self.wait_us += started.elapsed().as_micros();
                transfer.wait()
            }
            None => unreachable!("a send was dropped before it ended"),
        }
    }

    async fn settle(&mut self) {
        let (spi, buf) = self.idle().await;
        self.bus = Some(Bus::Idle(spi, buf));
    }

    fn start(&mut self, spi: SpiDma<'static, Async>, mut buf: DmaTxBuf, len: usize) {
        buf.set_length(len);
        self.bus = Some(match spi.write_buffer(len, buf) {
            Ok(transfer) => Bus::Sending(transfer),
            Err((e, spi, buf)) => {
                log::error!("panel bus: {e:?}");
                Bus::Idle(spi, buf)
            }
        });
    }

    async fn bytes(&mut self, data: &[u8]) {
        let (spi, mut buf) = self.idle().await;
        buf.as_mut_slice()[..data.len()].copy_from_slice(data);
        self.start(spi, buf, data.len());
        if let Some(Bus::Sending(transfer)) = &self.bus {
            while !transfer.is_done() {}
        }
    }

    async fn open(&mut self, command: u8, args: &[u8]) {
        self.settle().await;
        self.dc.set_low();
        self.bytes(&[command]).await;
        self.dc.set_high();
        if !args.is_empty() {
            self.bytes(args).await;
        }
    }

    async fn command(&mut self, panel: usize, command: u8, args: &[u8]) {
        self.select(Some(panel)).await;
        self.open(command, args).await;
        self.select(None).await;
    }

    async fn select(&mut self, panel: Option<usize>) {
        if self.selected == panel {
            return;
        }
        self.settle().await;
        if let Some(old) = self.selected {
            self.cs[old].set_high();
        }
        if let Some(new) = panel {
            self.cs[new].set_low();
        }
        self.selected = panel;
    }

    async fn window(&mut self, panel: usize, area: Dirty) {
        let span = |from: usize, len: usize| {
            let ([a, b], [c, d]) = ((from as u16).to_be_bytes(), ((from + len - 1) as u16).to_be_bytes());
            [a, b, c, d]
        };
        self.select(Some(panel)).await;
        self.open(CASET, &span(area.x, area.w)).await;
        self.open(RASET, &span(area.y, area.h)).await;
        self.open(RAMWR, &[]).await;
    }

    async fn chunk(&mut self, panel: usize, window: Option<Dirty>, len: usize, fill: impl FnOnce(&mut [u8])) {
        let mut next = self.spare.take().unwrap();
        fill(&mut next.as_mut_slice()[..len]);
        if let Some(area) = window {
            self.window(panel, area).await;
        }
        let (spi, done) = self.idle().await;
        self.spare = Some(done);
        self.start(spi, next, len);
        self.bytes[panel] += len;
    }
}

struct Playing {
    panel: usize,
    ring: Ring,
    due_ms: u64,
    last_ms: Option<u64>,
    dark: bool,
}

pub struct GifFrame<'a> {
    pub pack: &'a Pack<'a>,
    pub frame: usize,
    pub whole: bool,
    pub rich: bool,
    pub clear: bool,
    pub band: Option<(usize, usize)>,
    pub canvas: &'a [u16],
    pub current: &'a [u8],
}

pub struct Glass {
    panels: Panels,
    sent: [Box<[u8]>; COUNT],
    stale: [[bool; H / wire::BAND]; COUNT],
    rich: [bool; COUNT],
    ring: Option<Playing>,
    music: Music,
    pub pack_us: u64,
}

impl Glass {
    pub fn new(panels: Panels, music: Music) -> Glass {
        Glass { panels, sent: core::array::from_fn(|_| vec![0; H * ROW].into()), stale: [[true; H / wire::BAND]; COUNT], rich: [false; COUNT], ring: None, music, pack_us: 0 }
    }

    pub fn wait_us(&self) -> u64 {
        self.panels.wait_us
    }

    pub fn bytes(&self) -> [usize; COUNT] {
        self.panels.bytes
    }

    pub fn ring_due_ms(&self) -> Option<u64> {
        self.ring.as_ref().map(|r| r.due_ms)
    }

    pub fn paint_ring(&self, panel: usize, canvas: &mut [u16]) {
        if let Some(playing) = self.ring.as_ref().filter(|r| r.panel == panel) {
            playing.ring.paint_canvas(canvas);
        }
    }

    async fn set_rich(&mut self, panel: usize, rich: bool) {
        if self.rich[panel] != rich {
            self.rich[panel] = rich;
            self.panels.command(panel, COLMOD, &[if rich { RGB565 } else { RGB444 }]).await;
        }
    }

    pub async fn release(&mut self) {
        self.panels.select(None).await;
    }

    pub async fn ring_if_due(&mut self) -> bool {
        let now = Instant::now().as_millis();
        let Glass { panels, sent, music, .. } = self;
        let Some(playing) = self.ring.as_mut().filter(|r| now >= r.due_ms) else { return false };
        playing.due_ms += FRAME_MS;
        if now >= playing.due_ms {
            playing.due_ms = now + FRAME_MS;
        }
        let bands = music.read(now);
        if (!bands.lit() && playing.dark) || music.is_dark() {
            playing.last_ms = None;
            return false;
        }
        let started = Instant::now();
        let (panel, ring) = (playing.panel, &mut playing.ring);
        ring.color(&bands, now);
        let sent = &sent[panel];
        for s in ring.strips() {
            let area = Dirty { x: s.x as usize, y: s.y as usize, w: s.w as usize, h: s.h as usize };
            let row = area.w / 2 * 3;
            let all_ring = s.w == ring.rect().w;
            panels
                .chunk(panel, Some(area), row * area.h, |out| {
                    for (y, out) in (area.y..).zip(out.chunks_exact_mut(row)) {
                        let behind = &sent[y * ROW..][..ROW];
                        if !all_ring {
                            out.copy_from_slice(&behind[wire::row_bytes(area.x)..][..row]);
                        }
                        ring.paint_row(out, y as i32, s.x, s.w, |x| wire::packed_pixel(behind, x as usize));
                    }
                })
                .await;
        }
        panels.settle().await;
        let gap = playing.last_ms.map_or(0, |last| now - last);
        music.pushed(started.elapsed().as_micros(), gap);
        playing.last_ms = bands.lit().then_some(now);
        playing.dark = !bands.lit();
        true
    }

    fn fit_ring(&mut self, panel: usize, wanted: Option<Rect>) {
        let wanted = wanted.filter(|_| self.music.enabled());
        match &self.ring {
            Some(r) if r.panel != panel || wanted == Some(r.ring.rect()) => return,
            None if wanted.is_none() => return,
            _ => {}
        }
        if let Some(old) = self.ring.take() {
            let Rect { y, h, .. } = old.ring.rect();
            self.stale[panel][y as usize / wire::BAND..((y + h) as usize).div_ceil(wire::BAND)].fill(true);
        }
        if let Some(mut ring) = wanted.and_then(Ring::new) {
            let now = Instant::now().as_millis();
            let bands = self.music.read(now);
            ring.color(&bands, now);
            self.ring = Some(Playing { panel, ring, due_ms: now + FRAME_MS, last_ms: None, dark: !bands.lit() });
        }
    }

    async fn push_area(&mut self, panel: usize, area: Dirty, canvas: &[u16]) {
        let (row, end) = (area.w / 2 * 3, area.y + area.h);
        let (mut y, mut lost_window) = (area.y, true);
        while y < end {
            lost_window |= y > area.y && self.ring_if_due().await;
            let rows = (CHUNK / row).min(end - y);
            let window = lost_window.then_some(Dirty { y, h: end - y, ..area });
            let ring = self.ring.as_ref().filter(|r| r.panel == panel).map(|r| &r.ring);
            let sent = &mut self.sent[panel];
            self.panels
                .chunk(panel, window, rows * row, |out| {
                    for (y, out) in (y..).zip(out.chunks_exact_mut(row)) {
                        let line = &canvas[y * W..][..W];
                        wire::pack_row(&line[area.x..][..area.w], out);
                        sent[y * ROW + wire::row_bytes(area.x)..][..row].copy_from_slice(out);
                        if let Some(ring) = ring {
                            ring.paint_row(out, y as i32, area.x as i32, area.w as i32, |x| to_444(line[x as usize]));
                        }
                    }
                })
                .await;
            lost_window = false;
            y += rows;
        }
    }

    pub async fn show_canvas(&mut self, panel: usize, canvas: &[u16], all: bool, ring: Option<Rect>) {
        self.set_rich(panel, false).await;
        self.fit_ring(panel, ring);
        if all {
            self.push_area(panel, Dirty { x: 0, y: 0, w: W, h: H }, canvas).await;
            self.stale[panel].fill(false);
            return;
        }
        for top in (0..H).step_by(STRIP) {
            self.ring_if_due().await;
            let rows = top..(top + STRIP).min(H);
            let bands = top / wire::BAND..rows.end.div_ceil(wire::BAND);
            let mut areas = heapless::Vec::<Dirty, MAX_AREAS>::new();
            let (canvas_rows, sent_rows) = (&canvas[top * W..rows.end * W], &self.sent[panel][top * ROW..rows.end * ROW]);
            wire::dirty_areas(canvas_rows, sent_rows, W, &self.stale[panel][bands.clone()], |a| areas.push(a).unwrap());
            self.stale[panel][bands].fill(false);
            for area in areas {
                self.push_area(panel, Dirty { y: area.y + top, ..area }, canvas).await;
            }
            yield_now().await;
        }
    }

    pub async fn show_gif(&mut self, panel: usize, g: &GifFrame<'_>) {
        if self.ring.as_ref().is_some_and(|r| r.panel == panel) {
            self.ring = None;
        }
        self.set_rich(panel, g.rich).await;
        let (w, h) = (g.pack.w, g.pack.h);
        let (left, top) = (((W - w) / 2) & !1, (H - h) / 2);
        if g.clear && (w, h) != (W, H) {
            self.push_black(panel).await;
        }
        let mut mixed = g.whole;
        if g.whole {
            self.push_rect(panel, g, Dirty { x: 0, y: 0, w, h }, (left, top)).await;
        } else {
            for a in &g.pack.frames[g.frame].areas {
                self.ring_if_due().await;
                let area = Dirty { x: a.x as usize, y: a.y as usize, w: a.w as usize, h: a.h as usize };
                self.push_rect(panel, g, area, (left, top)).await;
                mixed |= g.band.is_some_and(|(from, to)| top + area.y < to && top + area.y + area.h > from);
            }
        }
        if let Some((from, to)) = g.band {
            wire::dirty_areas(&g.canvas[from * W..to * W], &self.sent[panel][from * ROW..to * ROW], W, &[false; H / wire::BAND], |_| mixed = true);
            if mixed {
                self.push_band(panel, g, from..to, (left, top)).await;
            }
        }
    }

    async fn push_black(&mut self, panel: usize) {
        for (i, rows) in (0..H).step_by(STRIP / 2).map(|y| (STRIP / 2).min(H - y)).enumerate() {
            let window = (i == 0).then_some(Dirty { x: 0, y: 0, w: W, h: H });
            self.panels.chunk(panel, window, rows * wire_bytes(W, self.rich[panel]), |out| out.fill(0)).await;
        }
    }

    async fn push_rect(&mut self, panel: usize, g: &GifFrame<'_>, area: Dirty, (left, top): (usize, usize)) {
        let split = |row: usize| row.saturating_sub(top + area.y).min(area.h);
        let (above, below) = g.band.map_or((area.h, area.h), |(from, to)| (split(from), split(to)));
        let gif = &g.pack.gifs[g.pack.gif_of(g.frame)];
        let palette = if g.rich { gif.rich } else { gif.palette };
        let row = wire_bytes(area.w, g.rich);
        for rows in [0..above, below..area.h] {
            let window = Dirty { x: left + area.x, y: top + area.y + rows.start, w: area.w, h: rows.len() };
            for from in rows.clone().step_by(CHUNK / row) {
                let count = (CHUNK / row).min(rows.end - from);
                let mut took = 0;
                self.panels
                    .chunk(panel, (from == rows.start).then_some(window), count * row, |out| {
                        let started = Instant::now();
                        for (y, out) in (area.y + from..).zip(out.chunks_exact_mut(row)) {
                            let line = &g.current[y * g.pack.w + area.x..][..area.w];
                            if g.rich { wire::put_palette(line, &palette, out) } else { wire::pack_palette(line, &palette, out) }
                        }
                        took = started.elapsed().as_micros();
                    })
                    .await;
                self.pack_us += took;
            }
        }
    }

    async fn push_band(&mut self, panel: usize, g: &GifFrame<'_>, rows: Range<usize>, (left, top): (usize, usize)) {
        let palette = g.pack.gifs[g.pack.gif_of(g.frame)].rich;
        let sent = &mut self.sent[panel];
        let row = wire_bytes(W, g.rich);
        for from in rows.clone().step_by(CHUNK / row) {
            let count = (CHUNK / row).min(rows.end - from);
            let window = (from == rows.start).then_some(Dirty { x: 0, y: rows.start, w: W, h: rows.len() });
            self.panels
                .chunk(panel, window, count * row, |out| {
                    for (y, out) in (from..).zip(out.chunks_exact_mut(row)) {
                        let over = &g.canvas[y * W..][..W];
                        let mixed = mixed_row(g, &palette, over, y, (left, top));
                        if g.rich { wire::put_row(mixed, out) } else { wire::pack_row(&mixed, out) }
                        wire::pack_row(over, &mut sent[y * ROW..][..ROW]);
                    }
                })
                .await;
        }
    }
}

const fn wire_bytes(width: usize, rich: bool) -> usize {
    if rich { width * 2 } else { wire::row_bytes(width) }
}

fn mixed_row(g: &GifFrame, palette: &[u16; 256], over: &[u16], y: usize, (left, top): (usize, usize)) -> [u16; W] {
    let under = y.checked_sub(top).filter(|&row| row < g.pack.h).map(|row| &g.current[row * g.pack.w..][..g.pack.w]);
    core::array::from_fn(|x| {
        if over[x] != GIF_KEY.swap_bytes() {
            return over[x];
        }
        let index = under.and_then(|row| row.get(x.checked_sub(left)?));
        index.map_or(0, |&i| palette[i as usize])
    })
}

pub fn paint_gif(pack: &Pack, frame: usize, current: &[u8], band: Option<(usize, usize)>, canvas: &mut [u16]) {
    let g = GifFrame { pack, frame, whole: true, rich: true, clear: false, band, canvas: &[], current };
    let palette = &pack.gifs[pack.gif_of(frame)].rich;
    let corner = (((W - pack.w) / 2) & !1, (H - pack.h) / 2);
    for (y, row) in canvas.as_chunks_mut::<W>().0.iter_mut().enumerate() {
        if !band.is_some_and(|(from, to)| (from..to).contains(&y)) {
            row.fill(GIF_KEY.swap_bytes());
        }
        let mixed = mixed_row(&g, palette, row, y, corner);
        row.copy_from_slice(&mixed);
    }
}
