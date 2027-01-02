//! Lay a picture of the map on the ground that a perspective camera shows.
//!
//! The triangles of the ground only leave their depth. Every pixel then looks up the map once, however many triangles
//! cover it, and these are so small that the work of each would count.
use super::{Camera, Drape, Map, Pixel, Strip, sample};
use crate::render::raster::for_each_run_in;

/// Pixels at a time.
const RUN: usize = 64;

/// The ground as far as it has been drawn.
pub(super) struct Ground {
    strip: Strip,
    /// The inverse of the distance from the camera, which is 1 in the center of the view. Zero without ground.
    near: Vec<f32>,
    /// The light times that, if it counts.
    light: Vec<f32>,
}

impl Ground {
    pub(super) fn new(strip: Strip, lit: bool) -> Self {
        let n = strip.len();
        Self { strip, near: vec![0.; n], light: vec![0.; if lit { n } else { 0 }] }
    }

    /// A triangle of `Camera::ground_vertices`.
    pub(super) fn add(&mut self, tri: [[u32; 4]; 3]) {
        let v = tri.map(|v| v.map(|bits| f64::from(f32::from_bits(bits))));
        let p = v.map(|[x, y, ..]| [x, y]);
        let [ax, ay] = [p[1][0] - p[0][0], p[1][1] - p[0][1]];
        let [bx, by] = [p[2][0] - p[0][0], p[2][1] - p[0][1]];
        let area = ax * by - ay * bx;
        // Both are linear on the screen.
        let along = |values: [f64; 3]| {
            let (a, b) = (values[1] - values[0], values[2] - values[0]);
            [values[0], (a * by - b * ay) / area, (b * ax - a * bx) / area]
        };
        let near = v.map(|[_, _, z, _]| (1. - z) / Camera::NEAR);
        let [n0, nx, ny] = along(near);
        let lit = !self.light.is_empty();
        let [l0, lx, ly] = if lit { along([0, 1, 2].map(|i| v[i][3] * near[i])) } else { [0.; 3] };
        let strip = self.strip;
        for_each_run_in(strip.clip(), p, |y, x0, x1| {
            let row = strip.start(y) + x0..strip.start(y) + x1;
            let (dx, dy) = (x0 as f64 + 0.5 - p[0][0], y as f64 + 0.5 - p[0][1]);
            let (n, step) = ((n0 + nx * dx + ny * dy) as f32, nx as f32);
            if !lit {
                for (i, near) in self.near[row].iter_mut().enumerate() {
                    *near = near.max(n + step * i as f32);
                }
                return;
            }
            let (l, turn) = ((l0 + lx * dx + ly * dy) as f32, lx as f32);
            for (i, (near, light)) in self.near[row.clone()].iter_mut().zip(&mut self.light[row]).enumerate() {
                let n = n + step * i as f32;
                if n > *near {
                    (*near, *light) = (n, l + turn * i as f32);
                }
            }
        });
    }

    /// Put the picture on it, with `bare` where that does not reach, and return the depth of the ground. `strength`
    /// is that of the light.
    pub(super) fn paint(
        mut self,
        drape: Drape,
        [w, h]: [usize; 2],
        map: Map,
        bare: Pixel,
        strength: f64,
        output: &mut [Pixel],
    ) -> Vec<f32> {
        let center = [w as f64 * 0.5, h as f64 * 0.5];
        let mut at = [[0f32; RUN]; 2];
        for y in self.strip.top..self.strip.bottom {
            let row = drape.row(center, y as f64 + 0.5);
            for x in (0..w).step_by(RUN) {
                let n = RUN.min(w - x);
                let run = self.strip.start(y) + x..self.strip.start(y) + x + n;
                let near = &mut self.near[run.clone()];
                if near.iter().all(|n| *n <= 0.) {
                    near.fill(f32::INFINITY);
                    continue;
                }
                row.places(x, near, &mut at);
                let out = &mut output[run.clone()];
                for (i, out) in out.iter_mut().enumerate() {
                    if near[i] > 0. {
                        *out = look_up(map, [at[0][i], at[1][i]]).unwrap_or(bare);
                    }
                }
                if !self.light.is_empty() {
                    for ((out, near), light) in out.iter_mut().zip(&*near).zip(&self.light[run]) {
                        if *near > 0. {
                            let scale = 1. + (light / near - 1.) * strength as f32;
                            for c in &mut out[..3] {
                                *c = (f32::from(*c) * scale + 0.5) as u8;
                            }
                        }
                    }
                }
                for near in near {
                    *near = if *near > 0. { 1. - *near * Camera::NEAR as f32 } else { f32::INFINITY };
                }
            }
        }
        self.near
    }
}

/// `None` outside the picture.
#[inline]
fn look_up(map: Map, [x, y]: [f32; 2]) -> Option<Pixel> {
    let [w, h] = map.size;
    // Also without a place.
    if !(x >= 0. && y >= 0. && x < w as f32 && y < h as f32) {
        return None;
    }
    let (left, top) = ((x - 0.5).max(0.), (y - 0.5).max(0.));
    let (i, j) = (left as usize, top as usize);
    if i + 1 >= w || j + 1 >= h {
        return Some(sample(map, [x, y].map(f64::from)));
    }
    let (upper, lower) = (&map.row(j)[i..][..2], &map.row(j + 1)[i..][..2]);
    let [a, b, c, d] = [upper[0], upper[1], lower[0], lower[1]];
    // Most of a map has one color.
    if a == b && c == d && a == c {
        return Some(a);
    }
    if [a, b, c, d].iter().any(|p| p[3] < 255) {
        return Some(sample(map, [x, y].map(f64::from)));
    }
    let (u, v) = (left - i as f32, top - j as f32);
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let channel = |k: usize| {
        let [a, b, c, d] = [a, b, c, d].map(|p| f32::from(p[k]));
        (mix(mix(a, b, u), mix(c, d, u), v) + 0.5) as u8
    };
    Some([channel(0), channel(1), channel(2), 255])
}

/// Where the pixels of a row look up the picture.
pub(in crate::gpu) struct Row {
    /// The middle of the view.
    pub(in crate::gpu) middle: f64,
    /// The point of the picture with the center of the view.
    pub(in crate::gpu) center: [f64; 2],
    /// The divisor, from 1 and `near`.
    pub(in crate::gpu) below: [f64; 2],
    /// What it divides for y.
    pub(in crate::gpu) above: [f64; 2],
}

impl Row {
    fn places(&self, x: usize, near: &[f32], at: &mut [[f32; RUN]; 2]) {
        let [b0, b1] = self.below.map(|v| v as f32);
        let [a0, a1] = self.above.map(|v| v as f32);
        let [cx, cy] = self.center.map(|v| v as f32);
        let first = (x as f64 + 0.5 - self.middle) as f32;
        let [xs, ys] = at;
        for (i, ((near, x), y)) in near.iter().zip(xs).zip(ys).enumerate() {
            let below = b0 + b1 * near;
            let part = if below > 0. { 1. / below } else { f32::NAN };
            *x = cx + (first + i as f32) * part;
            *y = cy + (a0 + a1 * near) * part;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile::Transform;

    #[test]
    fn rows_agree_with_single_points() {
        let t = Transform::new([10., 45.], 12., 20., 300., 200., 2.);
        for pitch in [0., 35., 60.] {
            let drape = Camera::new(&t, pitch, None, false).drape();
            let center = [300., 200.];
            for drape in [drape, drape.of_tilted([5., 60., 8., 90.])] {
                let mut found = 0;
                for y in (0..400).step_by(37) {
                    let near: Vec<f32> = (0..RUN).map(|i| 0.2 + i as f32 * 0.03).collect();
                    let mut at = [[0.; RUN]; 2];
                    let row = drape.row(center, y as f64 + 0.5);
                    row.places(250, &near, &mut at);
                    for (i, near) in near.iter().enumerate() {
                        let screen = [250.5 + i as f64, y as f64 + 0.5];
                        let depth = 1. - f64::from(*near) * Camera::NEAR;
                        let Some(p) = drape.map_point(center, screen, depth) else { continue };
                        found += 1;
                        assert!((0..2).all(|k| (f64::from(at[k][i]) - p[k]).abs() < 2e-3), "{pitch} {y} {near} {p:?}");
                    }
                }
                assert!(found > 100, "{pitch} {found}");
            }
        }
    }
}
