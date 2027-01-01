//! Console benchmarks and memory use, core load, with the C++ firmware's tests and output lines.

use alloc::{format, string::String, vec, vec::Vec};
use core::{
    alloc::{GlobalAlloc, Layout},
    hint::black_box,
    ptr::NonNull,
    slice,
    sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed},
};

use embassy_time::{Instant, Timer};
use esp_alloc::{HEAP, MemoryCapability::{self, External, Internal}};
use esp_hal::{
    clock::CpuClock,
    efuse::chip_revision,
    interrupt::wait_for_interrupt,
    system::{Cpu, Stack},
    xtensa_lx::timer::get_cycle_count,
};
use faces::{Face, diag::Listing};
use settings::SPI_HZ;

use crate::{
    display::{Counters, Display, Meters, Now, meters},
    files::{self, SharedFlash, lock},
    panels::{COUNT, PIXELS},
};

const KB: usize = 1024;
const MB: usize = 1024 * KB;
const SRAM: usize = 512 * KB;
const CPU_MHZ: u32 = CpuClock::max() as u32;
const APP: (u32, usize) = (0x1_0000, 0x6E_0000);
const TABLE: u32 = 0x8000;
const RUNS: usize = 15;

pub trait Host {
    fn log(&mut self, line: &str);
    fn feed(&mut self);
    async fn print(&mut self, text: &str) -> bool;
    fn chip_temp(&mut self) -> f32;
}

const CORES: usize = 2;
const LONGEST_LOOP: u32 = 200;
static WATCHED: AtomicBool = AtomicBool::new(false);
static IDLE: [[AtomicU32; 2]; CORES] = [const { [const { AtomicU32::new(0) }; 2] }; CORES];

pub extern "C" fn idle() -> ! {
    let [low, high] = &IDLE[Cpu::current() as usize];
    loop {
        let mut last = get_cycle_count();
        while WATCHED.load(Relaxed) {
            let now = get_cycle_count();
            let passed = now.wrapping_sub(last);
            last = now;
            if passed < LONGEST_LOOP {
                let (sum, over) = low.load(Relaxed).overflowing_add(passed);
                low.store(sum, Relaxed);
                if over {
                    high.store(high.load(Relaxed).wrapping_add(1), Relaxed);
                }
            }
        }
        wait_for_interrupt();
    }
}

fn idle_cycles(core: usize) -> u64 {
    let [low, high] = &IDLE[core];
    loop {
        let (before, value) = (high.load(Relaxed), low.load(Relaxed));
        if high.load(Relaxed) == before {
            return u64::from(before) << 32 | u64::from(value);
        }
    }
}

struct Baseline {
    at: Instant,
    idle: [u64; CORES],
    meters: Meters,
    counters: Counters,
}

impl Baseline {
    fn take(display: &Display) -> Baseline {
        Baseline { at: Instant::now(), idle: core::array::from_fn(idle_cycles), meters: meters(), counters: display.counters() }
    }
}

#[derive(Default)]
pub struct Perf(Option<Baseline>);

impl Perf {
    pub fn report(&mut self, display: &Display) -> Vec<String> {
        WATCHED.store(true, Relaxed);
        let new = Baseline::take(display);
        let Some(old) = self.0.take() else {
            self.0 = Some(new);
            return vec!["perf: baseline taken, run again".into()];
        };
        let us = (new.at - old.at).as_micros().max(1) as f64;
        let load = |core: usize| (100.0 - (new.idle[core] - old.idle[core]) as f64 * 100.0 / f64::from(CPU_MHZ) / us).max(0.0);
        let m = new.meters;
        let share = |now: u64, before: u64| (now - before) as f64 * 100.0 / us;
        let mut lines = vec![
            format!("perf {:.1}s: core0 {:.1}%  core1 {:.1}%  spi {:.0}%", us / 1e6, load(0), load(1), m.bus_percent),
            format!("  flush DMA wait {:.1}%  fps {:.1} / {:.1} / {:.1}", share(m.wait_us, old.meters.wait_us), m.fps[0], m.fps[1], m.fps[2]),
        ];
        let (c, o) = (new.counters, old.counters);
        let frames = f64::from(c.decodes - o.decodes);
        if frames > 0.0 {
            lines.push(format!(
                "  gif decode {:.1}% of core 1, {:.1} ms a frame; flush packs RGB444 in {:.1} ms",
                share(c.decode_us, o.decode_us),
                (c.decode_us - o.decode_us) as f64 / 1000.0 / frames,
                (m.pack_us - old.meters.pack_us) as f64 / 1000.0 / frames
            ));
        }
        let draws = f64::from(c.draws - o.draws);
        if draws > 0.0 {
            lines.push(format!("  drawing {:.1}% of core 1, {:.1} ms a face", share(c.draw_us, o.draw_us), (c.draw_us - o.draw_us) as f64 / 1000.0 / draws));
        }
        let kbps: f32 = m.kbps.iter().sum();
        lines.push(format!("  canvas internal 0/0/0  internal heap free {}K", HEAP.free_caps(Internal.into()) / KB));
        lines.push(format!("  wire {kbps:.0} KB/s = {:.1}% of {} MHz", kbps * 1024.0 * 800.0 / SPI_HZ as f32, SPI_HZ / 1_000_000));
        self.0 = Some(new);
        lines
    }

    pub fn stop_if_unused(&mut self) {
        if self.0.as_ref().is_some_and(|b| b.at.elapsed().as_secs() >= 60) {
            self.0 = None;
            WATCHED.store(false, Relaxed);
        }
    }
}

const PAINT: u32 = 0xA5A5_5A5A;
const GUARD: usize = 256;
const MARGIN: usize = 1024;
static STACKS: [[AtomicUsize; 2]; CORES] = [const { [const { AtomicUsize::new(0) }; 2] }; CORES];

fn paint(core: usize, from: usize, to: usize, top: usize) {
    for at in (from..to).step_by(4) {
        // SAFETY: the caller passes stack memory below every live frame, aligned to words.
        unsafe { (at as *mut u32).write_volatile(PAINT) };
    }
    STACKS[core][0].store(from, Relaxed);
    STACKS[core][1].store(top, Relaxed);
}

#[inline(never)]
pub fn watch_stacks<const SIZE: usize>(second: &mut Stack<SIZE>) {
    unsafe extern "C" {
        static _stack_start_cpu0: u32;
        static _stack_end_cpu0: u32;
    }
    let mark = 0_u32;
    let live = &raw const *black_box(&mark) as usize;
    let (bottom, top) = ((&raw const _stack_end_cpu0) as usize, (&raw const _stack_start_cpu0) as usize);
    if (bottom..top).contains(&live) {
        paint(0, bottom + GUARD, (live - MARGIN) & !3, top);
    }
    let bottom = second.bottom() as usize;
    paint(1, bottom + GUARD, bottom + SIZE, bottom + SIZE);
}

fn stack_left(core: usize) -> Option<(usize, usize)> {
    let [from, top] = STACKS[core].each_ref().map(|a| a.load(Relaxed));
    let untouched = |at: &usize| {
        // SAFETY: inside this core's stack, which stays mapped; any word is a valid u32.
        unsafe { (*at as *const u32).read_volatile() == PAINT }
    };
    (from > 0).then(|| (4 * (from..top).step_by(4).skip_while(|at| !untouched(at)).take_while(untouched).count(), top - from + GUARD))
}

struct Block {
    at: NonNull<u32>,
    layout: Layout,
}

impl Block {
    fn new(kind: MemoryCapability, bytes: usize) -> Option<Block> {
        let layout = Layout::from_size_align(bytes, 4).ok().filter(|l| l.size() > 0)?;
        // SAFETY: the size is not zero.
        let at = unsafe { HEAP.alloc_caps(kind.into(), layout) };
        NonNull::new(at.cast::<u32>()).map(|at| {
            // SAFETY: the allocation is `bytes` long and nobody else has it.
            unsafe { at.as_ptr().cast::<u8>().write_bytes(0x5A, bytes.min(MB)) };
            Block { at, layout }
        })
    }

    fn words(&mut self) -> &mut [u32] {
        // SAFETY: an exclusive, filled allocation of this size, aligned to words.
        unsafe { slice::from_raw_parts_mut(self.at.as_ptr(), self.layout.size() / 4) }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: allocated from this heap with this layout, and freed once.
        unsafe { HEAP.dealloc(self.at.as_ptr().cast(), self.layout) };
    }
}

fn largest(kind: MemoryCapability) -> usize {
    let (mut fits, mut too_big) = (0, HEAP.free_caps(kind.into()) + 1);
    while too_big - fits > 256 {
        let bytes = (fits + too_big) / 2;
        let Ok(layout) = Layout::from_size_align(bytes, 4) else { break };
        // SAFETY: the size is not zero, and the block goes back unread.
        let at = unsafe { HEAP.alloc_caps(kind.into(), layout) };
        if at.is_null() {
            too_big = bytes;
        } else {
            // SAFETY: just allocated with this layout.
            unsafe { HEAP.dealloc(at, layout) };
            fits = bytes;
        }
    }
    fits
}

static LOWEST: [AtomicUsize; 2] = [const { AtomicUsize::new(usize::MAX) }; 2];

pub fn sample_heap() {
    for (lowest, kind) in LOWEST.iter().zip([Internal, External]) {
        lowest.fetch_min(HEAP.free_caps(kind.into()), Relaxed);
    }
}

fn total(kind: MemoryCapability) -> usize {
    HEAP.stats().region_stats.iter().flatten().filter(|r| r.capabilities.contains(kind)).map(|r| r.size).sum()
}

fn rate(bytes: usize, us: u64) -> f64 {
    if us > 0 { bytes as f64 / us as f64 } else { 0.0 }
}

fn timed(work: impl FnOnce()) -> u64 {
    let started = Instant::now();
    work();
    started.elapsed().as_micros()
}

async fn pause() {
    Timer::after_millis(1).await;
}

fn info(host: &mut impl Host, flash: Option<&'static SharedFlash>) {
    let rev = chip_revision();
    host.log(&format!(
        "bench: ESP32-S3 rev {}.{}, {CORES} cores @ {CPU_MHZ} MHz | flash {} MB | PSRAM {} MB",
        rev.major,
        rev.minor,
        flash.map_or(0, |f| lock(f).capacity() / MB),
        total(External).div_ceil(MB)
    ));
    let free = |kind: MemoryCapability| HEAP.free_caps(kind.into());
    host.log(&format!("bench: heap internal {} free (largest {}) | PSRAM {} free", free(Internal), largest(Internal), free(External)));
}

fn kb_line(host: &mut impl Host, what: &str, used: usize, total: usize, extra: &str) {
    let percent = if total > 0 { 100.0 * used as f64 / total as f64 } else { 0.0 };
    host.log(&format!("usage {what:<14} {:7} KB used of {:7} KB ({percent:2.0}%){extra}", used / KB, total / KB));
}

fn read_flash(flash: &'static SharedFlash, at: u32, words: &mut [u32]) -> bool {
    lock(flash).read(at, words).is_ok()
}

fn partitioned(flash: &'static SharedFlash) -> usize {
    const ENTRY: u32 = 32;
    let mut entry = [0; 8];
    (0..95).map(|i| TABLE + i * ENTRY).map_while(|at| (read_flash(flash, at, &mut entry) && entry[0] as u16 == 0x50AA).then_some(entry[2] as usize)).sum()
}

fn image_length(flash: &'static SharedFlash) -> Option<usize> {
    let mut head = [0; 6];
    let (start, size) = APP;
    if !read_flash(flash, start, &mut head) || head[0] as u8 != 0xE9 {
        return None;
    }
    let mut at = 24;
    for _ in 0..(head[0] >> 8) as u8 {
        let mut segment = [0; 2];
        if at >= size || !read_flash(flash, start + at as u32, &mut segment) {
            return None;
        }
        at += 8 + segment[1] as usize;
    }
    let hash = if head[5] >> 24 == 1 { 32 } else { 0 };
    Some((at + 1).next_multiple_of(16) + hash)
}

fn saved_entries(flash: &'static SharedFlash) -> (usize, usize) {
    const PER_PAGE: usize = 126;
    const WRITTEN: u32 = 0b10;
    let pages = files::NVS.step_by(4096);
    let total = pages.len() * PER_PAGE;
    let used = pages
        .map(|page| {
            let mut states = [0; 8];
            if !read_flash(flash, page + 32, &mut states) || states[0] == u32::MAX && states[7] == u32::MAX {
                return 0;
            }
            (0..PER_PAGE).filter(|i| states[i / 16] >> (i % 16 * 2) & 3 == WRITTEN).count()
        })
        .sum();
    (used, total)
}

fn usage(host: &mut impl Host, display: &Display, flash: Option<&'static SharedFlash>) {
    sample_heap();
    let lowest = LOWEST.each_ref().map(|l| l.load(Relaxed) / KB);
    let (size, free) = (total(Internal), HEAP.free_caps(Internal.into()));
    let extra = format!(" | heap {} KB, lowest free seen {} KB, largest block {} KB", size / KB, lowest[0], largest(Internal) / KB);
    kb_line(host, "SRAM", SRAM - free, SRAM, &extra);
    host.log(&format!("usage   SRAM static (code, data, ROM, cache) {} KB, heap in use {} KB", (SRAM - size) / KB, (size - free) / KB));

    let (size, free) = (total(External), HEAP.free_caps(External.into()));
    let extra = format!(" | lowest free seen {} KB, largest block {} KB", lowest[1], largest(External) / KB);
    kb_line(host, "PSRAM", size - free, size, &extra);

    if let Some(flash) = flash {
        let capacity = lock(flash).capacity();
        kb_line(host, "flash", partitioned(flash), capacity, " | partitioned (bootloader + table below 0x10000 not counted)");
        if let Some(length) = image_length(flash) {
            kb_line(host, "app image", length, APP.1, " | running from factory (the only app slot)");
        }
    }
    if let Some((used, size)) = display.files_used() {
        kb_line(host, "files (ffat)", used, size, "");
    }
    if let Some((used, all)) = flash.map(saved_entries) {
        host.log(&format!("usage NVS            {used} of {all} entries used"));
    }
    let mut line = String::from("usage stacks (least free, bytes):");
    for (core, name) in ["core0", "core1"].iter().enumerate() {
        if let Some((left, size)) = stack_left(core) {
            line += &format!(" {name} {left} of {size}");
        }
    }
    host.log(&line);
}

async fn cpu(host: &mut impl Host) {
    const N: u32 = 20_000_000;
    let us = timed(|| {
        let mut x = black_box(1_u32);
        for _ in 0..N {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        }
        black_box(x);
    });
    let (n, time) = (f64::from(N), us as f64);
    host.log(&format!("bench cpu: int mul-add {:.1} M/s ({:.2} cycles each)", n / time, time * f64::from(CPU_MHZ) / n));
    pause().await;

    const F: u32 = 10_000_000;
    let us = timed(|| {
        let (mut a, b, c) = (black_box(1.0_f32), black_box(1.000_000_1_f32), black_box(1e-7_f32));
        for _ in 0..F {
            a = a * b + c;
        }
        black_box(a);
    });
    host.log(&format!("bench cpu: float mul-add {:.1} MFLOPS (single precision, FPU)", 2.0 * f64::from(F) / us as f64));
    pause().await;

    const D: u32 = 1_000_000;
    let us = timed(|| {
        let (mut a, b, c) = (black_box(1.0_f64), black_box(1.000_000_1_f64), black_box(1e-7_f64));
        for _ in 0..D {
            a = a * b + c;
        }
        black_box(a);
    });
    host.log(&format!("bench cpu: double mul-add {:.2} MFLOPS (software)", 2.0 * f64::from(D) / us as f64));
    pause().await;
}

fn read_all(words: &[u32]) {
    let mut sum = 0_u32;
    for word in words {
        // SAFETY: a plain read of a live reference.
        sum = sum.wrapping_add(unsafe { (word as *const u32).read_volatile() });
    }
    black_box(sum);
}

async fn copy_write_read(host: &mut impl Host, name: &str, a: &mut [u32], b: &mut [u32], total: usize) {
    let bytes = size_of_val(a);
    let rounds = total / bytes;
    let copy = timed(|| (0..rounds).for_each(|_| black_box(&mut *b).copy_from_slice(black_box(a))));
    pause().await;
    let write = timed(|| {
        for round in 0..rounds {
            // SAFETY: every byte pattern is a valid word, and the length is this slice's own.
            unsafe { black_box(&mut *b).as_mut_ptr().write_bytes(round as u8, b.len()) };
        }
    });
    pause().await;
    let read = timed(|| (0..rounds).for_each(|_| read_all(a)));
    let moved = rounds * bytes;
    host.log(&format!(
        "bench {name}: copy {:.1} MB/s | write {:.1} MB/s | read {:.1} MB/s  ({} KB buffers)",
        rate(moved, copy),
        rate(moved, write),
        rate(moved, read),
        bytes / KB
    ));
    pause().await;
}

async fn latency(host: &mut impl Host, name: &str, words: &mut [u32]) {
    let count = words.len();
    for (i, word) in words.iter_mut().enumerate() {
        *word = (i as u32).wrapping_mul(2_654_435_761).wrapping_add(12_345) % count as u32;
    }
    const N: u32 = 200_000;
    let us = timed(|| {
        let mut at = 0;
        for _ in 0..N {
            at = words[at as usize];
        }
        black_box(at);
    });
    host.log(&format!("bench {name}: random read {:.0} ns each ({} KB span)", us as f64 * 1000.0 / f64::from(N), count * 4 / KB));
    pause().await;
}

async fn memory(host: &mut impl Host) {
    const SMALL: usize = 4 * KB;
    let mut internal = Block::new(Internal, SMALL);
    match (&mut internal, Block::new(Internal, SMALL)) {
        (Some(a), Some(mut b)) => {
            copy_write_read(host, "SRAM", a.words(), b.words(), 16 * MB).await;
            latency(host, "SRAM", a.words()).await;
        }
        _ => host.log("bench SRAM: no 4 KB internal buffers free"),
    }
    host.feed();
    let (Some(mut a), Some(mut b)) = (Block::new(External, MB), Block::new(External, MB)) else {
        host.log("bench PSRAM: no 1 MB buffers free");
        return;
    };
    copy_write_read(host, "PSRAM", a.words(), b.words(), 8 * MB).await;
    latency(host, "PSRAM", a.words()).await;
    if let Some(internal) = &mut internal {
        let to = internal.words();
        let us = timed(|| (0..4).for_each(|_| a.words().chunks_exact(to.len()).for_each(|from| black_box(&mut *to).copy_from_slice(from))));
        host.log(&format!("bench PSRAM->SRAM: copy {:.1} MB/s", rate(4 * MB, us)));
    }
    host.feed();
}

async fn psram(host: &mut impl Host, megabytes: usize) {
    const PASSES: u32 = 8;
    let count = if megabytes < 1 { 4 } else { megabytes.min(6) };
    let mut blocks: heapless::Vec<Block, 6> = (0..count).map_while(|_| Block::new(External, MB)).collect();
    if blocks.is_empty() {
        host.log("bench psram: no 1 MB block free");
        return;
    }
    let pattern = |at: *const u32, pass: u32| {
        let mut x = at as u32 ^ 0x9E37_79B9_u32.wrapping_mul(pass + 1);
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        if pass & 1 == 1 { !x } else { x }
    };
    let (before, started, mut errors) = (host.chip_temp(), Instant::now(), 0_u32);
    for pass in 0..PASSES {
        for block in &mut blocks {
            for word in block.words() {
                *word = pattern(word, pass);
            }
            host.feed();
        }
        for block in &mut blocks {
            for word in block.words().iter() {
                let (want, got) = (pattern(word, pass), *black_box(word));
                if got != want {
                    errors += 1;
                    if errors <= 6 {
                        host.log(&format!("bench psram: pass {pass} at {:p} want {want:08x} got {got:08x} (bits {:08x})", word, want ^ got));
                    }
                }
            }
            host.feed();
            pause().await;
        }
    }
    let ms = started.elapsed().as_micros() as f64 / 1000.0;
    let after = host.chip_temp();
    host.log(&format!("bench psram: {} MB x {PASSES} passes, {errors} bad words, {ms:.0} ms, chip {before:.1} -> {after:.1} C", blocks.len()));
}

async fn flash_speed(host: &mut impl Host, flash: Option<&'static SharedFlash>, mapped: Option<&'static [u8]>) {
    if let (Some(flash), Some(mut block)) = (flash, Block::new(Internal, 4 * KB)) {
        let us = timed(|| {
            for at in files::FILES.step_by(4 * KB) {
                read_flash(flash, at, block.words());
            }
        });
        host.log(&format!("bench flash: raw read {:.2} MB/s (4 KB reads, 1 MB)", rate(MB, us)));
    } else {
        host.log("bench flash: no DMA buffer");
    }
    pause().await;
    match mapped.and_then(|m| m.get(..MB)) {
        Some(bytes) => {
            let us = timed(|| {
                let words = bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w));
                black_box(words.fold(0_u32, u32::wrapping_add));
            });
            host.log(&format!("bench flash: mapped read {:.2} MB/s (through the cache, 1 MB)", rate(MB, us)));
        }
        None => host.log("bench flash: mmap failed"),
    }
    pause().await;
}

async fn spi(host: &mut impl Host, display: &mut Display) {
    let wire = SPI_HZ as f64 / 8.0 / 1e6;
    for panel in 0..COUNT {
        let started = Instant::now();
        let bytes = display.push_whole(panel).await;
        let us = started.elapsed().as_micros();
        let speed = rate(bytes, us);
        host.log(&format!(
            "bench SPI panel {}: full frame {:.1} ms, {bytes} B -> {speed:.2} MB/s ({:.0}% of the {} MHz wire){}",
            panel + 1,
            us as f64 / 1000.0,
            100.0 * speed / wire,
            SPI_HZ / 1_000_000,
            if display.views.shows_gif(panel) { " [GIF]" } else { "" }
        ));
        pause().await;
    }
}

async fn draw_times<S: Listing>(host: &mut impl Host, display: &mut Display, now: &Now<'_, S>) {
    let mut canvas = vec![0; PIXELS];
    for face in [Face::Pc, Face::Media, Face::Weather, Face::Usage, Face::LocalAi, Face::Clock] {
        let mut us: [u64; RUNS] = core::array::from_fn(|_| display.time_face(face, &mut canvas, now));
        us.sort_unstable();
        host.log(&format!("bench face {face:?}: draw {:.1} ms (median of {RUNS}, {:.1} to {:.1})", us[RUNS / 2] as f64 / 1e3, us[0] as f64 / 1e3, us[RUNS - 1] as f64 / 1e3));
        host.feed();
        pause().await;
    }
}

async fn usb(host: &mut impl Host, kb: usize) {
    let kb = if (1..=4096).contains(&kb) { kb } else { 256 };
    let mut line = "U".repeat(KB - 1);
    line.push('\n');
    host.log(&format!("bench usb: sending {kb} KB"));
    let (started, mut sent) = (Instant::now(), 0);
    while sent < kb * KB && host.print(&line).await {
        sent += KB;
        host.feed();
    }
    let us = started.elapsed().as_micros();
    host.log(&format!("bench usb: CDC write {:.2} MB/s ({} KB in {:.0} ms)", rate(sent, us), sent / KB, us as f64 / 1000.0));
}

pub async fn run<S: Listing>(args: &str, host: &mut impl Host, display: &mut Display, flash: Option<&'static SharedFlash>, now: &Now<'_, S>) {
    let mut words = args.split_ascii_whitespace();
    let what = words.next().unwrap_or("all");
    let number = words.next().and_then(|n| n.parse().ok());
    let wants = |name: &str| what == "all" || what == name;
    info(host, flash);
    if wants("usage") {
        usage(host, display, flash);
    }
    if wants("cpu") {
        cpu(host).await;
        host.feed();
    }
    if wants("mem") {
        memory(host).await;
    }
    if wants("flash") {
        flash_speed(host, flash, display.mapped()).await;
        host.feed();
    }
    if wants("spi") {
        spi(host, display).await;
    }
    if wants("faces") {
        draw_times(host, display, now).await;
    }
    match what {
        "usb" => usb(host, number.unwrap_or(256)).await,
        "psram" => psram(host, number.unwrap_or(4)).await,
        _ => {}
    }
    host.log("bench: done");
}
