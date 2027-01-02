//! Wind barbs as a custom layer, without dependencies. The core tests call `build` directly. As a module of its own:
//! `rustc --edition 2024 -O -C panic=abort --crate-type cdylib --target wasm32-unknown-unknown wind-barbs.rs`.
//! `wind-barbs.ts` is the same layer in TypeScript. See `crates/core/src/custom_layer.rs` for the formats.

const STAFF: f64 = 26.;
const FULL: f64 = 11.;
const STEP: f64 = 4.;

/// The declared paint properties are the direction the wind comes from (degrees), its speed (knots), the width of the
/// strokes (CSS pixels) and the color.
pub fn build(input: &[u8]) -> Vec<u8> {
    let word = |i: usize| -> [u8; 4] { input[4 * i..4 * i + 4].try_into().unwrap() };
    let number = |i: usize| f64::from(f32::from_le_bytes(word(i)));
    let points = u32::from_le_bytes(word(1)) as usize;
    let column = |k: usize, i: usize| 4 + 2 * points + k * points + i;
    let mut out = vec![0; 8];
    for i in 0..points {
        let anchor = [number(4 + 2 * i), number(5 + 2 * i)];
        let (sin, cos) = number(column(0, i)).to_radians().sin_cos();
        let half = number(column(2, i)) / 2.;
        let mut shape = |corners: [[f64; 2]; 4]| {
            anchor.iter().for_each(|v| out.extend((*v as f32).to_le_bytes()));
            for [x, y] in corners {
                // 1/256 pixel hides the last bits in which sines differ between platforms.
                for v in [x * cos - y * sin, x * sin + y * cos] {
                    out.extend((((v * 256. + 0.5).floor() / 256.) as f32).to_le_bytes());
                }
            }
            out.extend(word(column(3, i)));
            out.extend(1u32.to_le_bytes());
        };
        let mut left = (number(column(1, i)) / 5. + 0.5).floor() as i64;
        if left <= 0 {
            shape([[-2.5, -2.5], [2.5, -2.5], [2.5, 2.5], [-2.5, 2.5]]);
            continue;
        }
        shape([[-half, -STAFF], [half, -STAFF], [half, 0.], [-half, 0.]]);
        // From the tip: 50 knots a pennant, 10 a full barb, 5 a half one, which never sits at the tip.
        let mut y = -STAFF;
        while left >= 10 {
            shape([[0., y], [FULL, y], [0., y + 1.5 * STEP], [0., y + 1.5 * STEP]]);
            y += 2. * STEP;
            left -= 10;
        }
        while left >= 2 {
            shape([[0., y], [FULL, y - STEP], [FULL, y - STEP + 2. * half], [0., y + 2. * half]]);
            y += STEP;
            left -= 2;
        }
        if left == 1 {
            let y = if y == -STAFF { y + STEP } else { y };
            shape([[0., y], [FULL / 2., y - STEP / 2.], [FULL / 2., y - STEP / 2. + 2. * half], [0., y + 2. * half]]);
        }
    }
    let shapes = (out.len() as u32 - 8) / 48;
    out[..4].copy_from_slice(&1u32.to_le_bytes());
    out[4..8].copy_from_slice(&shapes.to_le_bytes());
    out
}

#[cfg(target_arch = "wasm32")]
mod module {
    /// Room for an input, which `layer_build` takes over.
    #[unsafe(no_mangle)]
    extern "C" fn layer_alloc(len: usize) -> *mut u8 {
        Box::into_raw(vec![0u8; len].into_boxed_slice()).cast()
    }

    /// Where the length (u32) and the bytes of the output are. Free them with `layer_free`.
    #[unsafe(no_mangle)]
    extern "C" fn layer_build(ptr: *mut u8, len: usize) -> *mut u8 {
        // SAFETY: the host passes what `layer_alloc` returned for the same length.
        let input = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) };
        let built = super::build(&input);
        let mut out = (built.len() as u32).to_le_bytes().to_vec();
        out.extend(built);
        Box::into_raw(out.into_boxed_slice()).cast()
    }

    #[unsafe(no_mangle)]
    extern "C" fn layer_free(ptr: *mut u8, len: usize) {
        // SAFETY: the host passes the pointer of `layer_build` and the length with its prefix.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
    }
}
