//! VP8 intra frames for still WebP images (RFC 6386).
mod color;
mod decode;
mod encode;
mod entropy;
mod filter;
mod predict;
mod tables;

use crate::filled;
pub(crate) use decode::decode;
pub use encode::encode_lossy_rgba8;

type Block = [i32; 16];
// Quantized coefficients. The largest is 16320 / 8, in Y2.
type Levels = [i16; 16];
type Quant = [[i32; 2]; 3];

fn quantizer(base: i32, delta: [i32; 5]) -> Quant {
    let dc = |d: i32| tables::DC[(base + d).clamp(0, 127) as usize];
    let ac = |d: i32| tables::AC[(base + d).clamp(0, 127) as usize];
    [
        [dc(delta[0]), ac(0)],
        [2 * dc(delta[1]), (ac(delta[2]) * 155 / 100).max(8)],
        [dc(delta[3]).min(132), ac(delta[4])],
    ]
}

fn clip(x: i32) -> u8 {
    x.clamp(0, 255) as u8
}

// All planes include padding through the last complete macroblock. The encoder
// reconstructs the blocks touching the borders needed by later predictions.
struct Plane {
    data: Vec<u8>,
    stride: usize,
}

impl Plane {
    fn new(w: usize, h: usize) -> Option<Self> {
        Some(Self { data: filled(w.checked_mul(h)?, 0)?, stride: w })
    }

    fn sample(&self, x: usize, y: usize) -> i32 {
        self.data[y * self.stride + x].into()
    }

    fn add_dc(&mut self, x: usize, y: usize, dc: i32) {
        let delta = (dc + 4) >> 3;
        for j in 0..4 {
            let start = (y + j) * self.stride + x;
            let dst = self.data[start..].first_chunk_mut::<4>().unwrap();
            for v in dst {
                *v = clip(i32::from(*v) + delta);
            }
        }
    }

    fn add_ac(&mut self, x: usize, y: usize, coeff: Block) {
        let residual = inverse(coeff, false);
        for (j, row) in residual.as_chunks::<4>().0.iter().enumerate() {
            let start = (y + j) * self.stride + x;
            let dst = self.data[start..].first_chunk_mut::<4>().unwrap();
            for i in 0..4 {
                dst[i] = clip(i32::from(dst[i]) + row[i]);
            }
        }
    }
}

fn planes(cols: usize, rows: usize) -> Option<[Plane; 3]> {
    let new = |n| Plane::new(cols * n, rows * n);
    Some([new(16)?, new(8)?, new(8)?])
}

#[derive(Default, Clone, Copy)]
struct Context {
    modes: [usize; 4],
    // One Y2, four Y and two each for U and V along a macroblock edge.
    nonzero: [u8; 9],
}

#[inline(always)]
fn transpose4x4(m: [[i32; 4]; 4]) -> [[i32; 4]; 4] {
    [
        [m[0][0], m[1][0], m[2][0], m[3][0]],
        [m[0][1], m[1][1], m[2][1], m[3][1]],
        [m[0][2], m[1][2], m[2][2], m[3][2]],
        [m[0][3], m[1][3], m[2][3], m[3][3]],
    ]
}

fn walsh([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    [a + b + c + d, a + b - c - d, a - b - c + d, a - b + c - d]
}

fn inverse_walsh(mut coeff: Block) -> Block {
    for _ in 0..2 {
        let mut next = [0; 16];
        for i in 0..4 {
            let line = std::array::from_fn(|j| coeff[i + 4 * j]);
            next[4 * i..4 * i + 4].copy_from_slice(&walsh(line));
        }
        coeff = next;
    }
    coeff.map(|n| (n + 3) >> 3)
}

// The inverse transform goes down columns first. Each pass also transposes.
// Widen the fixed-point products for the largest legal coefficient magnitudes.
fn inverse(mut coeff: Block, y2: bool) -> Block {
    if y2 {
        return inverse_walsh(coeff);
    }
    for _ in 0..2 {
        let mut next = [0; 16];
        for i in 0..4 {
            let [a, b, c, d] = std::array::from_fn(|j| coeff[i + 4 * j]);
            let sin = |n: i32| ((i64::from(n) * 35468) >> 16) as i32;
            let cos = |n: i32| n + ((i64::from(n) * 20091) >> 16) as i32;
            let p = cos(b) + sin(d);
            let q = sin(b) - cos(d);
            next[4 * i..4 * i + 4].copy_from_slice(&[a + c + p, a - c + q, a - c - q, a + c - p]);
        }
        coeff = next;
    }
    coeff.map(|n| (n + 4) >> 3)
}
