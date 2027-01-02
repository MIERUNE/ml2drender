//! Roofs and walls viewed in perspective, with the same tilt as the ground.
//! Which surface hides which depends on the camera, so this needs a depth buffer. It is allocated on
//! the first such layer of a frame and shared by the later ones, as in GL JS.
use super::{
    Ctx, Layer, LightParams, RadialFootprint, Raised, RoofFrame, RoofShape, Target, TileFeatures, eval_pitched_roof,
    meters_per_pixel, raster,
};
use crate::expression::style::Paint;
use crate::projection::Tilt;
use crate::render::fill::{Building, Buildings, Footprint, on_boundary};
use crate::render::light::{Occlusion, wall_gradient};
use crate::render::roof::{Space, crossings, mix, side};
use crate::render::{EXTENT, RenderTile, dummy_tile};

use super::field::{Field, FlatRoofShadow, Grid, StripCache};

type Point = [f64; 2];

/// How far the ground hidden by surfaces up to `height_px` lies outside of `clip` on each side.
pub(super) fn hidden_margin(ctx: &Ctx, clip: [usize; 4], height_px: f64) -> [usize; 4] {
    let t = ctx.transform;
    let focal = 1.5 * t.viewport_height_px();
    let nearest = ((focal - height_px) / focal).clamp(0., 1.);
    let center = t.pixel_size().map(|v| v as f64 * 0.5);
    let gap = |edge: usize, k: usize| (center[k] - edge as f64) * (1. - nearest);
    [gap(clip[0], 0).min(0.), gap(clip[1], 1).min(0.), gap(clip[2], 0).max(0.), gap(clip[3], 1).max(0.)]
        .map(|v| v.abs().ceil() as usize)
}

/// A camera that is tilted around the center of the view. Places on the ground are those of the level map, in
/// output pixels, and so are heights.
pub(super) struct BuildingCamera {
    pitch: Tilt,
    /// The sine and cosine of the roll.
    roll: [f64; 2],
    center: Point,
    /// The distance from the center of the view.
    focal: f64,
    near: f64,
    /// The steepness at the end of the map.
    pub(super) end: f64,
}

impl BuildingCamera {
    pub(super) fn new(level: &crate::tile::Transform, [sin, cos]: [f64; 2], roll_deg: f64) -> Self {
        let height = level.viewport_height_px();
        let center = level.pixel_size().map(|v| v as f64 * 0.5);
        let roll = roll_deg.to_radians().sin_cos().into();
        let focal = 1.5 * height;
        let altitude = crate::projection::altitude(
            cos,
            focal / level.pixel_ratio,
            level.world_size,
            level.center[1] / level.world_size,
        );
        let end = crate::projection::map_end([sin, cos], altitude);
        Self { pitch: Tilt { sin, cos }, roll, center, focal, near: height / 50., end }
    }

    /// A position on the screen from its middle, to the right of the camera and towards its feet.
    fn aside(&self, [x, y]: Point) -> Point {
        let ([sin, cos], [x, y]) = (self.roll, [x - self.center[0], y - self.center[1]]);
        [x * cos - y * sin, x * sin + y * cos]
    }

    /// The inverse of `aside`, still from the middle of the screen.
    fn on_screen(&self, [x, y]: Point) -> Point {
        let [sin, cos] = self.roll;
        [x * cos + y * sin, y * cos - x * sin]
    }

    fn around_middle(&self, p: Point) -> Point {
        let [x, y] = self.on_screen(p);
        [x + self.center[0], y + self.center[1]]
    }

    /// The place on the ground below the camera.
    fn foot(&self) -> Point {
        self.around_middle([0., self.focal * self.pitch.sin])
    }

    /// To the right and down from the middle of the output, and away from the camera.
    fn turn(&self, p: Point, z: f64) -> [f64; 3] {
        let [x, y] = self.aside(p);
        let [y, w] = self.pitch.turn(y, z, self.focal);
        let [x, y] = self.on_screen([x, y]);
        [x, y, w]
    }

    /// The place at a distance `w` that shows at an output position, and its height.
    pub(super) fn place(&self, p: Point, w: f64) -> (Point, f64) {
        let ([x, y], z) = (self.aside(p).map(|v| v * w / self.focal), self.focal - w);
        (self.around_middle([x, y * self.pitch.cos + z * self.pitch.sin]), z * self.pitch.cos - y * self.pitch.sin)
    }

    /// The place on the ground that shows at an output position, and how far the next pixel is from there.
    pub(super) fn ground(&self, p: Point) -> (Point, f64) {
        let [x, y] = self.aside(p);
        let s = self.focal * self.pitch.cos / (self.focal * self.pitch.cos + y * self.pitch.sin);
        (self.around_middle([x * s, y * s / self.pitch.cos]), s)
    }

    /// How steeply the camera looks down at an output position, as for `map_end`.
    fn steepness(&self, p: Point) -> f64 {
        self.pitch.cos + self.aside(p)[1] * self.pitch.sin / self.focal
    }

    /// Whether an output position is below the end of the map.
    pub(super) fn sees_ground(&self, p: Point) -> bool {
        self.steepness(p) > self.end
    }

    /// Whether each row of the output shows a row of the ground.
    pub(super) fn keeps_rows(&self) -> bool {
        self.roll == [0., 1.]
    }

    /// The ground below all that can show in a part of the output, up to `height` in output pixels.
    pub(super) fn receivers(&self, [x0, y0, x1, y1]: [usize; 4], height: f64) -> Vec<Point> {
        let [left, top, right, bottom] = [x0, y0, x1, y1].map(|v| v as f64);
        let corners = [[left, top], [right, top], [right, bottom], [left, bottom]];
        let Tilt { sin, cos } = self.pitch;
        // How far a line of sight is from the camera where it comes down to the height, as a share of its way to the
        // ground. Heights on the sphere and on the map differ by a thousandth.
        let above = (1. - 1.01 * height / (self.focal * cos)).max(0.);
        // Above the end of the map, a line of sight can still meet high buildings before it.
        let seen = crate::projection::below_horizon(corners, self.end, |p| self.steepness(p));
        let below = corners.into_iter().chain(seen).flat_map(|p| {
            let [x, y] = self.aside(p);
            // The way on the ground from below the camera, times the steepness.
            let ahead = [x * cos, (y * cos - self.focal * sin) * cos];
            let far = self.steepness(p).max(self.end).recip();
            [far, far * above].map(|k| self.around_middle([ahead[0] * k, self.focal * sin + ahead[1] * k]))
        });
        crate::projection::hull(below.collect())
    }

    /// Whether a part of the output can show what stands from `low` to `high` on a footprint.
    fn shows(&self, footprint: &[Point], [low, high]: [f64; 2], [x0, y0, x1, y1]: [usize; 4]) -> bool {
        let [left, right] = [x0, x1].map(|v| v as f64 - self.center[0]);
        let [top, bottom] = [y0, y1].map(|v| v as f64 - self.center[1]);
        let mut beyond = [true; 5];
        for &p in footprint {
            for z in [low, high] {
                let [x, y, w] = self.turn(p, z);
                let (x, y) = (x * self.focal, y * self.focal);
                let outside = [x < left * w, x > right * w, y < top * w, y > bottom * w, w < self.near];
                beyond = std::array::from_fn(|i| beyond[i] && outside[i]);
            }
        }
        beyond == [false; 5]
    }

    /// A convex polygon in the output. Its corners come with a height instead of a distance.
    fn polygon(&self, corners: &[Corner], emit: &mut impl FnMut(&[Corner])) {
        let mut out = [[0.; 4]; 6];
        let mut n = 0;
        let turned = |&[x, y, z, v]: &Corner| {
            let [x, y, w] = self.turn([x, y], z);
            [x, y, w, v]
        };
        let Some(last) = corners.last() else { return };
        let mut a = turned(last);
        for b in corners.iter().map(turned) {
            // Cut it where it reaches the camera.
            if (a[2] < self.near) != (b[2] < self.near) {
                let t = (self.near - a[2]) / (b[2] - a[2]);
                out[n] = std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t);
                n += 1;
            }
            if b[2] >= self.near {
                out[n] = b;
                n += 1;
            }
            a = b;
        }
        if n < 3 {
            return;
        }
        for c in &mut out[..n] {
            let [x, y, w, v] = *c;
            let s = self.focal / w;
            *c = [x * s + self.center[0], y * s + self.center[1], 1. / w, v / w];
        }
        emit(&out[..n]);
    }
}

#[cfg(test)]
impl BuildingCamera {
    pub(super) fn check(&self) {
        let near = |a: Point, b: Point| assert!((0..2).all(|k| (a[k] - b[k]).abs() < 1e-6), "{a:?} {b:?}");
        for (p, z) in [([10., 20.], 0.), ([200., 290.], 35.), (self.center, 0.), ([440., 5.], 120.)] {
            let [x, y, w] = self.turn(p, z);
            let shown = [x, y].map(|v| v * self.focal / w);
            let shown = [0, 1].map(|k| shown[k] + self.center[k]);
            let (q, height) = self.place(shown, w);
            near(p, q);
            near([z, 0.], [height, 0.]);
            if z == 0. {
                let (q, step) = self.ground(shown);
                near(p, q);
                near([p[0] + step, p[1]], self.ground([shown[0] + 1., shown[1]]).0);
            }
        }
        // Nothing is as close to the camera as the camera.
        near(self.place([3., 4.], 0.).0, self.foot());
    }
}

fn depth_range(corners: &[Corner]) -> [f64; 2] {
    corners.iter().fold([f64::INFINITY, 0.], |[lo, hi], c| [lo.min(c[2]), hi.max(c[2])])
}

/// The triangles of a convex polygon.
fn fan(corners: &[Corner]) -> impl Iterator<Item = [Corner; 3]> + '_ {
    corners[1..].array_windows().map(|&[a, b]| [corners[0], a, b])
}

/// A raised roof above output pixels.
pub(super) struct Roof {
    pub(super) shape: RoofShape,
    pub(super) frame: RoofFrame,
    pub(super) radial: Option<RadialFootprint>,
    pub(super) eaves: f32,
    pub(super) rise: f32,
    pub(super) m_per_px: f64,
}

use crate::render::roof::STRIPS;

/// Zero where `a * x + b * y + c` is.
type Line = [f64; 3];

/// The lines along which a roof bends, apart from radial faces.
pub(super) enum Creases {
    /// Each bends the whole roof, or is a strip of a curve.
    Across(Vec<Line>),
    /// The long center line, which has a positive and a negative side. On each of these, a hip separates each
    /// end, where it is positive, from the slope between them. The breaks of a mansard are per side and per end.
    Hips { middle: Line, hips: [[Line; 2]; 2], breaks: Option<[[Line; 2]; 2]> },
    /// Two diagonals. They are equal in sign on the faces along the first axis, and the second is positive on the
    /// face in the positive direction. The strips of a dome are per axis and direction.
    Faces { diagonals: [Line; 2], strips: [[Vec<Line>; 2]; 2] },
}

impl Creases {
    /// The side of a hipped roof at `p`, and the end if that is where it slopes to.
    fn slope(middle: Line, hips: &[[Line; 2]; 2], p: Point) -> (usize, Option<usize>) {
        let at = usize::from(side(middle, p) > 0.);
        (at, (0..2).find(|&end| side(hips[at][end], p) > 0.))
    }

    /// The axis and the direction of the face at `p`, as in `strips`.
    fn face(diagonals: &[Line; 2], p: Point) -> (usize, usize) {
        let [a, b] = diagonals.map(|line| side(line, p) > 0.);
        (usize::from(a != b), usize::from(b))
    }

    pub(super) fn split(&self, polygon: &[Point], emit: &mut impl FnMut(&[Point])) {
        let (middle, hips, breaks) = match self {
            Self::Across(lines) => return Space::Screen.split(polygon, lines, emit),
            Self::Faces { diagonals, strips } => {
                return Space::Screen.split(polygon, diagonals, &mut |part| {
                    let (axis, toward) = Self::face(diagonals, centroid(part));
                    Space::Screen.split(part, &strips[axis][toward], emit);
                });
            }
            Self::Hips { middle, hips, breaks } => (*middle, hips, breaks),
        };
        // Endless hips would also cut the slopes beyond the end of the ridge, where nothing bends.
        Space::Screen.split(polygon, &[middle], &mut |half| {
            let (at, _) = Self::slope(middle, hips, centroid(half));
            Space::Screen.split(
                half,
                &hips[at],
                &mut |part| match (breaks, Self::slope(middle, hips, centroid(part))) {
                    (None, _) => emit(part),
                    (Some([_, ends]), (_, Some(end))) => Space::Screen.split(part, &[ends[end]], emit),
                    (Some([sides, _]), (at, None)) => Space::Screen.split(part, &[sides[at]], emit),
                },
            );
        });
    }

    /// Where a wall from `a` to `b` crosses a bend, in any order.
    pub(super) fn cuts(&self, a: Point, b: Point) -> Vec<f64> {
        let (middle, hips, breaks) = match self {
            Self::Across(lines) => return crossings(a, b, lines),
            Self::Faces { diagonals, strips } => {
                let mut cuts = crossings(a, b, diagonals);
                for (axis, toward) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let here = |&t: &f64| Self::face(diagonals, mix(a, b, t)) == (axis, toward);
                    cuts.extend(crossings(a, b, &strips[axis][toward]).into_iter().filter(here));
                }
                return cuts;
            }
            Self::Hips { middle, hips, breaks } => (*middle, hips, breaks),
        };
        let slope = |t: f64| Self::slope(middle, hips, mix(a, b, t));
        let mut cuts = crossings(a, b, &[middle]);
        for k in 0..2 {
            cuts.extend(crossings(a, b, &hips[k]).into_iter().filter(|&t| slope(t).0 == k));
            if let Some([sides, ends]) = breaks {
                cuts.extend(crossings(a, b, &[sides[k]]).into_iter().filter(|&t| slope(t) == (k, None)));
                cuts.extend(crossings(a, b, &[ends[k]]).into_iter().filter(|&t| slope(t).1 == Some(k)));
            }
        }
        cuts
    }
}

fn centroid(part: &[Point]) -> Point {
    [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / part.len() as f64)
}

impl Roof {
    pub(super) fn curved(&self) -> bool {
        matches!(self.shape, RoofShape::Round | RoofShape::Dome)
    }

    pub(super) fn at(&self, p: Point) -> (f32, [f32; 3]) {
        eval_pitched_roof(self.shape, self.frame, self.radial.as_ref(), p, self.eaves, self.rise, self.m_per_px)
    }

    /// Where the roof bends, apart from radial faces. Curves are cut into strips.
    pub(super) fn creases(&self) -> Creases {
        let RoofFrame { center, u, v, half_u, half_v } = self.frame;
        // Zero where `a * du + b * dv + c` is, in pixels from the center along the two axes.
        let line = |a: f64, b: f64, c: f64| {
            let [x, y] = [0, 1].map(|k| a * u[k] + b * v[k]);
            [x, y, c - x * center[0] - y * center[1]]
        };
        let bend = |i: usize| (std::f64::consts::FRAC_PI_2 * i as f64 / STRIPS as f64).sin();
        let mut out = Vec::new();
        match self.shape {
            RoofShape::Flat | RoofShape::Skillion => {}
            RoofShape::Gabled => out.push(line(1., 0., 0.)),
            RoofShape::Gambrel => {
                out.extend([-1., 0., 1.].map(|k| line(1., 0., k * RoofShape::PITCH_BREAK * half_u)));
            }
            RoofShape::Saltbox => out.push(line(1., 0., -RoofShape::SALTBOX_RIDGE * half_u)),
            RoofShape::Round => {
                out.push(line(1., 0., 0.));
                out.extend((1..STRIPS).flat_map(|i| [-1., 1.].map(|s| line(1., 0., s * bend(i) * half_u))));
            }
            RoofShape::Hipped | RoofShape::HalfHipped | RoofShape::Mansard => {
                let along = half_v >= half_u;
                let (ridge, short_h) = ((half_v - half_u).abs(), half_u.min(half_v));
                let lower = if self.shape == RoofShape::HalfHipped { RoofShape::HALF_HIP * short_h } else { 0. };
                let line = |long: f64, short: f64, c| if along { line(short, long, c) } else { line(long, short, c) };
                let signs = [-1., 1.];
                let out = |at: f64| at * RoofShape::PITCH_BREAK * short_h;
                return Creases::Hips {
                    middle: line(0., 1., 0.),
                    hips: signs.map(|at| signs.map(|end| line(end, -at, -ridge - lower))),
                    breaks: (self.shape == RoofShape::Mansard).then(|| {
                        [signs.map(|at| line(0., 1., -out(at))), signs.map(|end| line(1., 0., -end * ridge - out(end)))]
                    }),
                };
            }
            RoofShape::Pyramidal | RoofShape::Dome if self.radial.is_none() => {
                let strips = |a: f64, b: f64, half: f64| {
                    let count = if self.shape == RoofShape::Dome { STRIPS } else { 1 };
                    [-1., 1.].map(|s| (1..count).map(|i| line(a, b, -s * bend(i) * half)).collect())
                };
                return Creases::Faces {
                    diagonals: [-1., 1.].map(|s| line(1. / half_u, s / half_v, 0.)),
                    strips: [strips(1., 0., half_u), strips(0., 1., half_v)],
                };
            }
            RoofShape::Pyramidal | RoofShape::Dome => {}
        }
        Creases::Across(out)
    }

    /// Cut a triangle of the footprint into convex parts that are flat, or nearly flat on a curve.
    pub(super) fn facets(&self, triangle: [Point; 3], creases: &Creases, emit: &mut impl FnMut(&[Point])) {
        let Some(radial) = &self.radial else { return creases.split(&triangle, emit) };
        radial.facets(triangle, self.shape, emit);
    }
}

#[test]
fn a_transparent_texel_still_claims_its_depth_in_the_layer() {
    let mut target = Target::new(1, 1);
    target.depth = vec![0.];
    let mut canvas = Canvas { alpha: 255, target: &mut target, colors: vec![[0; 4]] };
    canvas.put_rgba(0, 0, 1., || [0; 4]);
    canvas.put_rgba(0, 0, 1., || [255; 4]);
    assert_eq!(canvas.colors[0][3], 0);
    canvas.put_rgba(0, 0, 2., || [255; 4]);
    assert_eq!(canvas.colors[0], [255; 4]);
}

struct Canvas<'a> {
    target: &'a mut Target,
    /// Premultiplied RGBA of the nearest surface. Empty for opaque solid layers.
    colors: Vec<[u8; 4]>,
    /// Mixed solid colors keep the depth winner's opacity in the existing alpha byte.
    alpha: u8,
}

impl Canvas<'_> {
    /// `depth` is one over the distance to the camera.
    #[inline(always)]
    fn put(&mut self, x: usize, y: usize, depth: f32, rgb: impl FnOnce() -> [u8; 3]) {
        let alpha = self.alpha;
        self.put_rgba(x, y, depth, || {
            let [r, g, b] = rgb();
            [r, g, b, alpha]
        });
    }

    #[inline(always)]
    fn put_rgba(&mut self, x: usize, y: usize, depth: f32, shade: impl FnOnce() -> [u8; 4]) {
        let i = y * self.target.w + x;
        let deep = self.target.depth_row(y) + x;
        let nearest = self.target.depth[deep];
        if depth < nearest || !self.target.visible(i) {
            return;
        }
        if self.colors.is_empty() {
            self.target.px[i] = shade();
        } else {
            let [x0, y0, x1, _] = self.target.clip;
            let color = &mut self.colors[(y - y0) * (x1 - x0) + x - x0];
            // Buffered copies of the same wall can have different pattern origins.
            // GL JS stencils the first hit even when its texel is transparent.
            if depth == nearest && *color != [0; 4] {
                return;
            }
            let rgba = shade();
            // Reserve all-zero for untouched pixels. The compositor skips zero alpha.
            *color = if rgba[3] == 0 { [1, 0, 0, 0] } else { rgba };
        }
        self.target.depth[deep] = depth;
    }

    /// `put` for a row of pixels. `depth` and `rgb` get the horizontal center of a pixel, and `rgb` the unrounded
    /// depth too.
    #[inline(always)]
    fn put_row(
        &mut self,
        y: usize,
        [from, to]: [usize; 2],
        depth: impl Fn(f64) -> f64,
        mut rgb: impl FnMut(f64, f64) -> [u8; 3],
    ) {
        if self.target.cull {
            for x in from..to {
                let cx = x as f64 + 0.5;
                let q = depth(cx);
                self.put(x, y, q as f32, || rgb(cx, q));
            }
            return;
        }
        let alpha = self.alpha;
        let row = y * self.target.w;
        let deep = self.target.depth_row(y);
        let depths = &mut self.target.depth[deep + from..deep + to];
        if self.colors.is_empty() {
            let pixels = &mut self.target.px[row + from..row + to];
            for (k, (px, nearest)) in pixels.iter_mut().zip(depths).enumerate() {
                let cx = (from + k) as f64 + 0.5;
                let q = depth(cx);
                if q as f32 >= *nearest {
                    let [r, g, b] = rgb(cx, q);
                    (*px, *nearest) = ([r, g, b, alpha], q as f32);
                }
            }
        } else {
            let [x0, y0, x1, _] = self.target.clip;
            let row = (y - y0) * (x1 - x0);
            let pixels = &mut self.colors[row + from - x0..row + to - x0];
            for (k, (px, nearest)) in pixels.iter_mut().zip(depths).enumerate() {
                let cx = (from + k) as f64 + 0.5;
                let q = depth(cx);
                if q as f32 > *nearest || q as f32 == *nearest && px[3] == 0 {
                    let [r, g, b] = rgb(cx, q);
                    (*px, *nearest) = ([r, g, b, alpha], q as f32);
                }
            }
        }
    }

    /// `put_row` for a plane with one color. Its depth is `start` at pixel 0 and grows by `step` per pixel.
    #[inline(always)]
    fn put_plane(&mut self, y: usize, from: usize, to: usize, [step, start]: [f64; 2], range: [f64; 2], rgb: [u8; 3]) {
        cfg_select! {
            simd => {
                if !self.target.cull && to - from >= 4 {
                    let depth = |x: usize| (step * (x as f64 + 0.5) + start).clamp(range[0], range[1]) as f32;
                    let color = u32::from_le_bytes([rgb[0], rgb[1], rgb[2], self.alpha]);
                    let row = y * self.target.w;
                    let deep = self.target.depth_row(y);
                    let depths = &mut self.target.depth[deep + from..deep + to];
                    let done = if self.colors.is_empty() {
                        let pixels = &mut self.target.px[row + from..row + to];
                        let (px_chunks, _) = pixels.as_chunks_mut::<4>();
                        let (d_chunks, _) = depths.as_chunks_mut::<4>();
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*, u32x4};
                            let cv = u32x4::splat(simd, color);
                            let mut x = from;
                            for (pc, dc) in px_chunks.iter_mut().zip(d_chunks.iter_mut()) {
                                let qv = f32x4::from_slice(
                                    simd,
                                    &[depth(x), depth(x + 1), depth(x + 2), depth(x + 3)],
                                );
                                x += 4;
                                let nearest = f32x4::from_slice(simd, dc);
                                let nearer = qv.simd_ge(nearest);
                                let old = u32x4::from_slice(simd, &pc.map(u32::from_le_bytes));
                                *pc = nearer.select(cv, old).to_array().map(u32::to_le_bytes);
                                *dc = nearer.select(qv, nearest).to_array();
                            }
                        });
                        px_chunks.len() * 4
                    } else {
                        let [x0, y0, x1, _] = self.target.clip;
                        let crow = (y - y0) * (x1 - x0);
                        let pixels = &mut self.colors[crow + from - x0..crow + to - x0];
                        let (px_chunks, _) = pixels.as_chunks_mut::<4>();
                        let (d_chunks, _) = depths.as_chunks_mut::<4>();
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*, u32x4};
                            let cv = u32x4::splat(simd, color);
                            let zero = u32x4::splat(simd, 0);
                            let mut x = from;
                            for (pc, dc) in px_chunks.iter_mut().zip(d_chunks.iter_mut()) {
                                let qv = f32x4::from_slice(
                                    simd,
                                    &[depth(x), depth(x + 1), depth(x + 2), depth(x + 3)],
                                );
                                x += 4;
                                let nearest = f32x4::from_slice(simd, dc);
                                let old = u32x4::from_slice(simd, &pc.map(u32::from_le_bytes));
                                let nearer = qv.simd_gt(nearest) | (qv.simd_eq(nearest) & (old >> 24).simd_eq(zero));
                                *pc = nearer.select(cv, old).to_array().map(u32::to_le_bytes);
                                *dc = nearer.select(qv, nearest).to_array();
                            }
                        });
                        px_chunks.len() * 4
                    };
                    if from + done < to {
                        self.put_row(y, [from + done, to], |cx| (step * cx + start).clamp(range[0], range[1]), |_, _| rgb);
                    }
                    return;
                }
            }
            _ => {}
        }
        self.put_row(y, [from, to], |cx| (step * cx + start).clamp(range[0], range[1]), |_, _| rgb);
    }

    /// `put_row` for a plane with a perspective-correct vertical RGB gradient (`from + delta * v`).
    #[allow(clippy::too_many_arguments)]
    fn put_gradient_plane(
        &mut self,
        y: usize,
        from_x: usize,
        to_x: usize,
        [d_step, d_start]: [f64; 2],
        [r_step, r_start]: [f64; 2],
        range: [f64; 2],
        from: [f32; 3],
        delta: [f32; 3],
    ) {
        cfg_select! {
            simd => {
                if !self.target.cull && to_x - from_x >= 4 {
                    let alpha_u32 = u32::from(self.alpha) << 24;
                    let from255 = from.map(|c| c * 255.);
                    let delta255 = delta.map(|c| c * 255.);
                    let row = y * self.target.w;
                    let deep = self.target.depth_row(y);
                    let depths = &mut self.target.depth[deep + from_x..deep + to_x];
                    let done = if self.colors.is_empty() {
                        let pixels = &mut self.target.px[row + from_x..row + to_x];
                        let (px_chunks, _) = pixels.as_chunks_mut::<4>();
                        let (d_chunks, _) = depths.as_chunks_mut::<4>();
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*, u32x4};
                            let zero = f32x4::splat(simd, 0.);
                            let one = f32x4::splat(simd, 1.);
                            let alpha_v = u32x4::splat(simd, alpha_u32);
                            let f255 = from255.map(|c| f32x4::splat(simd, c));
                            let d255 = delta255.map(|c| f32x4::splat(simd, c));
                            let mut x = from_x;
                            for (pc, dc) in px_chunks.iter_mut().zip(d_chunks.iter_mut()) {
                                let cxs = [x, x + 1, x + 2, x + 3].map(|xi| xi as f64 + 0.5);
                                x += 4;
                                let qs = cxs.map(|cx| (d_step * cx + d_start).clamp(range[0], range[1]));
                                let qv = f32x4::from_slice(simd, &qs.map(|q| q as f32));
                                let nearest = f32x4::from_slice(simd, dc);
                                let nearer = qv.simd_ge(nearest);
                                if !nearer.any_true() {
                                    continue;
                                }
                                let vs: [f32; 4] =
                                    std::array::from_fn(|k| ((r_step * cxs[k] + r_start) / qs[k]) as f32);
                                let vv = f32x4::from_slice(simd, &vs).max_precise(zero).min_precise(one);
                                let mut cv = alpha_v;
                                for c in 0..3 {
                                    let val = (f255[c] + d255[c] * vv).max_precise(zero);
                                    cv |= crate::render::simd::round_bytes(simd, val) << (c as u32 * 8);
                                }
                                let old = u32x4::from_slice(simd, &pc.map(u32::from_le_bytes));
                                *pc = nearer.select(cv, old).to_array().map(u32::to_le_bytes);
                                *dc = nearer.select(qv, nearest).to_array();
                            }
                        });
                        px_chunks.len() * 4
                    } else {
                        let [x0, y0, x1, _] = self.target.clip;
                        let crow = (y - y0) * (x1 - x0);
                        let pixels = &mut self.colors[crow + from_x - x0..crow + to_x - x0];
                        let (px_chunks, _) = pixels.as_chunks_mut::<4>();
                        let (d_chunks, _) = depths.as_chunks_mut::<4>();
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*, u32x4};
                            let zero_f = f32x4::splat(simd, 0.);
                            let one = f32x4::splat(simd, 1.);
                            let zero_u = u32x4::splat(simd, 0);
                            let alpha_v = u32x4::splat(simd, alpha_u32);
                            let f255 = from255.map(|c| f32x4::splat(simd, c));
                            let d255 = delta255.map(|c| f32x4::splat(simd, c));
                            let mut x = from_x;
                            for (pc, dc) in px_chunks.iter_mut().zip(d_chunks.iter_mut()) {
                                let cxs = [x, x + 1, x + 2, x + 3].map(|xi| xi as f64 + 0.5);
                                x += 4;
                                let qs = cxs.map(|cx| (d_step * cx + d_start).clamp(range[0], range[1]));
                                let qv = f32x4::from_slice(simd, &qs.map(|q| q as f32));
                                let nearest = f32x4::from_slice(simd, dc);
                                let old = u32x4::from_slice(simd, &pc.map(u32::from_le_bytes));
                                let nearer = qv.simd_gt(nearest) | (qv.simd_eq(nearest) & (old >> 24).simd_eq(zero_u));
                                if !nearer.any_true() {
                                    continue;
                                }
                                let vs: [f32; 4] =
                                    std::array::from_fn(|k| ((r_step * cxs[k] + r_start) / qs[k]) as f32);
                                let vv = f32x4::from_slice(simd, &vs).max_precise(zero_f).min_precise(one);
                                let mut cv = alpha_v;
                                for c in 0..3 {
                                    let val = (f255[c] + d255[c] * vv).max_precise(zero_f);
                                    cv |= crate::render::simd::round_bytes(simd, val) << (c as u32 * 8);
                                }
                                *pc = nearer.select(cv, old).to_array().map(u32::to_le_bytes);
                                *dc = nearer.select(qv, nearest).to_array();
                            }
                        });
                        px_chunks.len() * 4
                    };
                    if from_x + done < to_x {
                        self.put_row(
                            y,
                            [from_x + done, to_x],
                            |cx| (d_step * cx + d_start).clamp(range[0], range[1]),
                            |cx, q| {
                                let v = ((r_step * cx + r_start) / q).clamp(0., 1.) as f32;
                                round([from[0] + delta[0] * v, from[1] + delta[1] * v, from[2] + delta[2] * v])
                            },
                        );
                    }
                    return;
                }
            }
            _ => {}
        }
        self.put_row(
            y,
            [from_x, to_x],
            |cx| (d_step * cx + d_start).clamp(range[0], range[1]),
            |cx, q| {
                let v = ((r_step * cx + r_start) / q).clamp(0., 1.) as f32;
                round([from[0] + delta[0] * v, from[1] + delta[1] * v, from[2] + delta[2] * v])
            },
        );
    }

    /// `put` for pixels from `from` to `to` that share a depth and a color.
    fn put_run(&mut self, y: usize, from: usize, to: usize, depth: f32, [r, g, b]: [u8; 3]) {
        if self.target.cull {
            return (from..to).for_each(|x| self.put(x, y, depth, || [r, g, b]));
        }
        let color = u32::from_ne_bytes([r, g, b, self.alpha]);
        let row = y * self.target.w;
        let deep = self.target.depth_row(y);
        let depths = &mut self.target.depth[deep + from..deep + to];
        if self.colors.is_empty() {
            let pixels = &mut self.target.px[row + from..row + to];
            let (pixels, depths) = cfg_select! {
                simd => {{
                    let (px_chunks, px_tail) = pixels.as_chunks_mut::<4>();
                    let (d_chunks, d_tail) = depths.as_chunks_mut::<4>();
                    if !px_chunks.is_empty() {
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*, u32x4};
                            let dv = f32x4::splat(simd, depth);
                            let cv = u32x4::splat(simd, color);
                            for (pc, dc) in px_chunks.iter_mut().zip(d_chunks.iter_mut()) {
                                let nearest = f32x4::from_slice(simd, dc);
                                let nearer = dv.simd_ge(nearest);
                                let old = u32x4::from_slice(simd, &pc.map(u32::from_ne_bytes));
                                *pc = nearer.select(cv, old).to_array().map(u32::to_ne_bytes);
                                *dc = nearer.select(dv, nearest).to_array();
                            }
                        });
                    }
                    (px_tail, d_tail)
                }}
                _ => (pixels, depths),
            };
            for (px, nearest) in pixels.iter_mut().zip(depths) {
                let nearer = depth >= *nearest;
                *px = (if nearer { color } else { u32::from_ne_bytes(*px) }).to_ne_bytes();
                *nearest = if nearer { depth } else { *nearest };
            }
        } else {
            let [x0, y0, x1, _] = self.target.clip;
            let crow = (y - y0) * (x1 - x0);
            let pixels = &mut self.colors[crow + from - x0..crow + to - x0];
            let (pixels, depths) = cfg_select! {
                simd => {{
                    let (px_chunks, px_tail) = pixels.as_chunks_mut::<4>();
                    let (d_chunks, d_tail) = depths.as_chunks_mut::<4>();
                    if !px_chunks.is_empty() {
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            use fearless_simd::{f32x4, prelude::*, u32x4};
                            let dv = f32x4::splat(simd, depth);
                            let cv = u32x4::splat(simd, color);
                            let zero = u32x4::splat(simd, 0);
                            for (pc, dc) in px_chunks.iter_mut().zip(d_chunks.iter_mut()) {
                                let nearest = f32x4::from_slice(simd, dc);
                                let old = u32x4::from_slice(simd, &pc.map(u32::from_ne_bytes));
                                let nearer = dv.simd_gt(nearest) | (dv.simd_eq(nearest) & old.simd_eq(zero));
                                *pc = nearer.select(cv, old).to_array().map(u32::to_ne_bytes);
                                *dc = nearer.select(dv, nearest).to_array();
                            }
                        });
                    }
                    (px_tail, d_tail)
                }}
                _ => (pixels, depths),
            };
            for (px, nearest) in pixels.iter_mut().zip(depths) {
                let old = u32::from_ne_bytes(*px);
                let nearer = (depth > *nearest) | ((depth == *nearest) & (old == 0));
                *px = (if nearer { color } else { old }).to_ne_bytes();
                *nearest = if nearer { depth } else { *nearest };
            }
        }
    }

    /// Blend the nearest surfaces over the output, unless they are already there.
    fn blend(self, opacity: Option<f32>, patterned: bool) {
        let Self { target, colors, .. } = self;
        let [x0, y0, x1, _] = target.clip;
        for (row, y) in colors.chunks_exact(x1 - x0).zip(y0..) {
            let row_at = y * target.w;
            let pixels = &mut target.px[row_at + x0..row_at + x1];
            if patterned {
                let tail = if cfg!(simd) { row.len() / 4 * 4 } else { 0 };
                #[cfg(simd)]
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    use fearless_simd::{f32x4, prelude::*, u32x4};
                    let scale = f32x4::splat(simd, opacity.unwrap_or(1.) / 255.);
                    let mask255 = u32x4::splat(simd, 255);
                    let zero = u32x4::splat(simd, 0);
                    for (dest, group) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                        let source = u32x4::from_slice(simd, &group.map(u32::from_le_bytes));
                        let keep = !(source >> 24).simd_eq(zero);
                        if !keep.any_true() {
                            continue;
                        }
                        let color = [0u32, 8, 16, 24]
                            .map(|shift| ((source >> shift) & mask255).to_float::<f32x4<_>>() * scale);
                        crate::render::simd::blend(simd, dest, color, keep);
                    }
                });
                for (px, &src) in pixels.iter_mut().zip(row).skip(tail) {
                    if src[3] != 0 {
                        *px = raster::blend_pixel(*px, src.map(|v| f32::from(v) / 255. * opacity.unwrap_or(1.)));
                    }
                }
                continue;
            }
            // The four-pixel groups leave a tail.
            let tail = if cfg!(simd) { row.len() / 4 * 4 } else { 0 };
            #[cfg(simd)]
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                use fearless_simd::{prelude::*, u32x4};
                for (dest, group) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                    if *group == [[0; 4]; 4] {
                        continue;
                    }
                    let source = u32x4::from_slice(simd, &group.map(u32::from_le_bytes));
                    super::blend_surfaces4(simd, dest, source, opacity);
                }
            });
            for (px, &[r, g, b, a]) in pixels.iter_mut().zip(row).skip(tail) {
                if a != 0 {
                    let opacity = opacity.unwrap_or(f32::from(a) / 255.);
                    let [r, g, b] = [r, g, b].map(|c| f32::from(c) / 255. * opacity);
                    *px = raster::blend_pixel(*px, [r, g, b, opacity]);
                }
            }
        }
    }
}

/// Calls back with each run of pixels of a shape: its row, its first column and the one after its last.
type Runs<'a> = &'a dyn Fn(&mut dyn FnMut(usize, usize, usize));

/// A corner: the output pixel, one over the distance, and how far up the wall it is over that distance.
type Corner = [f64; 4];

/// The change of corner value `k` per pixel to the right, per pixel down, and the value at pixel 0, 0.
fn plane([a, b, c]: &[Corner; 3], k: usize) -> [f64; 3] {
    let ([ux, uy], [vx, vy]) = ([b[0] - a[0], b[1] - a[1]], [c[0] - a[0], c[1] - a[1]]);
    let (u, v, area) = (b[k] - a[k], c[k] - a[k], ux * vy - uy * vx);
    let (dx, dy) = ((u * vy - v * uy) / area, (v * ux - u * vx) / area);
    [dx, dy, a[k] - a[0] * dx - a[1] * dy]
}

fn pack(rgba: [f32; 4]) -> [u8; 4] {
    rgba.map(|v| (v * 255. + 0.5) as u8)
}

fn round(rgb: [f32; 3]) -> [u8; 3] {
    // Colors are not negative, so this rounds like `round`, which Wasm has no instruction for.
    rgb.map(|c| (c * 255. + 0.5) as u8)
}

fn entirely_outside(ring: &[[f64; 2]]) -> bool {
    (0..2).any(|k| ring.iter().all(|p| p[k] < 0.) || ring.iter().all(|p| p[k] > EXTENT))
}

// Deferred picking visits exactly the same clipped wall panels and roof
// facets as a draw, without allocating a color or depth buffer.
pub(super) enum Output<'a> {
    Frame(&'a mut Target, Option<&'a mut crate::FeatureIndex>),
    Hits([usize; 4], &'a mut crate::FeatureIndex),
    /// Only fills `Spans`.
    Plan([usize; 4]),
}

/// What the bands of a picture share.
#[derive(Default)]
pub(super) struct Spans {
    /// The first and last row of each building, in drawing order. The first pass over a picture finds them, so that
    /// the others skip the buildings that do not reach them.
    rows: Vec<[i32; 2]>,
    origins: PatternOrigins,
}

impl Spans {
    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

#[expect(clippy::too_many_arguments)]
pub(super) fn draw(
    output: Output<'_>,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    light: &LightParams,
    opacity: Option<f32>,
    shadows: Option<(&Field, &Grid)>,
    tilt: Option<&BuildingCamera>,
    spans: Option<&mut Spans>,
) {
    let (clip, target, index) = match output {
        Output::Frame(t, i) => (t.clip, Some(t), i),
        Output::Hits(clip, i) => (clip, None, Some(i)),
        Output::Plan(clip) => (clip, None, None),
    };
    let [x0, y0, x1, y1] = clip;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let scene = Scene::new(clip, layer, ctx, light, opacity, shadows, tilt);
    let canvas = target.map(|target| {
        if target.depth.is_empty() {
            // A band of the picture needs the depths of its own rows, and keeps them for the next layer.
            target.depth = vec![0.; target.px.data.len()];
            target.depth_top = target.px.base / target.w;
        }
        let layered = scene.patterned || opacity != Some(1.);
        let colors = if layered { vec![[0; 4]; (x1 - x0) * (y1 - y0)] } else { Vec::new() };
        Canvas { target, colors, alpha: 255 }
    });
    let mut sink = Sink { canvas, index, scan: raster::Scan::default() };
    let (mut outline, mut clipped, mut placed) = (Outline::default(), Vec::new(), None);
    let mut own = PatternOrigins::default();
    let (mut spans, origins) = match spans {
        Some(spans) => (Some(&mut spans.rows), &mut spans.origins),
        None => (None, &mut own),
    };
    let mut number = 0;
    let known = spans.as_ref().is_some_and(|spans| !spans.is_empty());
    buildings.visit(|i, building| {
        let mut span = None;
        if let Some(spans) = &mut spans {
            if !known {
                spans.push([i32::MAX, i32::MIN]);
                span = spans.last_mut();
            } else if spans[number][0] > y1 as i32 || spans[number][1] < y0 as i32 {
                number += 1;
                return;
            }
            number += 1;
        }
        let tile = &tiles[i].tile;
        if placed.as_ref().is_none_or(|&(of, _)| of != i) {
            placed = Some((i, super::tile_to_screen(layer, ctx, tile)));
        }
        let Some((_, to_screen)) = &placed else { return };
        let block = Block::new(&scene, building, tile);
        if tilt.is_none() && block.bottom <= scene.near {
            return;
        }
        if let Some(canvas) = &mut sink.canvas {
            canvas.alpha = block.alpha;
        }
        for footprint in building.footprints() {
            if entirely_outside(&footprint.points[..footprint.ring_lens[0]]) {
                continue;
            }
            outline.ground.clear();
            outline.ground.extend(footprint.points.iter().map(|&p| to_screen(p)));
            let triangles = footprint.roof_triangles(&mut outline.ground, to_screen, [true; 4], &mut clipped);
            // Without triangles, it leaves the map.
            if super::off_map(ctx, &outline.ground)
                || ctx.transform.is_projected() && building.is_area() && footprint.triangles.is_empty()
            {
                continue;
            }
            if !block.shows(&mut outline, span.as_deref_mut()) {
                continue;
            }
            let outer = &outline.ground[..footprint.ring_lens[0]];
            let roof = block.sloped_roof(outer, tile, footprint.points[0]);
            if building.is_area() {
                block.draw_roof(&mut sink, &footprint, &outline, triangles, roof.as_ref());
            }
            if building.height > building.base {
                block.draw_walls(&mut sink, &footprint, &outline.ground, roof.as_ref(), tile, to_screen, origins);
            }
        }
        if let Some(hits) = &mut sink.index {
            hits.finish_feature(&tiles[i], building.feature);
        }
    });
    if let Some(canvas) = sink.canvas {
        canvas.blend(opacity, scene.patterned);
    }
}

/// The camera, the light and the paint that the buildings of a layer share.
struct Scene<'a> {
    clip: [usize; 4],
    layer: &'a Layer,
    ctx: &'a Ctx<'a>,
    light: &'a LightParams,
    /// None if it differs between the buildings.
    opacity: Option<f32>,
    shadows: Option<(&'a Field, &'a Grid)>,
    tilt: Option<&'a BuildingCamera>,
    patterned: bool,
    gradient: bool,
    wall_ao: f32,
    ao_reach: f32,
    /// How directly the light falls on a flat roof.
    up: f32,
    center: Point,
    focal: f64,
    near: f64,
    px_per_m: f64,
    m_per_px: f64,
    /// The place on the ground below the camera.
    eye: Point,
}

impl<'a> Scene<'a> {
    fn new(
        clip: [usize; 4],
        layer: &'a Layer,
        ctx: &'a Ctx<'a>,
        light: &'a LightParams,
        opacity: Option<f32>,
        shadows: Option<(&'a Field, &'a Grid)>,
        tilt: Option<&'a BuildingCamera>,
    ) -> Self {
        let center = ctx.transform.pixel_size().map(|v| v as f64 * 0.5);
        let height_px = ctx.transform.viewport_height_px();
        let m_per_px = meters_per_pixel(ctx);
        let walls = Occlusion::walls(layer, ctx);
        Self {
            clip,
            layer,
            ctx,
            light,
            opacity,
            shadows,
            tilt,
            patterned: layer.paint_properties().is_set(Paint::FillExtrusionPattern),
            gradient: ctx.paint(layer, Paint::FillExtrusionVerticalGradient, None, &dummy_tile()).is_truthy(),
            wall_ao: if walls.radius > 0. { walls.intensity as f32 } else { 0. },
            ao_reach: walls.radius as f32,
            up: light.up(),
            center,
            // The vertical field of view and the near plane of GL JS.
            focal: 1.5 * height_px,
            near: height_px / 50.,
            // GL JS measures heights on the mean sphere.
            px_per_m: super::EARTH_CIRCUMFERENCE_M / (std::f64::consts::TAU * 6_371_008.8) / m_per_px,
            m_per_px,
            eye: tilt.map_or(center, BuildingCamera::foot),
        }
    }

    /// From a camera that looks straight down to a height in metres.
    #[inline]
    fn distance(&self, z: f64) -> f64 {
        self.focal - z * self.px_per_m
    }

    /// Where a place on the ground shows at a distance of `focal / s`, looking straight down.
    #[inline]
    fn at_scale(&self, p: Point, s: f64) -> Point {
        [(p[0] - self.center[0]) * s + self.center[0], (p[1] - self.center[1]) * s + self.center[1]]
    }

    /// The place at a distance `w` that shows at an output position.
    #[inline]
    fn ground(&self, p: Point, w: f64) -> Point {
        match self.tilt {
            Some(tilt) => tilt.place(p, w).0,
            None => self.at_scale(p, w / self.focal),
        }
    }
}

/// Takes the surfaces of the buildings as pixels, for queries, or both.
struct Sink<'a> {
    canvas: Option<Canvas<'a>>,
    index: Option<&'a mut crate::FeatureIndex>,
    scan: raster::Scan,
}

impl<'a> Sink<'a> {
    fn hit(&mut self, tri: [Corner; 3]) {
        if let Some(hits) = &mut self.index {
            hits.building_face(tri.map(|[x, y, z, _]| [x, y, z]));
        }
    }

    /// Keep a triangle for queries, and get its pixels if there are any to draw.
    fn face(&mut self, clip: [usize; 4], tri: [Corner; 3]) -> Option<(&mut Canvas<'a>, raster::Setup)> {
        self.hit(tri);
        let canvas = self.canvas.as_mut()?;
        Some((canvas, raster::Setup::new(clip, tri.map(|c| [c[0], c[1]]))?))
    }
}

/// The corners of a footprint in output pixels.
#[derive(Default)]
struct Outline {
    ground: Vec<Point>,
    /// As seen at the height of the building, looking straight down.
    top: Vec<Point>,
}

/// A building in the view.
struct Block<'a> {
    scene: &'a Scene<'a>,
    building: &'a Building<'a>,
    pattern: Option<super::Pattern<'a>>,
    alpha: u8,
    /// The distances to the height and to the base, looking straight down.
    top: f64,
    bottom: f64,
    /// The color of a flat roof without a shadow.
    sunlit: [u8; 3],
}

impl<'a> Block<'a> {
    fn new(scene: &'a Scene<'a>, building: &'a Building<'a>, tile: &RenderTile) -> Self {
        Self {
            scene,
            building,
            pattern: building.pattern.map(|image| super::Pattern::new(scene.ctx, scene.layer, tile, image)),
            alpha: if scene.opacity.is_some() { 255 } else { (building.opacity * 255.).round().max(1.) as u8 },
            top: scene.distance(building.height),
            bottom: scene.distance(building.base),
            sunlit: round(scene.light.surface(building.roof, scene.up, 1., 0.)),
        }
    }

    /// Patterns already use alpha for the sprite. Apply a varying opacity before packing.
    #[inline]
    fn pack(&self, rgba: [f32; 4]) -> [u8; 4] {
        pack(if self.scene.opacity.is_some() { rgba } else { rgba.map(|v| v * self.building.opacity) })
    }

    /// Whether a part of the output can show the building, whose rows also go to `span`. Without a tilt, also places
    /// its top.
    fn shows(&self, outline: &mut Outline, span: Option<&mut [i32; 2]>) -> bool {
        let &Self { scene, building, .. } = self;
        if let Some(tilt) = scene.tilt {
            let heights = [building.base, building.height.max(building.base)].map(|z| z * scene.px_per_m);
            if let Some(span) = span {
                // A tilt only knows whether the building shows.
                *span = [i32::MIN, i32::MAX];
            }
            return tilt.shows(&outline.ground, heights, scene.clip);
        }
        // It leans away from the center from its base to its top, or up to the camera.
        let (base, top) = (scene.focal / self.bottom, scene.focal / self.top.max(scene.near));
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        outline.top.clear();
        for &p in &outline.ground {
            let (bp, tp) = (scene.at_scale(p, base), scene.at_scale(p, top));
            outline.top.push(tp);
            bounds = [
                bounds[0].min(bp[0]).min(tp[0]),
                bounds[1].min(bp[1]).min(tp[1]),
                bounds[2].max(bp[0]).max(tp[0]),
                bounds[3].max(bp[1]).max(tp[1]),
            ];
        }
        if let Some(span) = span {
            *span = [span[0].min(bounds[1].floor() as i32), span[1].max(bounds[3].ceil() as i32)];
        }
        let [x0, y0, x1, y1] = scene.clip.map(|v| v as f64);
        !(bounds[0] > x1 || bounds[1] > y1 || bounds[2] < x0 || bounds[3] < y0)
    }

    /// The roof over an outer ring unless it is flat. `at` is a point of the ring in tile units.
    fn sloped_roof(&self, outer: &[Point], tile: &RenderTile, at: Point) -> Option<(Roof, Creases)> {
        let &Self { scene: &Scene { ctx, m_per_px, .. }, building, .. } = self;
        if !building.is_area() || building.shape == RoofShape::Flat {
            return None;
        }
        let (frame, eaves, radial) =
            Raised::new(building, ctx, tile, at).over(outer, ctx.transform.bearing_deg, m_per_px);
        let roof = Roof { shape: building.shape, frame, radial, eaves, rise: building.height as f32 - eaves, m_per_px };
        (roof.rise > 1e-4).then(|| {
            let creases = roof.creases();
            (roof, creases)
        })
    }

    fn draw_roof(
        &self,
        sink: &mut Sink,
        footprint: &Footprint,
        outline: &Outline,
        triangles: &[[u32; 3]],
        sloped: Option<&(Roof, Creases)>,
    ) {
        let &Self { scene, building, .. } = self;
        let outer = &outline.ground[..footprint.ring_lens[0]];
        // What a camera below a roof would see of it does not show.
        if scene.tilt.is_none() && self.top <= scene.near {
            return;
        }
        if let Some((roof, creases)) = sloped {
            for triangle in triangles {
                roof.facets(triangle.map(|i| outline.ground[i as usize]), creases, &mut |part| {
                    Facet::new(self, roof, centroid(part)).draw(sink, part);
                });
            }
            return;
        }
        if let Some(tilt) = scene.tilt {
            if building.height < scene.focal * tilt.pitch.cos / scene.px_per_m {
                self.draw_tilted_roof(sink, tilt, outer, &outline.ground, triangles);
            }
            return;
        }
        let inv_top = 1. / self.top;
        if sink.index.is_some() {
            for triangle in triangles {
                sink.hit(triangle.map(|i| {
                    let [x, y] = outline.top[i as usize];
                    [x, y, inv_top, 0.]
                }));
            }
        }
        let Some(canvas) = &mut sink.canvas else { return };
        let depth = inv_top as f32;
        let setups =
            triangles.iter().filter_map(|tri| raster::Setup::new(scene.clip, tri.map(|i| outline.top[i as usize])));
        if let Some(texture) = &self.pattern {
            for setup in setups {
                setup.runs_dyn(&mut |y, from, to| {
                    for x in from..to {
                        canvas.put_rgba(x, y, depth, || {
                            let p = scene.ground([x as f64 + 0.5, y as f64 + 0.5], self.top);
                            let shadow = scene.shadows.map_or(0., |(f, g)| f.shadow(g, p, building.height as f32));
                            self.pack(texture.roof(p, scene.light.pattern_light(scene.up, 1., shadow)))
                        });
                    }
                });
            }
        } else if let Some(shadow) = self.flat_roof_shadow(outer) {
            self.shade_flat_roof(canvas, setups, &shadow);
        } else if let Some(edges) = footprint.outline {
            let fill = |y, from, to, _| canvas.put_run(y, from, to, depth, self.sunlit);
            if !sink.scan.runs(scene.clip, &outline.top, edges, fill) {
                for tri in footprint.triangulate() {
                    if let Some(setup) = raster::Setup::new(scene.clip, tri.map(|i| outline.top[i as usize])) {
                        setup.runs(|y, from, to| canvas.put_run(y, from, to, depth, self.sunlit));
                    }
                }
            }
        } else {
            for setup in setups {
                setup.runs(|y, from, to| canvas.put_run(y, from, to, depth, self.sunlit));
            }
        }
    }

    /// The shadows at the height of a flat roof, unless the sun reaches all of it.
    fn flat_roof_shadow(&self, outer: &[Point]) -> Option<(&'a Field, &'a Grid, FlatRoofShadow)> {
        let (f, g) = self.scene.shadows?;
        let params = f.flat_roof_shadow(self.building.height as f32);
        if params.always_sunlit {
            return None;
        }
        // `outer` is the ground projection of the flat roof.
        // Check the 16x16 block max across the footprint's cell bbox (with +-1 cell margin for
        // FP rounding) so sunlit roofs skip per-pixel shadow lookup altogether.
        let (mut gx0, mut gy0, mut gx1, mut gy1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        let mut all_finite = !outer.is_empty();
        for &p in outer {
            let gx = (g.x[0] * p[0] + g.x[1] * p[1]) + g.origin[0] - 0.5;
            let gy = (g.y[0] * p[0] + g.y[1] * p[1]) + g.origin[1] - 0.5;
            all_finite &= gx.is_finite() && gy.is_finite();
            gx0 = gx0.min(gx);
            gy0 = gy0.min(gy);
            gx1 = gx1.max(gx);
            gy1 = gy1.max(gy);
        }
        let sunlit = all_finite
            && f.box_sunlit(
                (gx0.floor() as i64).saturating_sub(1),
                (gy0.floor() as i64).saturating_sub(1),
                (gx1.floor() as i64).saturating_add(1),
                (gy1.floor() as i64).saturating_add(1),
                &params,
            );
        (!sunlit).then_some((f, g, params))
    }

    fn draw_tilted_roof(
        &self,
        sink: &mut Sink,
        tilt: &BuildingCamera,
        outer: &[Point],
        ground: &[Point],
        triangles: &[[u32; 3]],
    ) {
        let &Self { scene: &Scene { clip, light, up, px_per_m, .. }, building, sunlit, alpha, .. } = self;
        let shadow = self.flat_roof_shadow(outer);
        let z = building.height * px_per_m;
        let mut cache = StripCache::default();
        for triangle in triangles {
            let corners = triangle.map(|i| ground[i as usize]).map(|[x, y]| [x, y, z, 0.]);
            tilt.polygon(&corners, &mut |seen| {
                let range = depth_range(seen);
                for tri in fan(seen) {
                    let Some((canvas, setup)) = sink.face(clip, tri) else { continue };
                    let depth = plane(&tri, 2);
                    setup.runs_dyn(&mut |y, from, to| {
                        let cy = y as f64 + 0.5;
                        let d = depth[1] * cy + depth[2];
                        for x in from..to {
                            let cx = x as f64 + 0.5;
                            let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                            canvas.put_rgba(x, y, q as f32, || {
                                let p = tilt.place([cx, cy], 1. / q).0;
                                let shadow = shadow.as_ref().map_or(0., |(f, g, params)| {
                                    let [gx, gy] = g.at(p).map(|v| v - 0.5);
                                    f.shadow_flat(gx, gy, params, &mut cache)
                                });
                                if let Some(texture) = &self.pattern {
                                    return self.pack(texture.roof(p, light.pattern_light(up, 1., shadow)));
                                }
                                let [r, g, b] = if shadow == 0. {
                                    sunlit
                                } else {
                                    round(light.surface(building.roof, up, 1., shadow))
                                };
                                [r, g, b, alpha]
                            });
                        }
                    });
                }
            });
        }
    }

    /// A flat roof in a shadow, looking straight down.
    fn shade_flat_roof(
        &self,
        canvas: &mut Canvas,
        setups: impl Iterator<Item = raster::Setup>,
        &(f, g, ref params): &(&Field, &Grid, FlatRoofShadow),
    ) {
        let &Self { scene: &Scene { light, center, focal, up, .. }, building, sunlit, top, .. } = self;
        let shaded = round(light.surface(building.roof, up, 1., 1.));
        let (s, inv_top) = (top / focal, 1. / top);
        let mut cache = StripCache::default();
        for setup in setups {
            setup.runs_dyn(&mut |y, from, to| {
                let py = (y as f64 + 0.5 - center[1]) * s + center[1];
                let ry_x = g.x[1] * py;
                let ry_y = g.y[1] * py;
                let cell = |cx: f64| {
                    let px = (cx - center[0]) * s + center[0];
                    [(g.x[0] * px + ry_x) + g.origin[0] - 0.5, (g.y[0] * px + ry_y) + g.origin[1] - 0.5]
                };
                let ([gx_a, gy_a], [gx_b, gy_b]) = (cell(from as f64 + 0.5), cell((to - 1) as f64 + 0.5));
                if [gx_a, gy_a, gx_b, gy_b].iter().all(|v| v.is_finite())
                    && f.box_sunlit(
                        gx_a.min(gx_b).floor() as i64,
                        gy_a.min(gy_b).floor() as i64,
                        gx_a.max(gx_b).floor() as i64,
                        gy_a.max(gy_b).floor() as i64,
                        params,
                    )
                {
                    canvas.put_run(y, from, to, inv_top as f32, sunlit);
                    return;
                }
                canvas.put_row(
                    y,
                    [from, to],
                    |_| inv_top,
                    |cx, _| {
                        let [gx, gy] = cell(cx);
                        let shadow = f.shadow_flat(gx, gy, params, &mut cache);
                        if shadow == 0. {
                            sunlit
                        } else if shadow == 1. {
                            shaded
                        } else {
                            round(light.surface(building.roof, up, 1., shadow))
                        }
                    },
                );
            });
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn draw_walls(
        &self,
        sink: &mut Sink,
        footprint: &Footprint,
        ground: &[Point],
        sloped: Option<&(Roof, Creases)>,
        tile: &RenderTile,
        to_screen: &impl Fn(Point) -> Point,
        origins: &mut PatternOrigins,
    ) {
        let &Self { scene, building, .. } = self;
        let mut start = 0;
        for (k, &len) in footprint.ring_lens.iter().enumerate() {
            let (ring, points) = (&footprint.points[start..start + len], &ground[start..start + len]);
            start += len;
            if entirely_outside(ring) {
                continue;
            }
            let turn = if building.is_area() && super::clockwise(ring) != (k == 0) { -1. } else { 1. };
            // A line has no wall from its end to its start.
            let walls = if building.is_area() { len } else { len.saturating_sub(1) };
            let crosses_tile = scene.patterned && !inside_tile(ring);
            let mut distance_along: f64 = 0.;
            for i in 0..walls {
                let j = (i + 1) % len;
                let edge = [ring[i], ring[j]];
                if on_boundary(edge) {
                    continue;
                }
                // Count hidden walls too. GL JS stores the rounded distances
                // in signed 16-bit attributes with the next vertex first.
                let mut along = [0.; 2];
                if self.pattern.is_some() {
                    let len = (edge[1][0] - edge[0][0]).hypot(edge[1][1] - edge[0][1]);
                    if distance_along + len > 32768. {
                        distance_along = 0.;
                    }
                    along = [(distance_along + len).round(), distance_along.round()];
                    distance_along += len;
                }
                let first = if crosses_tile { self.first_pattern(tile, edge, &mut along, origins) } else { None };
                let whole = [points[i], points[j]];
                let mut ends = whole;
                if !inside_tile(&edge) {
                    let [c, d] = edge.map(|[x, y]| [x, y, 0.]);
                    let Some([a, b, _, _]) = crate::render::fill::clip_wall(c, d, 0.) else { continue };
                    ends = [to_screen([a[0], a[1]]), to_screen([b[0], b[1]])];
                    if self.pattern.is_some() {
                        along = cut_texture(along, whole, ends);
                    }
                }
                let texture = first.as_ref().or(self.pattern.as_ref());
                if let Some(mut wall) = Wall::new(self, ends, turn, texture, along) {
                    wall.draw(sink, sloped, k != 0);
                }
            }
        }
    }

    /// GL JS paints the buffered wall from the first tile. Keep
    /// that origin for both pieces, while clipping geometry for hits.
    fn first_pattern(
        &self,
        tile: &RenderTile,
        edge: [Point; 2],
        along: &mut [f64; 2],
        origins: &mut PatternOrigins,
    ) -> Option<super::Pattern<'a>> {
        let (image, id) = (self.building.pattern?, tile.canonical);
        let ends =
            edge.map(|[x, y]| [(f64::from(id.x) * EXTENT + x).to_bits(), (f64::from(id.y) * EXTENT + y).to_bits()]);
        let (first, distances) = *origins.entry((id.z, tile.wrap, ends)).or_insert((*tile, *along));
        if first == *tile {
            return None;
        }
        *along = distances;
        Some(super::Pattern::new(self.scene.ctx, self.scene.layer, &first, image))
    }
}

/// The first tile with a wall, by its zoom, world copy and ends, and the distances along the ring there.
type PatternOrigins = crate::hash::HashMap<(u8, i32, [[u64; 2]; 2]), (RenderTile, [f64; 2])>;

fn inside_tile(points: &[Point]) -> bool {
    points.as_flattened().iter().all(|v| (0.0..=EXTENT).contains(v))
}

/// The texture advances along the original edge, including
/// the part clipped away at the tile boundary.
fn cut_texture(along: [f64; 2], [[x, y], end]: [Point; 2], ends: [Point; 2]) -> [f64; 2] {
    let (u, v) = (end[0] - x, end[1] - y);
    let span = along[1] - along[0];
    ends.map(|p| {
        let t = if u.abs() > v.abs() { (p[0] - x) / u } else { (p[1] - y) / v };
        along[0] + t * span
    })
}

/// A part of a sloped roof, and its light.
struct Facet<'a> {
    block: &'a Block<'a>,
    roof: &'a Roof,
    /// None where the sun does not reach it anyway.
    shadows: Option<(&'a Field, &'a Grid)>,
    /// How directly the light falls on a plane, and how far above it to read the shadow.
    plain: Option<(f32, f32)>,
    /// A plane has one color in the sun and one in the shade. Facing away from the sun they are equal.
    lit: Option<[u8; 3]>,
    shaded: Option<[u8; 3]>,
}

impl<'a> Facet<'a> {
    fn new(block: &'a Block<'a>, roof: &'a Roof, middle: Point) -> Self {
        let scene = block.scene;
        let plain = (!roof.curved()).then(|| Self::slope(scene, roof.at(middle).1));
        let color = |facing, shadow| round(scene.light.surface(block.building.roof, facing, 1., shadow));
        let shadows = scene.shadows.filter(|_| plain.is_none_or(|(facing, _)| facing > 0.));
        Self {
            block,
            roof,
            shadows,
            plain,
            lit: plain.map(|(facing, _)| color(facing, 0.)),
            shaded: shadows.and(plain).map(|(facing, _)| color(facing, 1.)),
        }
    }

    /// `plain` for a normal.
    #[inline]
    fn slope(scene: &Scene, n: [f32; 3]) -> (f32, f32) {
        // A slope is up to half a cell of rise away from the stored heights, which would dot it.
        let cell_m = scene.shadows.map_or(0., |(_, g)| scene.m_per_px * g.scale) as f32;
        (scene.light.facing(n), 0.5 * cell_m * n[0].hypot(n[1]) / n[2].max(0.1))
    }

    fn draw(&self, sink: &mut Sink, part: &[Point]) {
        let &Self { block: &Block { scene, top, bottom, .. }, roof, .. } = self;
        if let Some(tilt) = scene.tilt {
            let corner = |p: Point| [p[0], p[1], f64::from(roof.at(p).0) * scene.px_per_m, 0.];
            let first = corner(part[0]);
            for &[a, b] in part[1..].array_windows() {
                let tri = [first, corner(a), corner(b)];
                tilt.polygon(&tri, &mut |seen| {
                    // From below, a roof shows its other side.
                    let turns = |[a, b, c]: [Corner; 3]| (b[0] - a[0]) * (c[1] - a[1]) > (c[0] - a[0]) * (b[1] - a[1]);
                    if turns(tri) == turns([seen[0], seen[1], seen[2]]) {
                        fan(seen).for_each(|tri| self.fill(sink, tri, depth_range(seen)));
                    }
                });
            }
            return;
        }
        let corner = |p: Point| {
            let w = scene.distance(f64::from(roof.at(p).0));
            let [x, y] = scene.at_scale(p, scene.focal / w);
            [x, y, 1. / w, 0.]
        };
        let first = corner(part[0]);
        for &[a, b] in part[1..].array_windows() {
            self.fill(sink, [first, corner(a), corner(b)], [1. / bottom, 1. / top]);
        }
    }

    fn fill(&self, sink: &mut Sink, tri: [Corner; 3], range: [f64; 2]) {
        let Some((canvas, setup)) = sink.face(self.block.scene.clip, tri) else { return };
        let depth = plane(&tri, 2);
        if let Some(color) = self.lit.filter(|_| self.shadows.is_none() && self.block.pattern.is_none()) {
            setup.runs_dyn(&mut |y, from, to| {
                let start = depth[1] * (y as f64 + 0.5) + depth[2];
                canvas.put_plane(y, from, to, [depth[0], start], range, color);
            });
            return;
        }
        setup.runs_dyn(&mut |y, from, to| {
            let cy = y as f64 + 0.5;
            for x in from..to {
                let cx = x as f64 + 0.5;
                let q = (depth[0] * cx + depth[1] * cy + depth[2]).clamp(range[0], range[1]);
                canvas.put_rgba(x, y, q as f32, || self.color([cx, cy], q));
            }
        });
    }

    /// At an output position with one over its distance.
    #[inline]
    fn color(&self, pixel: Point, q: f64) -> [u8; 4] {
        let &Self { block: block @ &Block { scene, .. }, roof, shadows, plain, .. } = self;
        let (p, z) = match scene.tilt {
            Some(tilt) => tilt.place(pixel, 1. / q),
            None => (scene.ground(pixel, 1. / q), scene.focal - 1. / q),
        };
        let (facing, lift) = plain.unwrap_or_else(|| Self::slope(scene, roof.at(p).1));
        let z = z / scene.px_per_m;
        let shadow = shadows.map_or(0., |(f, g)| f.shadow(g, p, z as f32 + lift));
        if let Some(texture) = &block.pattern {
            return block.pack(texture.roof(p, scene.light.pattern_light(facing, 1., shadow)));
        }
        let known = match shadow {
            0. => self.lit,
            1. => self.shaded,
            _ => None,
        };
        let [r, g, b] = known.unwrap_or_else(|| round(scene.light.surface(block.building.roof, facing, 1., shadow)));
        [r, g, b, block.alpha]
    }
}

/// A wall whose front the camera sees, and its light.
struct Wall<'a> {
    block: &'a Block<'a>,
    texture: Option<&'a super::Pattern<'a>>,
    /// The positions of the ends in the texture.
    along: [f64; 2],
    ends: [Point; 2],
    length: f64,
    facing: f32,
    /// The vertical gradient at the base and at the height of the building, and the colors there.
    gradient: [f32; 2],
    colors: [[f32; 3]; 2],
    /// How much of the light remains with a shadow and near the ground.
    shares: [[f32; 3]; 2],
    inv_share_sum: [f32; 3],
    darkest: [f32; 3],
    shadows: Option<(&'a Field, &'a Grid)>,
    /// Shadows are read outside of the wall.
    outside: Point,
    /// Shared by all pixels of the wall, which mostly read the same strip.
    cache: StripCache<'a>,
}

impl<'a> Wall<'a> {
    /// `turn` is negative for a ring whose walls face the other way.
    fn new(
        block: &'a Block<'a>,
        ends: [Point; 2],
        turn: f64,
        texture: Option<&'a super::Pattern<'a>>,
        along: [f64; 2],
    ) -> Option<Self> {
        let &Block { scene: scene @ &Scene { light, eye, .. }, building, .. } = block;
        let [a, b] = ends;
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        if (dy * (eye[0] - a[0]) - dx * (eye[1] - a[1])) * turn <= 0. {
            return None;
        }
        // Not `hypot`, which is slow without a fused multiply-add as in Wasm.
        let length = (dx * dx + dy * dy).sqrt();
        if length == 0. || !length.is_finite() {
            return None;
        }
        let normal = [dy / length * turn, -dx / length * turn];
        let facing = light.facing([normal[0] as f32, normal[1] as f32, 0.]);
        let gradient = if scene.gradient {
            [0., 1.].map(|t| wall_gradient(t, building.base as f32, building.height as f32, light.intensity))
        } else {
            [1.; 2]
        };
        // Pattern lighting uses the midpoint luminance independently of the solid wall color.
        let base = if texture.is_some() { [0.5; 3] } else { building.wall.map(|v| f32::from(v) / 255.) };
        let shares = light.shares(base, facing);
        let shadows = scene.shadows.filter(|_| facing > 0.);
        Some(Self {
            block,
            texture,
            along,
            ends,
            length,
            facing,
            gradient,
            colors: gradient.map(|v| light.surface(building.wall, facing, v, 0.)),
            shares,
            inv_share_sum: [0, 1, 2].map(|c| 1. / (shares[0][c] + shares[1][c]).max(1e-6)),
            darkest: [0, 1, 2].map(|c| light.darkest(c)),
            shadows,
            outside: shadows.map_or([0.; 2], |(_, g)| normal.map(|v| v * (0.75 * g.scale))),
            cache: StripCache::default(),
        })
    }

    /// Up to the roof. `hole` is whether the wall is around a courtyard.
    fn draw(&mut self, sink: &mut Sink, sloped: Option<&(Roof, Creases)>, hole: bool) {
        let &mut Self { block: &Block { scene, building, top, bottom, .. }, ends: [a, b], .. } = self;
        let tilted = scene.tilt.is_some();
        let Some((roof, creases)) = sloped else {
            let upper = if tilted {
                [building.height, 1.]
            } else {
                // Cut walls that reach the camera at the near plane.
                let share = if top > scene.near { 1. } else { (bottom - scene.near) / (bottom - top) };
                [top.max(scene.near), share]
            };
            return self.panel(sink, [a, b], [upper; 2], true);
        };
        // The wall ends at the roof, which can bend above it.
        let mut cuts = creases.cuts(a, b);
        // Around a courtyard, a radial roof can bend anywhere.
        if roof.radial.is_some() && hole {
            cuts.extend((1..STRIPS).map(|i| i as f64 / STRIPS as f64));
        }
        cuts.sort_unstable_by(f64::total_cmp);
        let rim = |p: Point| {
            // The distance to a radial roof can miss 1 at the edge by its rounding.
            let z = if roof.radial.is_some() && !hole { roof.eaves } else { roof.at(p).0 };
            if tilted {
                let z = f64::from(z).clamp(building.base, building.height);
                return [z, (z - building.base) / (building.height - building.base)];
            }
            let w = scene.distance(f64::from(z)).max(scene.near).min(bottom);
            [w, (bottom - w) / (bottom - top)]
        };
        let (mut p, mut start) = (a, rim(a));
        for q in cuts.into_iter().map(|t| mix(a, b, t)).chain([b]) {
            let end = rim(q);
            if start[1] > 0. || end[1] > 0. {
                self.panel(sink, [p, q], [start, end], false);
            }
            (p, start) = (q, end);
        }
    }

    /// A part of the wall from its base. `upper` has the distance of its two upper corners, or their height with a
    /// tilt, and how much of the whole height that is. `level` is whether it ends at a level roof.
    fn panel(&mut self, sink: &mut Sink, [a, b]: [Point; 2], [upper_a, upper_b]: [[f64; 2]; 2], level: bool) {
        let &Block { scene, building, bottom, .. } = self.block;
        if let Some(tilt) = scene.tilt {
            let corner = |[x, y]: Point, [z, up]: [f64; 2]| [x, y, z * scene.px_per_m, up];
            let foot = [building.base, 0.];
            let quad = [corner(a, foot), corner(b, foot), corner(b, upper_b), corner(a, upper_a)];
            tilt.polygon(&quad, &mut |seen| self.fill(sink, seen, depth_range(seen)));
            return;
        }
        let corner = |p: Point, [w, up]: [f64; 2]| {
            let [x, y] = scene.at_scale(p, scene.focal / w);
            [x, y, 1. / w, up / w]
        };
        let foot = [bottom, 0.];
        let quad = [corner(a, foot), corner(b, foot), corner(b, upper_b), corner(a, upper_a)];
        let range = [1. / bottom, 1. / upper_a[0].min(upper_b[0])];
        // Below a level roof, the whole wall is one plane with parallel edges.
        if level && sink.index.is_none() {
            if let Some(canvas) = &mut sink.canvas
                && let Some(setup) = raster::Setup::quad(scene.clip, quad.map(|c| [c[0], c[1]]))
            {
                let [a, _, c, d] = quad;
                self.fill_runs(canvas, &|f| setup.runs_dyn(f), [2, 3].map(|k| plane(&[d, c, a], k)), range);
            }
            return;
        }
        self.fill(sink, &quad, range);
    }

    fn fill(&mut self, sink: &mut Sink, corners: &[Corner], range: [f64; 2]) {
        for tri in fan(corners) {
            let Some((canvas, setup)) = sink.face(self.block.scene.clip, tri) else { continue };
            self.fill_runs(canvas, &|f| setup.runs_dyn(f), [2, 3].map(|k| plane(&tri, k)), range);
        }
    }

    fn fill_runs(&mut self, canvas: &mut Canvas, runs: Runs, [depth, rise]: [[f64; 3]; 2], range: [f64; 2]) {
        let [from, to] = self.colors;
        if let Some(texture) = self.texture {
            self.fill_pattern(canvas, runs, texture, [depth, rise], range);
        } else if self.shadows.is_some() || self.block.scene.wall_ao != 0. {
            self.fill_shaded(canvas, runs, [depth, rise], range);
        } else if from == to {
            let color = round(from);
            runs(&mut |y, left, right| {
                let start = depth[1] * (y as f64 + 0.5) + depth[2];
                canvas.put_plane(y, left, right, [depth[0], start], range, color);
            });
        } else {
            let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
            runs(&mut |y, left, right| {
                let [d, r] = [depth, rise].map(|p| p[1] * (y as f64 + 0.5) + p[2]);
                canvas.put_gradient_plane(y, left, right, [depth[0], d], [rise[0], r], range, from, delta);
            });
        }
    }

    fn fill_shaded(&mut self, canvas: &mut Canvas, runs: Runs, [depth, rise]: [[f64; 3]; 2], range: [f64; 2]) {
        let &Block { scene, building, .. } = self.block;
        let [from, to] = self.colors;
        let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
        let h_span = building.height - building.base;
        runs(&mut |y, left, right| {
            let cy = y as f64 + 0.5;
            let [d, r] = [depth, rise].map(|p| p[1] * cy + p[2]);
            canvas.put_row(
                y,
                [left, right],
                |cx| (depth[0] * cx + d).clamp(range[0], range[1]),
                |cx, q| {
                    let v = ((rise[0] * cx + r) / q).clamp(0., 1.);
                    let vf = v as f32;
                    let rgb = [from[0] + delta[0] * vf, from[1] + delta[1] * vf, from[2] + delta[2] * vf];
                    let z = building.base + h_span * v;
                    round(self.dim(rgb, scene.ground([cx, cy], 1. / q), z as f32))
                },
            );
        });
    }

    fn fill_pattern(
        &mut self,
        canvas: &mut Canvas,
        runs: Runs,
        texture: &super::Pattern,
        [depth, rise]: [[f64; 3]; 2],
        range: [f64; 2],
    ) {
        let &mut Self { block: block @ &Block { scene, building, .. }, along, ends: [a, b], length, .. } = self;
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let [low, high] = self.gradient;
        let h_span = building.height - building.base;
        runs(&mut |y, left, right| {
            for x in left..right {
                let pixel = [x as f64 + 0.5, y as f64 + 0.5];
                let q = side(depth, pixel).clamp(range[0], range[1]);
                canvas.put_rgba(x, y, q as f32, || {
                    // Invert perspective at the actual depth, including
                    // clipped corners and the eaves of a shaped roof.
                    let p = scene.ground(pixel, 1. / q);
                    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (length * length)).clamp(0., 1.);
                    let along = along[0] + t * (along[1] - along[0]);
                    let v = (side(rise, pixel) / q).clamp(0., 1.);
                    let z = building.base + h_span * v;
                    let shade = scene.light.pattern_light(self.facing, low + (high - low) * v as f32, 0.);
                    block.pack(texture.wall(along, z, self.dim(shade, p, z as f32)))
                });
            }
        });
    }

    /// A color with the shadow and the occlusion `z` metres above a place on the ground.
    #[inline(always)] // For every pixel of a wall in a shadow.
    fn dim(&mut self, rgb: [f32; 3], p: Point, z: f32) -> [f32; 3] {
        let scene = self.block.scene;
        let shadow = self.shadows.map_or(0., |(f, g)| {
            f.shadow_cached(g, [p[0] + self.outside[0], p[1] + self.outside[1]], z, &mut self.cache)
                * scene.light.shadow_intensity
        });
        let ao = if scene.wall_ao > 0. { scene.wall_ao * (1. - z / scene.ao_reach).max(0.) } else { 0. };
        if shadow == 0. && ao == 0. {
            return rgb;
        }
        let [ambient, direct] = self.shares;
        std::array::from_fn(|c| {
            let left = ambient[c] * (1. - ao) + direct[c] * (1. - shadow);
            (rgb[c] * left * self.inv_share_sum[c]).max(self.darkest[c])
        })
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod proptests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn planes_match_rows_of_single_pixels(
            runs in prop::collection::vec((0usize..20, 0usize..20, -0.02f64..0.02, 0f64..1., any::<[u8; 3]>(),
                any::<u8>()), 1..6),
            translucent in any::<bool>(),
        ) {
            let (mut fast, mut slow) = (Target::new(24, 3), Target::new(24, 3));
            for target in [&mut fast, &mut slow] {
                target.depth = vec![0.; 24 * 3];
                target.clip = [2, 1, 23, 3];
            }
            let colors = if translucent { vec![[0; 4]; 21 * 2] } else { Vec::new() };
            let mut fast = Canvas { target: &mut fast, colors: colors.clone(), alpha: 255 };
            let mut slow = Canvas { target: &mut slow, colors, alpha: 255 };
            for (from, count, step, start, rgb, alpha) in runs {
                // The same depth twice, and depths cut off at the ends of the range.
                let (from, to) = (from + 2, (from + 2 + count).min(23));
                let range = [0.1, 0.8];
                let alpha = if translucent { alpha } else { 255 };
                (fast.alpha, slow.alpha) = (alpha, alpha);
                fast.put_plane(1, from, to.max(from), [step, start], range, rgb);
                slow.put_row(1, [from, to.max(from)], |x| (step * x + start).clamp(range[0], range[1]), |_, _| rgb);
            }
            prop_assert_eq!(&fast.target.depth, &slow.target.depth);
            prop_assert_eq!(&fast.target.px, &slow.target.px);
            prop_assert_eq!(fast.colors, slow.colors);
        }

        #[test]
        fn gradient_planes_match_rows_of_single_pixels(
            runs in prop::collection::vec((0usize..20, 0usize..20, [-0.02f64..0.02, 0f64..1.], [-0.05f64..0.05, -0.2f64..1.],
                prop::array::uniform3(0f32..1.), prop::array::uniform3(0f32..1.), any::<u8>()), 1..6),
            translucent in any::<bool>(),
        ) {
            let (mut fast, mut slow) = (Target::new(24, 3), Target::new(24, 3));
            for target in [&mut fast, &mut slow] {
                target.depth = vec![0.; 24 * 3];
                target.clip = [2, 1, 23, 3];
            }
            let colors = if translucent { vec![[0; 4]; 21 * 2] } else { Vec::new() };
            let mut fast = Canvas { target: &mut fast, colors: colors.clone(), alpha: 255 };
            let mut slow = Canvas { target: &mut slow, colors, alpha: 255 };
            for (from, count, [step, start], [rise, low], bottom, top, alpha) in runs {
                let (left, right) = (from + 2, (from + 2 + count).min(23).max(from + 2));
                let range = [0.1, 0.8];
                let delta = [0, 1, 2].map(|c| top[c] - bottom[c]);
                let alpha = if translucent { alpha } else { 255 };
                (fast.alpha, slow.alpha) = (alpha, alpha);
                fast.put_gradient_plane(1, left, right, [step, start], [rise, low], range, bottom, delta);
                slow.put_row(
                    1,
                    [left, right],
                    |x| (step * x + start).clamp(range[0], range[1]),
                    |x, q| {
                        let v = ((rise * x + low) / q).clamp(0., 1.) as f32;
                        round([0, 1, 2].map(|c| bottom[c] + delta[c] * v))
                    },
                );
            }
            prop_assert_eq!(&fast.target.depth, &slow.target.depth);
            for (a, b) in fast.target.px.iter().chain(&fast.colors).zip(slow.target.px.iter().chain(&slow.colors)) {
                prop_assert!((0..4).all(|k| a[k].abs_diff(b[k]) <= 1), "{:?} {:?}", a, b);
            }
        }
    }
}
