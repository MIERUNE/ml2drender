//! Lights that add up where they overlap, as a layer that writes its own pixels on the CPU. Geometry cannot express this:
//! the result depends on the color below. `PLAIN` is the definition, one pixel at a time. `TUNED` gives the same bytes.
//!
//! The declared paint properties are the radius (CSS pixels) and the color.

use ml2d_render::{Canvas, CustomPainter, CustomPoints};

pub const PLAIN: Glow = Glow { tuned: false };
pub const TUNED: Glow = Glow { tuned: true };

pub struct Glow {
    tuned: bool,
}

/// The light at a squared distance in units of the squared radius, 0..=256.
#[inline(always)]
fn light(squared: f32) -> u32 {
    let fall = (1. - squared).max(0.);
    (fall * fall * 256.) as u32
}

#[inline(always)]
fn add(px: &mut [u8; 4], color: [u8; 4], light: u32) {
    for (out, c) in px.iter_mut().zip(color) {
        *out = (u32::from(*out) + ((u32::from(c) * light) >> 8)).min(255) as u8;
    }
}

impl CustomPainter for Glow {
    fn paint(&self, canvas: &mut Canvas, tiles: &[CustomPoints]) {
        let ratio = canvas.pixel_ratio();
        for tile in tiles {
            for ((&[x, y], &radius), &[r, g, b, a]) in tile.places.iter().zip(tile.numbers(0)).zip(tile.colors(1)) {
                let radius = f64::from(radius) * ratio;
                if radius > 0. {
                    let premultiplied = |c: u8| (u32::from(c) * u32::from(a) / 255) as u8;
                    let color = [premultiplied(r), premultiplied(g), premultiplied(b), a];
                    let paint = if self.tuned { tuned } else { plain };
                    paint(canvas, [x, y], radius, color);
                }
            }
        }
    }

    fn skips_hidden(&self) -> bool {
        self.tuned
    }
}

fn plain(canvas: &mut Canvas, [cx, cy]: [f64; 2], radius: f64, color: [u8; 4]) {
    let [left, top, _, bottom] = canvas.clip();
    let scale = (1. / (radius * radius)) as f32;
    for y in top..bottom {
        let dy = (y as f64 + 0.5 - cy) as f32;
        for (i, px) in canvas.row(y).iter_mut().enumerate() {
            let dx = ((left + i) as f64 + 0.5 - cx) as f32;
            add(px, color, light((dx * dx + dy * dy) * scale));
        }
    }
}

/// Only the chord of each row, only where it shows, in steps that compilers turn into SIMD.
fn tuned(canvas: &mut Canvas, [cx, cy]: [f64; 2], radius: f64, color: [u8; 4]) {
    let [left, top, right, bottom] = canvas.clip();
    let scale = (1. / (radius * radius)) as f32;
    let limit = |v: f64, low: usize, high: usize| v.clamp(low as f64, high as f64) as usize;
    let rows = limit((cy - radius).floor(), top, bottom)..limit((cy + radius).ceil(), top, bottom);
    let mut runs = Vec::new();
    for y in rows {
        let dy = (y as f64 + 0.5 - cy) as f32;
        let half = (radius * radius - f64::from(dy) * f64::from(dy)).max(0.).sqrt() + 1.;
        runs.clear();
        let chord = limit((cx - half).floor(), left, right)..limit((cx + half).ceil(), left, right);
        canvas.visible_runs(y, chord, |run| runs.push(run));
        let row = canvas.row(y);
        for run in &runs {
            let start = run.start;
            let (blocks, rest) = row[start - left..run.end - left].as_chunks_mut::<8>();
            let done = start + 8 * blocks.len();
            for (i, block) in blocks.iter_mut().enumerate() {
                let light: [u32; 8] = std::array::from_fn(|k| {
                    let dx = ((start + 8 * i + k) as f64 + 0.5 - cx) as f32;
                    light((dx * dx + dy * dy) * scale)
                });
                for (px, light) in block.iter_mut().zip(light) {
                    add(px, color, light);
                }
            }
            for (i, px) in rest.iter_mut().enumerate() {
                let dx = ((done + i) as f64 + 0.5 - cx) as f32;
                add(px, color, light((dx * dx + dy * dy) * scale));
            }
        }
    }
}
