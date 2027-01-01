//! The screens on the board: canvases and GIF frames drawn on core 1, handed to the panel task on core 0 and back.

use alloc::{boxed::Box, format, string::String, vec, vec::Vec};

use base64::{Engine, prelude::BASE64_STANDARD};
use embassy_executor::SendSpawner;
use embassy_futures::select::{Either, select};
use embassy_sync::{
    blocking_mutex::{Mutex as Lock, raw::CriticalSectionRawMutex as Raw},
    channel::Channel,
};
use embassy_time::{Duration, Instant, Timer};
use esp_alloc::{HEAP, MemoryCapability};
use esp_hal::{
    peripherals::{DMA_CH0, MMU_TABLE, SPI2},
    rng::Rng,
};
use faces::{
    Face, Faces, Scene, View,
    diag::{Listing, Status, System, draw_metrics, draw_status, draw_system},
    gif::Pack,
    layout::{self, Layout},
    pc,
    textimg,
    views::{Job, Priority, Tick, Views},
};
use gfx::{Canvas, Rect};
use logic::{Action, Actions, Saved, Value};

use crate::{
    bench,
    files::{Files, Part},
    music::Music,
    panels::{COUNT, FRAME_BYTES, GifFrame, Glass, H, PIXELS, Panels, W, paint_gif},
};

const LAYOUT_FILE: &str = "layout.json";
const GIFS: u32 = 0x7F_0000;
const GIFS_PAGES: usize = 0x80_0000 / PAGE as usize;
const PAGE: u32 = 0x1_0000;
const MAPPED: u32 = 0x3C00_0000;
const MMU_ENTRIES: usize = 383;
const WINDOW: Duration = Duration::from_secs(1);

pub struct Now<'a, S: Listing> {
    pub scene: Scene<'a, S>,
    pub status: Status<'a>,
    pub pc_off: bool,
    pub going_holds_screens: bool,
    pub chip_temp: f32,
}

pub struct Outcome {
    pub idle: bool,
    pub soon: bool,
    pub actions: Actions,
}

struct Surface {
    canvas: Box<[u16]>,
    current: Vec<u8>,
}

enum Show {
    Canvas { all: bool, ring: Option<Rect> },
    Gif { pack: &'static Pack<'static>, frame: usize, whole: bool, rich: bool, clear: bool, band: Option<(usize, usize)> },
}

enum Work {
    Show { panel: usize, surface: Surface, show: Show },
    Ring { panel: usize, copy: Vec<u16> },
}

struct Done {
    panel: usize,
    surface: Surface,
    bytes: usize,
}

#[derive(Clone, Copy)]
pub struct Meters {
    pub bus_percent: f32,
    pub fps: [f32; COUNT],
    pub kbps: [f32; COUNT],
    pub wait_us: u64,
    pub pack_us: u64,
}

static WORK: Channel<Raw, Work, 4> = Channel::new();
static DONE: Channel<Raw, Done, COUNT> = Channel::new();
static RINGED: Channel<Raw, Vec<u16>, 1> = Channel::new();
static METERS: Lock<Raw, Meters> =
    Lock::new(Meters { bus_percent: 0.0, fps: [0.0; COUNT], kbps: [0.0; COUNT], wait_us: 0, pack_us: 0 });

pub fn meters() -> Meters {
    METERS.lock(|m| *m)
}

#[embassy_executor::task]
async fn flush(spi: SPI2<'static>, dma: DMA_CH0<'static>, music: Music) {
    let mut glass = Glass::new(Panels::new(spi, dma).await, music);
    let (mut since, mut counted, mut frames) = (Instant::now(), [0; COUNT], [0_u32; COUNT]);
    loop {
        let ring = glass.ring_due_ms().map_or(since + WINDOW, Instant::from_millis);
        match select(WORK.receive(), Timer::at(ring.min(since + WINDOW))).await {
            Either::First(Work::Show { panel, surface, show }) => {
                let before = glass.bytes()[panel];
                match show {
                    Show::Canvas { all, ring } => glass.show_canvas(panel, &surface.canvas, all, ring).await,
                    Show::Gif { pack, frame, whole, rich, clear, band } => {
                        let Surface { canvas, current } = &surface;
                        glass.show_gif(panel, &GifFrame { pack, frame, whole, rich, clear, band, canvas, current }).await;
                    }
                }
                glass.release().await;
                frames[panel] += 1;
                let bytes = glass.bytes()[panel].wrapping_sub(before);
                DONE.send(Done { panel, surface, bytes }).await;
            }
            Either::First(Work::Ring { panel, mut copy }) => {
                glass.paint_ring(panel, &mut copy);
                RINGED.send(copy).await;
            }
            Either::Second(()) => {}
        }
        if glass.ring_if_due().await {
            glass.release().await;
        }
        let window = since.elapsed();
        if window >= WINDOW {
            let (seconds, bytes) = (window.as_micros() as f32 / 1e6, glass.bytes());
            let rate = core::array::from_fn(|i| bytes[i].wrapping_sub(counted[i]) as f32 / seconds);
            METERS.lock(|m| {
                *m = Meters {
                    bus_percent: rate.iter().sum::<f32>() * 800.0 / settings::SPI_HZ as f32,
                    fps: frames.map(|n| n as f32 / seconds),
                    kbps: rate.map(|r: f32| r / 1024.0),
                    wait_us: glass.wait_us(),
                    pack_us: glass.pack_us,
                };
            });
            (since, counted, frames) = (Instant::now(), bytes, [0; COUNT]);
        }
    }
}

pub fn map_gifs() -> Option<&'static [u8]> {
    unsafe extern "C" {
        fn Cache_Invalidate_Addr(address: u32, size: u32) -> i32;
    }
    let table = MMU_TABLE::regs();
    let free = |first: usize| (first..first + GIFS_PAGES).all(|i| table.entry(i).read().invalid().bit());
    let first = (0..=MMU_ENTRIES - GIFS_PAGES).rev().find(|&first| free(first))?;
    for page in 0..GIFS_PAGES {
        // SAFETY: a free entry of the data window, pointed at a flash page that exists.
        table.entry(first + page).write(|w| unsafe { w.paddr().bits((GIFS / PAGE) as u16 + page as u16).invalid().clear_bit().access_spiram().clear_bit() });
    }
    let start = MAPPED + first as u32 * PAGE;
    for page in 0..GIFS_PAGES as u32 {
        // SAFETY: the ROM's documented call, on pages nobody has read or written through the cache.
        unsafe { Cache_Invalidate_Addr(start + page * PAGE, PAGE) };
    }
    // SAFETY: these pages stay mapped to the gifs partition for good, and the firmware never writes that partition.
    Some(unsafe { core::slice::from_raw_parts(start as *const u8, GIFS_PAGES * PAGE as usize) })
}

struct Slot {
    home: Option<Surface>,
    average: f32,
    shown: Option<usize>,
    decoded: Option<usize>,
    wanted: Option<usize>,
    bad: Option<usize>,
    band: Option<(usize, usize)>,
    rich: bool,
    clear: bool,
    last_bytes: usize,
}

impl Slot {
    fn new() -> Slot {
        let surface = Surface { canvas: vec![0; PIXELS].into(), current: Vec::new() };
        Slot { home: Some(surface), average: FRAME_BYTES as f32, shown: None, decoded: None, wanted: None, bad: None, band: None, rich: false, clear: false, last_bytes: 0 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Counters {
    pub draws: u32,
    pub draw_us: u64,
    pub decodes: u32,
    pub decode_us: u64,
}

pub struct Display {
    pub faces: Faces,
    pub views: Views,
    slots: [Slot; COUNT],
    scratch: Vec<u8>,
    mapped: Option<&'static [u8]>,
    pack: Option<&'static Pack<'static>>,
    files: Option<Files<Part>>,
    layout: Layout,
    own_layout: bool,
    upload: Option<String>,
    music: Music,
    rng: Rng,
    started: bool,
    was_idle: bool,
    told: bool,
    turn: usize,
    counters: Counters,
    actions: Actions,
}

fn text(out: &mut Actions, line: String) {
    out.push(Action::Log(line));
}

impl Display {
    pub fn start(core0: SendSpawner, spi: SPI2<'static>, dma: DMA_CH0<'static>, config: pc::Config, saved: &mut dyn Saved, files: Option<Files<Part>>) -> Display {
        let music = Music::new(saved.u8("vis", "on").is_none_or(|on| on != 0));
        core0.spawn(flush(spi, dma, music).expect("the panel task starts once"));
        let mut faces = Faces::new(config);
        faces.media.set_vpn_home(&saved.str("screens", "vpn_home").unwrap_or_default());
        let mut views = Views::default();
        if let Some(pins) = saved.blob("screens", "force").filter(|p| p.len() == COUNT) {
            for (panel, &face) in pins.iter().enumerate() {
                views.pin(panel, Face::from_byte(face));
            }
        }
        let mapped = map_gifs();
        let pack = mapped.and_then(Pack::read).map(|pack| &*Box::leak(Box::new(pack)));
        let mut actions = Actions::new();
        text(&mut actions, match pack {
            Some(p) => format!("gif: {} GIFs, {} frames, {}x{}, {} KB in flash", p.gifs.len(), p.frames.len(), p.w, p.h, p.bytes / 1024),
            None => "gif: no pack in the gifs partition".into(),
        });
        let (layout, _) = Layout::parse(layout::DEFAULT).expect("the built-in layout parses");
        let mut display = Display {
            faces,
            views,
            slots: core::array::from_fn(|_| Slot::new()),
            scratch: Vec::new(),
            mapped,
            pack,
            files,
            layout,
            own_layout: false,
            upload: None,
            music,
            rng: Rng::new(),
            started: false,
            was_idle: false,
            told: false,
            turn: 0,
            counters: Counters::default(),
            actions,
        };
        for line in display.load_layout() {
            text(&mut display.actions, line);
        }
        for panel in 0..COUNT {
            let view = saved.u8("disp", ["view0", "view1", "view2"][panel]).and_then(View::from_byte);
            display.set_view(panel, view.or_else(|| default_view(panel)).unwrap_or_default());
        }
        display
    }

    pub fn music(&self) -> Music {
        self.music
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    pub fn mapped(&self) -> Option<&'static [u8]> {
        self.mapped
    }

    pub fn save_file(&mut self, name: &str, data: &[u8]) -> bool {
        self.files.as_mut().is_some_and(|f| f.write(name, data))
    }

    pub fn read_text(&mut self, name: &str) -> String {
        self.files.as_mut().and_then(|f| f.read(name)).and_then(|data| String::from_utf8(data).ok()).unwrap_or_default()
    }

    pub fn files_used(&self) -> Option<(usize, usize)> {
        self.files.as_ref().map(Files::used)
    }

    pub fn set_view(&mut self, panel: usize, view: View) {
        let rng = self.rng;
        self.views.enter(panel, view, self.pack, Instant::now().as_millis(), &mut || rng.random());
        let slot = &mut self.slots[panel];
        (slot.shown, slot.wanted, slot.clear) = (None, None, view == View::Gif);
    }

    pub fn pin(&mut self, panel: usize, face: Option<Face>) {
        self.views.pin(panel, face);
        self.views.mark_dirty(Some(panel));
        let bytes = self.views.pinned().map(|face| face.map_or(0, |f| f as u8));
        self.actions.push(Action::Save { space: "screens", key: "force", value: Value::Blob(bytes.to_vec()) });
    }

    fn collect(&mut self) {
        while let Ok(done) = DONE.try_receive() {
            self.arrived(done);
        }
    }

    fn arrived(&mut self, done: Done) {
        let slot = &mut self.slots[done.panel];
        slot.home = Some(done.surface);
        slot.last_bytes = done.bytes;
        slot.average = if slot.average <= 0.0 { done.bytes as f32 } else { 0.8 * slot.average + 0.2 * done.bytes as f32 };
        self.started = true;
    }

    async fn settle(&mut self, panel: usize) {
        while self.slots[panel].home.is_none() {
            let done = DONE.receive().await;
            self.arrived(done);
        }
    }

    fn submit(&mut self, panel: usize, show: Show) {
        if let Some(surface) = self.slots[panel].home.take() {
            let sent = WORK.try_send(Work::Show { panel, surface, show });
            assert!(sent.is_ok(), "one place in the queue for each panel");
        }
    }

    pub fn service<S: Listing>(&mut self, now: &Now<S>) -> Outcome {
        self.collect();
        let idle = self.views.wants_dark(now.pc_off, now.going_holds_screens);
        self.music.set_dark(idle);
        let all_home = self.slots.iter().all(|s| s.home.is_some());
        let mut drew = false;
        if idle || !self.was_idle || all_home {
            self.was_idle = idle;
            drew = self.schedule(now, idle);
        }
        bench::sample_heap();
        if idle {
            self.slots.iter_mut().for_each(|s| s.wanted = None);
        } else {
            self.show_blank();
            self.submit_ready();
            if !drew {
                self.decode();
                self.submit_ready();
            }
        }
        self.gather(now.scene.now_ms);
        let soon = !idle && (0..COUNT).any(|panel| self.target(panel).is_some());
        Outcome { idle: idle || !self.started, soon, actions: core::mem::take(&mut self.actions) }
    }

    fn schedule<S: Listing>(&mut self, now: &Now<S>, idle: bool) -> bool {
        let tick = Tick {
            now_us: Instant::now().as_micros(),
            seq: now.scene.seq,
            idle,
            presence: now.scene.presence,
            status: now.status,
            busy: self.slots.each_ref().map(|s| s.home.is_none() || s.wanted.is_some()),
            average_bytes: self.slots.each_ref().map(|s| s.average),
            pack: self.pack,
        };
        let (faces, rng) = (&self.faces, self.rng);
        let jobs = self.views.service(&tick, |face| faces.period_ms(face), &mut || rng.random());
        let mut drew = false;
        for job in jobs {
            match job {
                Job::Resend { panel } => self.slots[panel].shown = None,
                Job::Enter { panel, face, blank } => {
                    self.slots[panel].shown = None;
                    self.slots[panel].clear = face.is_gif() && (blank || self.slots[panel].clear);
                    if face.has_band() {
                        self.draw(panel, View::Pc, Some(face), false, now);
                    }
                }
                Job::Band { panel, face } => {
                    self.draw(panel, View::Pc, Some(face), false, now);
                }
                Job::Gif { panel, frame } => self.slots[panel].wanted = Some(frame),
                Job::Canvas { panel, view, face, full } => {
                    let ring = self.draw(panel, view, face, full, now);
                    self.slots[panel].shown = None;
                    self.submit(panel, Show::Canvas { all: full, ring });
                    drew = true;
                }
            }
        }
        drew
    }

    fn draw<S: Listing>(&mut self, panel: usize, view: View, face: Option<Face>, full: bool, now: &Now<S>) -> Option<Rect> {
        let started = Instant::now();
        let surface = self.slots[panel].home.as_mut()?;
        let mut cv = Canvas::new(&mut surface.canvas, W, H);
        let (scene, now_ms) = (&now.scene, now.scene.now_ms);
        if full && matches!(view, View::Status | View::Stats) {
            cv.clear(0);
        }
        let mut ring = None;
        match view {
            View::Status => {
                let (action, age) = self.views.last_action(now_ms);
                draw_status(&mut cv, &now.status, action, age);
            }
            View::Stats => draw_system(&mut cv, &system(&self.views, now.chip_temp)),
            View::Metrics => {
                let (part, parts) = self.views.rank(panel);
                draw_metrics(&mut cv, scene.stats, part, parts, now_ms);
            }
            View::Dash => self.layout.draw(self.views.rank(panel).0, &mut cv, scene.stats, scene.seq, full),
            View::Pc | View::Media | View::Ai => {
                if let Some(face) = face {
                    ring = self.faces.draw(face, &mut cv, scene);
                }
            }
            View::Gif => {}
        }
        self.counters.draws += 1;
        self.counters.draw_us += started.elapsed().as_micros();
        ring
    }

    pub fn time_face<S: Listing>(&mut self, face: Face, canvas: &mut [u16], now: &Now<S>) -> u64 {
        let started = Instant::now();
        self.faces.draw(face, &mut Canvas::new(canvas, W, H), &now.scene);
        started.elapsed().as_micros()
    }

    fn show_blank(&mut self) {
        if self.pack.is_some() {
            return;
        }
        for panel in 0..COUNT {
            let slot = &mut self.slots[panel];
            let Some(surface) = slot.home.as_mut().filter(|_| slot.clear) else { continue };
            surface.canvas.fill(0);
            slot.clear = false;
            self.submit(panel, Show::Canvas { all: true, ring: None });
        }
    }

    fn target(&self, panel: usize) -> Option<usize> {
        let slot = &self.slots[panel];
        let pack = self.pack.filter(|_| slot.home.is_some() && self.views.shows_gif(panel))?;
        let ahead = || self.views.next_frame(panel).map(|f| if f < pack.frames.len() { f } else { 0 });
        slot.wanted.or_else(ahead).filter(|&f| slot.decoded != Some(f) && slot.bad != Some(f))
    }

    fn submit_ready(&mut self) {
        let Some(pack) = self.pack else { return };
        let rich = (0..COUNT).filter(|&panel| self.views.shows_gif(panel)).count() == 1;
        for panel in 0..COUNT {
            let band = self.views.band(panel).map(|b| (b.y as usize, (b.y + b.h) as usize));
            let slot = &mut self.slots[panel];
            let Some(frame) = slot.wanted.filter(|_| slot.home.is_some()) else { continue };
            if slot.bad == Some(frame) {
                (slot.wanted, slot.shown) = (None, None);
            }
            if slot.decoded != Some(frame) {
                continue;
            }
            let whole = pack.frames[frame].whole || slot.shown != Some(pack.before(frame)) || slot.band != band || slot.rich != rich;
            let clear = core::mem::take(&mut slot.clear);
            (slot.wanted, slot.shown, slot.band, slot.rich) = (None, Some(frame), band, rich);
            self.submit(panel, Show::Gif { pack, frame, whole, rich, clear, band });
        }
    }

    fn decode(&mut self) {
        let Some(pack) = self.pack else { return };
        let ready = |panel: &usize| self.target(*panel).is_some();
        let order = (1..=COUNT).map(|i| (self.turn + i) % COUNT);
        let urgent = order.clone().filter(|&panel| self.slots[panel].wanted.is_some()).find(ready);
        let Some(panel) = urgent.or_else(|| order.clone().find(ready)) else { return };
        let Some(frame) = self.target(panel) else { return };
        self.turn = panel;
        let slot = &mut self.slots[panel];
        let Some(surface) = &mut slot.home else { return };
        if surface.current.is_empty() {
            surface.current = vec![0; pack.w * pack.h];
        }
        self.scratch.resize(pack.scratch_len(), 0);
        let key = pack.frames[..=frame].iter().rposition(|f| f.whole).unwrap_or(0);
        let next = slot.decoded.map(|at| at + 1).filter(|at| (key + 1..=frame).contains(at)).unwrap_or(key);
        let started = Instant::now();
        let decoded = pack.apply(&mut surface.current, &mut self.scratch, next);
        self.counters.decodes += 1;
        self.counters.decode_us += started.elapsed().as_micros();
        slot.decoded = decoded.map(|()| next);
        if decoded.is_none() {
            (slot.bad, slot.shown) = (Some(frame), None);
            if !core::mem::replace(&mut self.told, true) {
                text(&mut self.actions, format!("gif: frame {next} did not decode"));
            }
        }
    }

    fn gather(&mut self, now_ms: u64) {
        self.actions.extend(self.faces.cover.take_request().map(Action::PcLine));
        for action in self.faces.images.take_actions() {
            match action {
                textimg::Action::Send(line) => self.actions.push(Action::PcLine(line)),
                textimg::Action::Load { key } => {
                    let file = self.files.as_mut().and_then(|f| f.read(&format!("txi.{key}")));
                    self.faces.images.loaded(key, file.as_deref());
                }
                textimg::Action::Save { key, file } => {
                    let saved = self.files.as_mut().is_some_and(|f| f.write(&format!("txi.{key}"), &file));
                    text(&mut self.actions, format!("textimg: {} {key} ({} B)", if saved { "saved" } else { "failed to save" }, file.len()));
                }
            }
        }
        if let Some(home) = self.faces.media.vpn_home_to_save(now_ms) {
            self.actions.push(Action::Save { space: "screens", key: "vpn_home", value: Value::Str(home.into()) });
        }
    }

    pub async fn shot(&mut self, panel: usize) -> Vec<u16> {
        self.settle(panel).await;
        let band = self.views.band(panel).map(|b| (b.y as usize, (b.y + b.h) as usize));
        let slot = &self.slots[panel];
        let mut copy = slot.home.as_ref().map_or_else(Vec::new, |s| s.canvas.to_vec());
        if let (Some(pack), Some(frame), Some(surface), true) = (self.pack, slot.decoded, &slot.home, self.views.shows_gif(panel)) {
            paint_gif(pack, frame, &surface.current, band, &mut copy);
        }
        WORK.send(Work::Ring { panel, copy }).await;
        RINGED.receive().await
    }

    pub async fn push_whole(&mut self, panel: usize) -> usize {
        self.settle(panel).await;
        let slot = &mut self.slots[panel];
        let gif = self.pack.zip(slot.decoded).filter(|_| self.views.shows_gif(panel));
        match gif {
            Some((pack, frame)) => {
                let (band, rich) = (slot.band, slot.rich);
                slot.shown = Some(frame);
                self.submit(panel, Show::Gif { pack, frame, whole: true, rich, clear: false, band });
            }
            None => self.submit(panel, Show::Canvas { all: true, ring: None }),
        }
        self.settle(panel).await;
        self.slots[panel].last_bytes
    }

    pub fn vis(&mut self, args: &str) -> Vec<String> {
        match args.trim() {
            word @ ("on" | "off") => {
                let on = word == "on";
                self.music.enable(on);
                self.actions.push(Action::Save { space: "vis", key: "on", value: Value::U8(on.into()) });
                vec![format!("vis: border {word} (saved)")]
            }
            "reset" => {
                self.music.reset();
                vec!["vis: counters reset".into()]
            }
            _ => self.music.report(),
        }
    }

    pub fn fps(&self) -> Vec<String> {
        let (m, now) = (meters(), Instant::now().as_millis());
        let mut lines: Vec<String> = (0..COUNT)
            .map(|i| {
                let priority = match self.views.priority(i, now) {
                    Priority::High => "HIGH",
                    Priority::Normal => "NORMAL",
                    Priority::Low => "LOW",
                };
                let cap = match self.views.cap(i) {
                    0 => 20,
                    cap => cap,
                };
                let stretch = if self.views.shows_gif(i) { format!("  stretch {:.2}", self.views.gif_stretch(i)) } else { String::new() };
                format!(
                    "panel {}: {:<7} {priority:<6} target {cap:<3} {:4.1} fps {:5.0} KB/s  deferred {}{stretch}",
                    i + 1,
                    self.views.view(i).name(),
                    m.fps[i],
                    m.kbps[i],
                    self.views.deferred(i)
                )
            })
            .collect();
        lines.push(format!("budget {}% | bus load {:.0}% | bucket {} B", self.views.budget(), m.bus_percent, self.views.bucket().0 as i32));
        lines
    }

    fn load_layout(&mut self) -> Vec<String> {
        let Some(json) = self.files.as_mut().and_then(|f| f.read(LAYOUT_FILE)) else {
            return vec![format!("layout: {LAYOUT_FILE} not found, keeping the current layout")];
        };
        match core::str::from_utf8(&json).map_err(|_| "JSON parse failed").and_then(Layout::parse) {
            Ok((layout, notes)) => self.use_layout(layout, true, notes),
            Err(why) => vec![format!("layout: {why}, keeping current layout")],
        }
    }

    fn use_layout(&mut self, layout: Layout, own: bool, notes: Vec<String>) -> Vec<String> {
        let pages = layout.pages();
        (self.layout, self.own_layout) = (layout, own);
        self.views.mark_dirty(None);
        notes.into_iter().map(|note| format!("layout: {note}")).chain([format!("layout: {pages} pages loaded")]).collect()
    }

    pub fn apply_layout(&mut self, json: &str) -> Result<Vec<String>, String> {
        let (layout, notes) = Layout::parse(json)?;
        if !self.files.as_mut().is_some_and(|f| f.write(LAYOUT_FILE, json.as_bytes())) {
            return Err(format!("write to {LAYOUT_FILE} failed"));
        }
        Ok(self.use_layout(layout, true, notes))
    }

    pub fn layout(&mut self, args: &str) -> Vec<String> {
        let (verb, rest) = args.trim().split_once(' ').unwrap_or((args.trim(), ""));
        match verb {
            "" | "show" => {
                let source = if self.own_layout { LAYOUT_FILE } else { "built-in default" };
                let head = format!("layout: {} pages ({source})", self.layout.pages());
                let pages = (0..self.layout.pages()).map(|i| format!("layout: page {i}: {} widgets", self.layout.widgets(i)));
                core::iter::once(head).chain(pages).collect()
            }
            "reload" => self.load_layout(),
            "default" => {
                let removed = self.files.as_mut().is_none_or(|f| f.remove(LAYOUT_FILE));
                let (layout, notes) = Layout::parse(layout::DEFAULT).expect("the built-in layout parses");
                let mut lines = self.use_layout(layout, false, notes);
                if !removed {
                    lines.push(format!("layout: could not remove {LAYOUT_FILE}"));
                }
                lines
            }
            "begin" => {
                self.upload = Some(String::new());
                vec!["layout: upload started".into()]
            }
            "data" => {
                let Some(upload) = &mut self.upload else { return vec!["layout: no upload in progress (run layout begin)".into()] };
                if upload.len() + rest.trim().len() > layout::MAX_BYTES.div_ceil(3) * 4 {
                    self.upload = None;
                    return vec!["layout: upload exceeded size limit".into()];
                }
                upload.push_str(rest.trim());
                Vec::new()
            }
            "end" => {
                let Some(upload) = self.upload.take() else { return vec!["layout: no upload in progress".into()] };
                let json = BASE64_STANDARD.decode(upload).ok().and_then(|bytes| String::from_utf8(bytes).ok());
                let Some(json) = json else { return vec!["layout: base64 decode failed".into()] };
                self.apply_layout(&json).unwrap_or_else(|why| vec![format!("layout: {why}")])
            }
            _ => vec!["layout: usage layout <show|reload|default|begin|data <b64>|end>".into()],
        }
    }
}

fn default_view(panel: usize) -> Option<View> {
    View::parse(&settings::PANEL_DEFAULT_VIEW_LIST[panel].trim_start_matches("VIEW_").to_ascii_lowercase())
}

fn system(views: &Views, chip_temp: f32) -> System {
    let m = meters();
    let free = |kind: MemoryCapability| HEAP.free_caps(kind.into());
    System {
        bus_percent: m.bus_percent,
        views: views.views(),
        fps: m.fps,
        kbps: m.kbps,
        free_psram: free(MemoryCapability::External),
        free_heap: free(MemoryCapability::Internal),
        chip_temp,
    }
}
