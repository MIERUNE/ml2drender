//! Lane-by-lane comparison of `libm4` with std's `f32::atan`, `atan2`, `sin` and `cos`
//! (compiler_builtins' libm on wasm32). Each export returns the number of mismatching results;
//! `first(i)` holds the first mismatch: argument bits (two for atan2), result, expected.

#[path = "../../crates/core/src/render/v128.rs"]
#[allow(dead_code)]
mod v128;

use v128::*;

#[path = "../../crates/core/src/render/libm4.rs"]
#[allow(dead_code)]
mod libm4;

use libm4::L4;

static mut FIRST: [u32; 4] = [0; 4];

#[unsafe(no_mangle)]
pub extern "C" fn first(i: u32) -> u32 {
    // SAFETY: single-threaded WASM.
    unsafe { FIRST[i as usize] }
}

fn lanes(v: v128::v128) -> [f32; 4] {
    [f32x4_extract_lane::<0>(v), f32x4_extract_lane::<1>(v), f32x4_extract_lane::<2>(v), f32x4_extract_lane::<3>(v)]
}

/// Counts a mismatch (NaN matches any NaN: their payloads are not specified).
fn check(n: &mut u32, args: [u32; 2], got: f32, want: f32) {
    if got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()) {
        return;
    }
    if *n == 0 {
        // SAFETY: single-threaded WASM.
        unsafe { FIRST = [args[0], args[1], got.to_bits(), want.to_bits()] };
    }
    *n += 1;
}

/// The four consecutive bit patterns from `b`.
fn four(b: u32) -> [f32; 4] {
    std::array::from_fn(|j| f32::from_bits(b.wrapping_add(j as u32)))
}

/// `count` (a multiple of 4) bit patterns from `start`.
#[unsafe(no_mangle)]
pub extern "C" fn check_atan(start: u32, count: u32) -> u32 {
    let l = L4::new();
    let mut n = 0;
    for g in 0..count / 4 {
        let x = four(start.wrapping_add(g * 4));
        let r = lanes(l.atan(f32x4(x[0], x[1], x[2], x[3])));
        for j in 0..4 {
            check(&mut n, [x[j].to_bits(), 0], r[j], std::hint::black_box(x[j]).atan());
        }
    }
    n
}

#[unsafe(no_mangle)]
pub extern "C" fn check_sin_cos(start: u32, count: u32) -> u32 {
    let l = L4::new();
    let mut n = 0;
    for g in 0..count / 4 {
        let x = four(start.wrapping_add(g * 4));
        let (s, c) = l.sin_cos(f32x4(x[0], x[1], x[2], x[3]));
        let (s, c) = (lanes(s), lanes(c));
        for j in 0..4 {
            let v = std::hint::black_box(x[j]);
            check(&mut n, [x[j].to_bits(), 1], s[j], v.sin());
            check(&mut n, [x[j].to_bits(), 2], c[j], v.cos());
        }
    }
    n
}

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// One argument: random bits, slope-like values (as hillshade passes), special values, or a
/// random magnitude in 2^-79..2^-47 or 2^65..2^127.
fn pick(s: &mut u64) -> f32 {
    const SPECIAL: [f32; 12] = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
        f32::MIN_POSITIVE,
        1e-45,
        -1e-45,
        3.4e38,
        -3.4e38,
    ];
    let r = xorshift(s);
    let bits = (r >> 32) as u32;
    match r % 8 {
        0 | 1 => f32::from_bits(bits),
        2..=4 => {
            let k = ((r >> 8) % 256) as f32 / 255.0;
            let f = ((r >> 20) % 1000) as f32 / 1000.0;
            (k - 128.0 / 255.0) * 8.0 / (0.1 + f) * if (r >> 40) & 1 == 1 { -1.0 } else { 1.0 }
        }
        5 => SPECIAL[((r >> 8) % SPECIAL.len() as u64) as usize],
        6 => f32::from_bits((bits & 0x807f_ffff) | ((0x30 + ((r >> 16) % 0x20) as u32) << 23)),
        _ => f32::from_bits((bits & 0x807f_ffff) | ((0x60 + ((r >> 16) % 0x40) as u32) << 23)),
    }
}

/// `groups` groups of four (y, x): random pairs, and a quarter with |y/x| near 2^26 or 2^-26.
#[unsafe(no_mangle)]
pub extern "C" fn check_atan2(seed: u64, groups: u32) -> u32 {
    let l = L4::new();
    let mut s = seed | 1;
    let mut n = 0;
    for _ in 0..groups {
        let y: [f32; 4] = std::array::from_fn(|_| pick(&mut s));
        let x: [f32; 4] = std::array::from_fn(|j| {
            let r = xorshift(&mut s);
            if r.is_multiple_of(4) {
                let e = if (r >> 8) & 1 == 0 { 26 } else { -26 } + ((r >> 9) % 3) as i32 - 1;
                let v = f32::from_bits((y[j].to_bits() as i32 - (e << 23)) as u32);
                if (r >> 12) & 1 == 0 { v } else { -v }
            } else {
                pick(&mut s)
            }
        });
        let r = lanes(l.atan2(f32x4(y[0], y[1], y[2], y[3]), f32x4(x[0], x[1], x[2], x[3])));
        for j in 0..4 {
            let want = std::hint::black_box(y[j]).atan2(std::hint::black_box(x[j]));
            check(&mut n, [y[j].to_bits(), x[j].to_bits()], r[j], want);
        }
    }
    n
}
