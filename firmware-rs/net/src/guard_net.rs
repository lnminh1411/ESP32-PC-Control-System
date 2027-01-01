//! A small network that reads a title letter by letter and says how much it looks like an adult one. Three convolutions
//! over 80 letters, 8-bit weights (`guard_net.bin`, written by scripts/title_guard). On the board the sums run in the
//! ESP32-S3's vector unit, 16 products at a time; elsewhere plain Rust gives the same numbers.

use alloc::vec;

/// A title and its score, to check the vector unit on the board against the PC.
pub const SAMPLE: (&str, i32) = ("Minecraft NeoForge 1.21.1 - Singleplayer", -22616);

const LETTERS: usize = 80;
const CODES: usize = 512;
const IN: usize = 32;
const WIDE: usize = 64;
const SPAN: usize = 3;

/// The vector unit only loads from addresses that divide by 16.
#[repr(C, align(16))]
struct Aligned<T>(T);

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Lane([i8; 16]);

const CONVS: [usize; 3] = [WIDE * SPAN * IN, WIDE * SPAN * WIDE, WIDE * SPAN * WIDE];
const CONVS_AT: usize = CODES * IN;
const LAST_AT: usize = CONVS_AT + CONVS[0] + CONVS[1] + CONVS[2];
const BIAS_AT: usize = LAST_AT + WIDE;
const SCALE_AT: usize = BIAS_AT + 3 * WIDE * 4;
const SIZE: usize = SCALE_AT + 7 * 4;

static NET: &Aligned<[u8; SIZE]> = &Aligned(*include_bytes!("guard_net.bin"));

fn lanes(at: usize, bytes: usize) -> &'static [Lane] {
    assert!(at % 16 == 0 && bytes % 16 == 0 && at + bytes <= SIZE);
    // Safety: NET is aligned to 16, `at` keeps that, and the range was just checked
    unsafe { core::slice::from_raw_parts(NET.0.as_ptr().add(at).cast(), bytes / 16) }
}

fn number(at: usize) -> i32 {
    i32::from_le_bytes([NET.0[at], NET.0[at + 1], NET.0[at + 2], NET.0[at + 3]])
}

fn biases() -> &'static [i32; 3 * WIDE] {
    const { assert!(BIAS_AT % 16 == 0 && cfg!(target_endian = "little")) };
    // Safety: in range and aligned, see above; every bit pattern is a number
    unsafe { &*NET.0.as_ptr().add(BIAS_AT).cast() }
}

fn code(c: char) -> usize {
    let c = c as u32;
    if c < 128 { c as usize } else { 128 + ((c.wrapping_mul(40503) & 0xffff) % 384) as usize }
}

/// Sum of all products of `a` and `b`, N * 16 numbers each.
#[cfg(target_arch = "xtensa")]
#[inline(always)]
fn dot<const N: usize>(a: &[Lane; N], b: &[Lane; N]) -> i32 {
    let sum: i32;
    // Safety: reads N aligned lanes from both. Only this code uses the vector registers, in one task: a task switch does
    // not save them, and the compiler never uses them by itself.
    unsafe {
        core::arch::asm!(
            "ee.zero.accx",
            "ee.vld.128.ip q0, {a}, 16",
            "ee.vld.128.ip q1, {b}, 16",
            ".rept {more}",
            "ee.vmulas.s8.accx.ld.ip q0, {a}, 16, q0, q1",
            "ee.vld.128.ip q1, {b}, 16",
            ".endr",
            "ee.vmulas.s8.accx q0, q1",
            "nop",
            "nop",
            "rur.accx_0 {sum}",
            a = inout(reg) a.as_ptr() => _,
            b = inout(reg) b.as_ptr() => _,
            sum = out(reg) sum,
            more = const N - 1,
            options(readonly, nostack),
        );
    }
    sum
}

#[cfg(not(target_arch = "xtensa"))]
fn dot<const N: usize>(a: &[Lane; N], b: &[Lane; N]) -> i32 {
    a.iter().zip(b).flat_map(|(a, b)| a.0.iter().zip(&b.0)).map(|(&a, &b)| i32::from(a) * i32::from(b)).sum()
}

const OUT: usize = WIDE / 16;

/// One convolution. `from` has an empty step before and after the real ones; N lanes are three steps of it. The result is
/// laid out the same way.
#[cfg_attr(target_arch = "xtensa", optimize(speed))]
fn convolve<const N: usize>(layer: usize, from: &[Lane], to: &mut [Lane]) {
    let filters = lanes(CONVS_AT + CONVS[..layer].iter().sum::<usize>(), CONVS[layer]).as_chunks::<N>().0;
    let bias = &biases()[layer * WIDE..][..WIDE];
    let (times, shift) = (i64::from(number(SCALE_AT + layer * 8)), number(SCALE_AT + layer * 8 + 4));
    for (window, out) in from.windows(N).step_by(N / SPAN).zip(to[OUT..].as_chunks_mut::<OUT>().0) {
        let window: &[Lane; N] = window.try_into().unwrap_or(&[Lane([0; 16]); N]);
        for (i, (filter, bias)) in filters.iter().zip(bias).enumerate() {
            let sum = dot(window, filter) + bias;
            let scaled = (i64::from(sum) * times + (1 << (shift - 1))) >> shift;
            out[i / 16].0[i % 16] = scaled.clamp(0, 127) as i8;
        }
    }
}

fn keep_larger(to: &mut [Lane], from: &[Lane]) {
    for (a, b) in to.iter_mut().zip(from) {
        for (a, b) in a.0.iter_mut().zip(b.0) {
            *a = (*a).max(b);
        }
    }
}

/// Every two steps become one. Leaves an empty step behind the last.
fn halve(steps: &mut [Lane], count: usize) {
    for i in 0..count / 2 {
        let (a, b) = (OUT * (1 + 2 * i), OUT * (2 + 2 * i));
        let mut larger = [Lane([0; 16]); OUT];
        larger.copy_from_slice(&steps[a..b]);
        keep_larger(&mut larger, &steps[b..b + OUT]);
        steps[OUT * (1 + i)..OUT * (2 + i)].copy_from_slice(&larger);
    }
    let end = OUT * (1 + count / 2);
    steps[end..end + OUT].fill(Lane([0; 16]));
}

/// The higher, the more the title looks like an adult one.
pub fn score(title: &str) -> i32 {
    const EMPTY: Lane = Lane([0; 16]);
    let mut letters = vec![EMPTY; (LETTERS + 2) * IN / 16];
    let codes = lanes(0, CONVS_AT);
    let mut title = title.chars().flat_map(char::to_lowercase);
    for step in letters[IN / 16..].as_chunks_mut::<{ IN / 16 }>().0.iter_mut().take(LETTERS) {
        let code = title.next().map_or(0, code);
        step.copy_from_slice(&codes[code * IN / 16..(code + 1) * IN / 16]);
    }
    let (mut a, mut b) = (vec![EMPTY; (LETTERS + 2) * OUT], vec![EMPTY; (LETTERS / 2 + 2) * OUT]);
    convolve::<{ SPAN * IN / 16 }>(0, &letters, &mut a);
    halve(&mut a, LETTERS);
    convolve::<{ SPAN * OUT }>(1, &a[..(LETTERS / 2 + 2) * OUT], &mut b);
    halve(&mut b, LETTERS / 2);
    convolve::<{ SPAN * OUT }>(2, &b[..(LETTERS / 4 + 2) * OUT], &mut a);
    let mut best = [EMPTY; OUT];
    for step in a[OUT..].as_chunks::<OUT>().0.iter().take(LETTERS / 4) {
        keep_larger(&mut best, step);
    }
    let last = lanes(LAST_AT, WIDE);
    let sum: i32 = best.iter().zip(last).flat_map(|(a, b)| a.0.into_iter().zip(b.0)).map(|(a, b)| i32::from(a) * i32::from(b)).sum();
    sum + number(SCALE_AT + 24)
}
