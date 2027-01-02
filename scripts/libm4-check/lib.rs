//! Lane-by-lane comparison of `libm4` with std's `f32::atan`, `sin` and `cos`
//! (compiler_builtins' libm on wasm32). Each export returns the number of mismatching results;
//! `first(i)` holds the first mismatch: argument bits, tag, result, expected.

#[path = "../../crates/core/src/render/simd/lanes.rs"]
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
