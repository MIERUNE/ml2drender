//! Roofs and walls viewed in perspective, with the same tilt as the ground.
//! Which surface hides which depends on the camera, so this needs a depth buffer. It is allocated on
//! the first such layer of a frame and shared by the later ones, as in GL JS.
use super::{
    Ctx, Layer, LightParams, RadialFootprint, Raised, RoofFrame, RoofShape, Target, TileFeatures, eval_pitched_roof,
    meters_per_pixel, raster,
};
use crate::expression::style::Paint;
use crate::render::fill::{Buildings, on_boundary};
use crate::render::light::Occlusion;
use crate::render::roof::{Space, crossings, mix, side};
use crate::render::{EXTENT, dummy_tile};

use super::field::{Field, Grid, StripCache};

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
pub(super) struct Tilt {
    sin: f64,
    cos: f64,
    /// The sine and cosine of the roll.
    roll: [f64; 2],
    center: Point,
    /// The distance from the center of the view.
    focal: f64,
    near: f64,
}

impl Tilt {
    pub(super) fn new(level: &crate::tile::Transform, [sin, cos]: [f64; 2], roll_deg: f64) -> Self {
        let height = level.viewport_height_px();
        let center = level.pixel_size().map(|v| v as f64 * 0.5);
        let roll = roll_deg.to_radians().sin_cos().into();
        Self { sin, cos, roll, center, focal: 1.5 * height, near: height / 50. }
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
        self.around_middle([0., self.focal * self.sin])
    }

    /// To the right and down from the middle of the output, and away from the camera.
    fn turn(&self, p: Point, z: f64) -> [f64; 3] {
        let [x, y] = self.aside(p);
        let w = self.focal - y * self.sin - z * self.cos;
        let [x, y] = self.on_screen([x, y * self.cos - z * self.sin]);
        [x, y, w]
    }

    /// The place at a distance `w` that shows at an output position, and its height.
    fn place(&self, p: Point, w: f64) -> (Point, f64) {
        let ([x, y], z) = (self.aside(p).map(|v| v * w / self.focal), self.focal - w);
        (self.around_middle([x, y * self.cos + z * self.sin]), z * self.cos - y * self.sin)
    }

    /// The place on the ground that shows at an output position, and how far the next pixel is from there.
    pub(super) fn ground(&self, p: Point) -> (Point, f64) {
        let [x, y] = self.aside(p);
        let s = self.focal * self.cos / (self.focal * self.cos + y * self.sin);
        (self.around_middle([x * s, y * s / self.cos]), s)
    }

    /// How steeply the camera looks down at an output position, as for `map_end`.
    fn steepness(&self, p: Point) -> f64 {
        self.cos + self.aside(p)[1] * self.sin / self.focal
    }

    /// Whether an output position is below the end of the map.
    pub(super) fn sees_ground(&self, p: Point) -> bool {
        self.steepness(p) > crate::projection::map_end([self.sin, self.cos])
    }

    /// Whether each row of the output shows a row of the ground.
    pub(super) fn keeps_rows(&self) -> bool {
        self.roll == [0., 1.]
    }

    /// The ground below all that can show: what shows in the output and the way from there to the camera.
    pub(super) fn receivers(&self, [w, h]: [f64; 2]) -> Vec<Point> {
        let view = [[0., 0.], [w, 0.], [w, h], [0., h]];
        let shown = crate::projection::below_horizon(view, [self.sin, self.cos], |p| self.steepness(p));
        let corners: Vec<_> = shown.into_iter().map(|p| self.ground(p).0).collect();
        let n = corners.len();
        let foot = self.foot();
        // The foot goes between the ends of the edges that it is beyond, in place of the corner between two.
        let edge = |i: usize| {
            let (a, b) = (corners[i], corners[(i + 1) % n]);
            (b[0] - a[0]) * (foot[1] - a[1]) - (b[1] - a[1]) * (foot[0] - a[0]) < 0.
        };
        let beyond: Vec<bool> = (0..n).map(edge).collect();
        let mut out = Vec::with_capacity(n + 1);
        for i in 0..n {
            let before = beyond[(i + n - 1) % n];
            if !(before && beyond[i]) {
                out.push(corners[i]);
            }
            if beyond[i] && !before {
                out.push(foot);
            }
        }
        out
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
impl Tilt {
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

/// The strips of a curved profile from its ridge to the eaves.
const STRIPS: usize = 8;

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

impl RadialFootprint {
    pub(in crate::render) fn facets(&self, triangle: [Point; 3], shape: RoofShape, emit: &mut impl FnMut(&[Point])) {
        let c = self.center;
        for wedge in &self.wedges {
            // Zero on the two sides and positive between them.
            let through = |[x, y]: Point, s: f64| [-y * s, x * s, (y * c[0] - x * c[1]) * s];
            let sides = [through(wedge.e0, 1.), through(wedge.e1, -1.)];
            if sides.iter().any(|&s| triangle.iter().all(|&p| side(s, p) <= 0.)) {
                continue;
            }
            let mut lines = Vec::new();
            if shape == RoofShape::Dome {
                let [x, y] = wedge.grad_t;
                lines.extend((1..STRIPS).map(|i| {
                    let t = (std::f64::consts::FRAC_PI_2 * i as f64 / STRIPS as f64).sin();
                    [x, y, -x * c[0] - y * c[1] - t]
                }));
            }
            Space::Screen.split(&triangle, &sides, &mut |part| {
                let middle = [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / part.len() as f64);
                if sides.iter().all(|&s| side(s, middle) > 0.) {
                    Space::Screen.split(part, &lines, emit);
                }
            });
        }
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
        let nearest = self.target.depth[i];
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
        self.target.depth[i] = depth;
    }

    /// `put` for pixels from `from` to `to` of a plane with one color. Its depth is `start` at pixel 0 and grows
    /// by `step` per pixel.
    #[inline(always)]
    fn put_plane(&mut self, y: usize, from: usize, to: usize, [step, start]: [f64; 2], range: [f64; 2], rgb: [u8; 3]) {
        let depth = |x: usize| (step * (x as f64 + 0.5) + start).clamp(range[0], range[1]) as f32;
        if self.target.cull {
            return (from..to).for_each(|x| self.put(x, y, depth(x), || rgb));
        }
        let color = [rgb[0], rgb[1], rgb[2], self.alpha];
        let row = y * self.target.w;
        let depths = &mut self.target.depth[row + from..row + to];
        if self.colors.is_empty() {
            let pixels = &mut self.target.px[row + from..row + to];
            for (k, (px, nearest)) in pixels.iter_mut().zip(depths).enumerate() {
                let q = depth(from + k);
                if q >= *nearest {
                    (*px, *nearest) = (color, q);
                }
            }
        } else {
            let [x0, y0, x1, _] = self.target.clip;
            let row = (y - y0) * (x1 - x0);
            let pixels = &mut self.colors[row + from - x0..row + to - x0];
            for (k, (px, nearest)) in pixels.iter_mut().zip(depths).enumerate() {
                let q = depth(from + k);
                if q > *nearest || q == *nearest && px[3] == 0 {
                    (*px, *nearest) = (color, q);
                }
            }
        }
    }

    /// `put` for pixels from `from` to `to` that share a depth and a color.
    fn put_run(&mut self, y: usize, from: usize, to: usize, depth: f32, [r, g, b]: [u8; 3]) {
        if self.target.cull {
            return (from..to).for_each(|x| self.put(x, y, depth, || [r, g, b]));
        }
        let color = u32::from_ne_bytes([r, g, b, self.alpha]);
        let row = y * self.target.w;
        let depths = &mut self.target.depth[row + from..row + to];
        if self.colors.is_empty() {
            let pixels = &mut self.target.px[row + from..row + to];
            #[cfg(simd)]
            {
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
                for (px, nearest) in px_tail.iter_mut().zip(d_tail) {
                    let nearer = depth >= *nearest;
                    *px = (if nearer { color } else { u32::from_ne_bytes(*px) }).to_ne_bytes();
                    *nearest = if nearer { depth } else { *nearest };
                }
            }
            #[cfg(not(simd))]
            for (px, nearest) in pixels.iter_mut().zip(depths) {
                let nearer = depth >= *nearest;
                *px = (if nearer { color } else { u32::from_ne_bytes(*px) }).to_ne_bytes();
                *nearest = if nearer { depth } else { *nearest };
            }
        } else {
            let [x0, y0, x1, _] = self.target.clip;
            let crow = (y - y0) * (x1 - x0);
            let pixels = &mut self.colors[crow + from - x0..crow + to - x0];
            #[cfg(simd)]
            {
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
                for (px, nearest) in px_tail.iter_mut().zip(d_tail) {
                    let old = u32::from_ne_bytes(*px);
                    let nearer = (depth > *nearest) | ((depth == *nearest) & (old == 0));
                    *px = (if nearer { color } else { old }).to_ne_bytes();
                    *nearest = if nearer { depth } else { *nearest };
                }
            }
            #[cfg(not(simd))]
            for (px, nearest) in pixels.iter_mut().zip(depths) {
                let old = u32::from_ne_bytes(*px);
                let nearer = (depth > *nearest) | ((depth == *nearest) & (old == 0));
                *px = (if nearer { color } else { old }).to_ne_bytes();
                *nearest = if nearer { depth } else { *nearest };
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
    tilt: Option<&Tilt>,
) {
    let (clip, target, mut index) = match output {
        Output::Frame(t, i) => (t.clip, Some(t), i),
        Output::Hits(clip, i) => (clip, None, Some(i)),
    };
    let [x0, y0, x1, y1] = clip;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let patterned = layer.paint_properties().is_set(Paint::FillExtrusionPattern);
    let mut canvas = target.map(|target| {
        if target.depth.is_empty() {
            target.depth = vec![0.; target.w * target.h];
        }
        let colors = if patterned || opacity != Some(1.) { vec![[0; 4]; (x1 - x0) * (y1 - y0)] } else { Vec::new() };
        Canvas { target, colors, alpha: 255 }
    });

    let t = ctx.transform;
    let center = t.pixel_size().map(|v| v as f64 * 0.5);
    let height_px = t.viewport_height_px();
    // The vertical field of view and the near plane of GL JS.
    let (focal, near) = (1.5 * height_px, height_px / 50.);
    // GL JS measures heights on the mean sphere.
    let px_per_m = super::EARTH_CIRCUMFERENCE_M / (std::f64::consts::TAU * 6_371_008.8) / meters_per_pixel(ctx);
    let gradient = ctx.paint(layer, Paint::FillExtrusionVerticalGradient, None, &dummy_tile()).is_truthy();
    let up = light.up();
    let walls = Occlusion::walls(layer, ctx);
    let wall_ao = if walls.radius > 0. { walls.intensity as f32 } else { 0. };
    let ao_reach = walls.radius as f32;
    let (m_per_px, ground) = (meters_per_pixel(ctx), |p: Point, w: f64| {
        if let Some(tilt) = tilt {
            return tilt.place(p, w).0;
        }
        let s = w / focal;
        [0, 1].map(|k| (p[k] - center[k]) * s + center[k])
    });
    let mut clipped = Vec::new();
    // What a camera below a roof or behind a wall would see of it does not show.
    let eye = tilt.map_or(center, Tilt::foot);
    let eye_m = tilt.map_or(f64::INFINITY, |t| focal * t.cos / px_per_m);
    let (mut screen, mut base_pts, mut top_pts, mut placed) = (Vec::new(), Vec::new(), Vec::new(), None);

    let mut scan = raster::Scan::default();
    let mut wall_origins = crate::hash::HashMap::default();
    buildings.visit(|i, building| {
        let alpha = if opacity.is_some() { 255 } else { (building.opacity * 255.).round().max(1.) as u8 };
        if let Some(canvas) = &mut canvas {
            canvas.alpha = alpha;
        }
        // Patterns already use alpha for the sprite. Apply a varying opacity before packing.
        let pack = |rgba: [f32; 4]| pack(if opacity.is_some() { rgba } else { rgba.map(|v| v * building.opacity) });
        let tile = &tiles[i].tile;
        if placed.as_ref().is_none_or(|&(of, _)| of != i) {
            placed = Some((i, super::tile_to_screen(layer, ctx, tile)));
        }
        let Some((_, to_screen)) = &placed else { return };
        let pattern = building.pattern.map(|image| super::Pattern::new(ctx, layer, tile, image));
        let distance = |z: f64| focal - z * px_per_m;
        let (top, bottom) = (distance(building.height), distance(building.base));
        if tilt.is_none() && bottom <= near {
            return;
        }
        let at_scale = |p: [f64; 2], s: f64| [(p[0] - center[0]) * s + center[0], (p[1] - center[1]) * s + center[1]];
        let at = |p: [f64; 2], w: f64| at_scale(p, focal / w);
        let top_clamped = top.max(near);
        let inv_bottom = 1. / bottom;
        let s_bottom = focal / bottom;
        let inv_top_clamped = 1. / top_clamped;
        let s_top_clamped = focal / top_clamped;
        let sunlit = round(light.surface(building.roof, up, 1., 0.));
        for footprint in building.footprints() {
            if entirely_outside(&footprint.points[..footprint.ring_lens[0]]) {
                continue;
            }
            screen.clear();
            screen.extend(footprint.points.iter().map(|&p| to_screen(p)));
            let triangles = footprint.roof_triangles(&mut screen, to_screen, [true; 4], &mut clipped);
            // Without triangles, it leaves the map.
            if super::off_map(ctx, &screen) || t.is_projected() && building.is_area() && footprint.triangles.is_empty()
            {
                continue;
            }
            // It leans away from the center from its base to its top, or up to the camera.
            base_pts.clear();
            top_pts.clear();
            let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            if let Some(tilt) = tilt {
                let heights = [building.base, building.height.max(building.base)].map(|z| z * px_per_m);
                if !tilt.shows(&screen, heights, clip) {
                    continue;
                }
                bounds = [x0, y0, x1, y1].map(|v| v as f64);
            }
            for &p in screen.iter().filter(|_| tilt.is_none()) {
                let bp = at_scale(p, s_bottom);
                let tp = at_scale(p, s_top_clamped);
                base_pts.push(bp);
                top_pts.push(tp);
                bounds = [
                    bounds[0].min(bp[0]).min(tp[0]),
                    bounds[1].min(bp[1]).min(tp[1]),
                    bounds[2].max(bp[0]).max(tp[0]),
                    bounds[3].max(bp[1]).max(tp[1]),
                ];
            }
            if bounds[0] > x1 as f64 || bounds[1] > y1 as f64 || bounds[2] < x0 as f64 || bounds[3] < y0 as f64 {
                continue;
            }
            let roof = (building.is_area() && building.shape != RoofShape::Flat).then(|| {
                let outer = &screen[..footprint.ring_lens[0]];
                let (frame, eaves, radial) =
                    Raised::new(building, ctx, tile, footprint.points[0]).over(outer, t.bearing_deg, m_per_px);
                Roof { shape: building.shape, frame, radial, eaves, rise: building.height as f32 - eaves, m_per_px }
            });
            let roof = roof.filter(|roof| roof.rise > 1e-4).map(|roof| {
                let creases = roof.creases();
                (roof, creases)
            });
            if tilt.is_none()
                && roof.is_none()
                && top > near
                && building.is_area()
                && let Some(hits) = &mut index
            {
                for tri in triangles {
                    hits.building_face(tri.map(|i| {
                        let [x, y] = top_pts[i as usize];
                        [x, y, inv_top_clamped]
                    }));
                }
            }
            if let Some((roof, creases)) = roof.as_ref().filter(|_| tilt.is_some() || top > near) {
                let mut facet = |part: &[Point]| {
                    let middle = centroid(part);
                    // A slope is up to half a cell of rise away from the stored heights, which would dot it.
                    let cell_m = shadows.map_or(0., |(_, g)| m_per_px * g.scale) as f32;
                    let slope = |n: [f32; 3]| (light.facing(n), 0.5 * cell_m * n[0].hypot(n[1]) / n[2].max(0.1));
                    let plain = (!roof.curved()).then(|| slope(roof.at(middle).1));
                    // A plane has one color in the sun and one in the shade. Facing away from the sun they are equal.
                    let lit = plain.map(|(facing, _)| round(light.surface(building.roof, facing, 1., 0.)));
                    let shadows = shadows.filter(|_| plain.is_none_or(|(facing, _)| facing > 0.));
                    let shaded =
                        shadows.and(plain).map(|(facing, _)| round(light.surface(building.roof, facing, 1., 1.)));
                    let mut fill = |tri: [Corner; 3], range: [f64; 2]| {
                        if let Some(hits) = &mut index {
                            hits.building_face(tri.map(|[x, y, z, _]| [x, y, z]));
                        }
                        let Some(canvas) = &mut canvas else { return };
                        let Some(setup) = raster::Setup::new(clip, tri.map(|c| [c[0], c[1]])) else { return };
                        let depth = plane(&tri, 2);
                        if let Some(color) = lit.filter(|_| shadows.is_none() && pattern.is_none()) {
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
                                canvas.put_rgba(x, y, q as f32, || {
                                    let (p, z) = match tilt {
                                        Some(tilt) => tilt.place([cx, cy], 1. / q),
                                        None => (ground([cx, cy], 1. / q), focal - 1. / q),
                                    };
                                    let (facing, lift) = plain.unwrap_or_else(|| slope(roof.at(p).1));
                                    let z = z / px_per_m;
                                    let shadow = shadows.map_or(0., |(f, g)| f.shadow(g, p, z as f32 + lift));
                                    if let Some(texture) = &pattern {
                                        pack(texture.roof(p, light.pattern_light(facing, 1., shadow)))
                                    } else {
                                        let known = match shadow {
                                            0. => lit,
                                            1. => shaded,
                                            _ => None,
                                        };
                                        let [r, g, b] = known
                                            .unwrap_or_else(|| round(light.surface(building.roof, facing, 1., shadow)));
                                        [r, g, b, alpha]
                                    }
                                });
                            }
                        });
                    };
                    if let Some(tilt) = tilt {
                        let corner = |p: Point| [p[0], p[1], f64::from(roof.at(p).0) * px_per_m, 0.];
                        let first = corner(part[0]);
                        for &[a, b] in part[1..].array_windows() {
                            let tri = [first, corner(a), corner(b)];
                            tilt.polygon(&tri, &mut |seen| {
                                // From below, a roof shows its other side.
                                let turns = |[a, b, c]: [Corner; 3]| {
                                    (b[0] - a[0]) * (c[1] - a[1]) > (c[0] - a[0]) * (b[1] - a[1])
                                };
                                if turns(tri) == turns([seen[0], seen[1], seen[2]]) {
                                    fan(seen).for_each(|tri| fill(tri, depth_range(seen)));
                                }
                            });
                        }
                        return;
                    }
                    let corner = |p: Point| {
                        let w = distance(f64::from(roof.at(p).0));
                        let [x, y] = at(p, w);
                        [x, y, 1. / w, 0.]
                    };
                    let first = corner(part[0]);
                    for &[a, b] in part[1..].array_windows() {
                        fill([first, corner(a), corner(b)], [inv_bottom, 1. / top]);
                    }
                };
                for triangle in triangles {
                    roof.facets(triangle.map(|i| screen[i as usize]), creases, &mut facet);
                }
            } else if tilt.is_none()
                && top > near
                && building.is_area()
                && let Some(texture) = &pattern
                && let Some(canvas) = &mut canvas
            {
                for triangle in triangles {
                    let Some(setup) = raster::Setup::new(clip, triangle.map(|i| top_pts[i as usize])) else {
                        continue;
                    };
                    setup.runs(|y, from, to| {
                        for x in from..to {
                            canvas.put_rgba(x, y, inv_top_clamped as f32, || {
                                let p = ground([x as f64 + 0.5, y as f64 + 0.5], top);
                                let shadow = shadows.map_or(0., |(f, g)| f.shadow(g, p, building.height as f32));
                                pack(texture.roof(p, light.pattern_light(up, 1., shadow)))
                            });
                        }
                    });
                }
            } else if building.is_area() && (if tilt.is_some() { building.height < eye_m } else { top > near }) {
                let depth = inv_top_clamped as f32;
                let flat_shadow = shadows.and_then(|(f, g)| {
                    let params = f.flat_roof_shadow(building.height as f32);
                    if params.always_sunlit {
                        return None;
                    }
                    // `screen` is the ground projection of the flat roof (`ground(at(p, top), top) == p`).
                    // Check the 16x16 block max across the footprint's cell bbox (with +-1 cell margin for
                    // FP rounding) so sunlit roofs skip per-pixel shadow lookup altogether.
                    let outer = &screen[..footprint.ring_lens[0]];
                    let (mut gx0, mut gy0, mut gx1, mut gy1) =
                        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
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
                    if all_finite
                        && f.box_sunlit(
                            (gx0.floor() as i64).saturating_sub(1),
                            (gy0.floor() as i64).saturating_sub(1),
                            (gx1.floor() as i64).saturating_add(1),
                            (gy1.floor() as i64).saturating_add(1),
                            &params,
                        )
                    {
                        return None;
                    }
                    Some((f, g, params))
                });
                if let Some(tilt) = tilt {
                    let z = building.height * px_per_m;
                    let mut cache = StripCache::default();
                    for triangle in triangles {
                        let corners = triangle.map(|i| screen[i as usize]).map(|[x, y]| [x, y, z, 0.]);
                        tilt.polygon(&corners, &mut |seen| {
                            let range = depth_range(seen);
                            for tri in fan(seen) {
                                if let Some(hits) = &mut index {
                                    hits.building_face(tri.map(|[x, y, z, _]| [x, y, z]));
                                }
                                let Some(canvas) = &mut canvas else { continue };
                                let Some(setup) = raster::Setup::new(clip, tri.map(|c| [c[0], c[1]])) else {
                                    continue;
                                };
                                let depth = plane(&tri, 2);
                                setup.runs_dyn(&mut |y, from, to| {
                                    let cy = y as f64 + 0.5;
                                    let d = depth[1] * cy + depth[2];
                                    for x in from..to {
                                        let cx = x as f64 + 0.5;
                                        let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                                        canvas.put_rgba(x, y, q as f32, || {
                                            let p = tilt.place([cx, cy], 1. / q).0;
                                            let shadow = flat_shadow.as_ref().map_or(0., |(f, g, params)| {
                                                let [gx, gy] = g.at(p).map(|v| v - 0.5);
                                                f.shadow_flat(gx, gy, params, &mut cache)
                                            });
                                            if let Some(texture) = &pattern {
                                                return pack(texture.roof(p, light.pattern_light(up, 1., shadow)));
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
                } else if let Some((f, g, params)) = flat_shadow
                    && let Some(canvas) = &mut canvas
                {
                    let shaded = round(light.surface(building.roof, up, 1., 1.));
                    let s = top / focal;
                    let sunlit_px = [sunlit[0], sunlit[1], sunlit[2], 255];
                    let shaded_px = [shaded[0], shaded[1], shaded[2], 255];
                    let opaque = canvas.colors.is_empty();
                    let no_cull = !canvas.target.cull;
                    let mut cache = StripCache::default();
                    for triangle in triangles {
                        let Some(setup) = raster::Setup::new(clip, triangle.map(|i| top_pts[i as usize])) else {
                            continue;
                        };
                        setup.runs_dyn(&mut |y, from, to| {
                            let py = (y as f64 + 0.5 - center[1]) * s + center[1];
                            let ry_x = g.x[1] * py;
                            let ry_y = g.y[1] * py;
                            let px0 = (from as f64 + 0.5 - center[0]) * s + center[0];
                            let px1 = ((to - 1) as f64 + 0.5 - center[0]) * s + center[0];
                            let gx_a = (g.x[0] * px0 + ry_x) + g.origin[0] - 0.5;
                            let gy_a = (g.y[0] * px0 + ry_y) + g.origin[1] - 0.5;
                            let gx_b = (g.x[0] * px1 + ry_x) + g.origin[0] - 0.5;
                            let gy_b = (g.y[0] * px1 + ry_y) + g.origin[1] - 0.5;
                            if [gx_a, gy_a, gx_b, gy_b].iter().all(|v| v.is_finite())
                                && f.box_sunlit(
                                    gx_a.min(gx_b).floor() as i64,
                                    gy_a.min(gy_b).floor() as i64,
                                    gx_a.max(gx_b).floor() as i64,
                                    gy_a.max(gy_b).floor() as i64,
                                    &params,
                                )
                            {
                                canvas.put_run(y, from, to, depth, sunlit);
                                return;
                            }
                            if no_cull && opaque {
                                let row = y * canvas.target.w;
                                let depths = &mut canvas.target.depth[row + from..row + to];
                                let pixels = &mut canvas.target.px[row + from..row + to];
                                for (k, (px_out, nearest)) in pixels.iter_mut().zip(depths.iter_mut()).enumerate() {
                                    if depth < *nearest {
                                        continue;
                                    }
                                    *nearest = depth;
                                    let px = ((from + k) as f64 + 0.5 - center[0]) * s + center[0];
                                    let gx = (g.x[0] * px + ry_x) + g.origin[0] - 0.5;
                                    let gy = (g.y[0] * px + ry_y) + g.origin[1] - 0.5;
                                    let shadow = f.shadow_flat(gx, gy, &params, &mut cache);
                                    *px_out = if shadow == 0. {
                                        sunlit_px
                                    } else if shadow == 1. {
                                        shaded_px
                                    } else {
                                        let [r, gr, b] = round(light.surface(building.roof, up, 1., shadow));
                                        [r, gr, b, 255]
                                    };
                                }
                            } else {
                                for x in from..to {
                                    canvas.put(x, y, depth, || {
                                        let px = (x as f64 + 0.5 - center[0]) * s + center[0];
                                        let gx = (g.x[0] * px + ry_x) + g.origin[0] - 0.5;
                                        let gy = (g.y[0] * px + ry_y) + g.origin[1] - 0.5;
                                        let shadow = f.shadow_flat(gx, gy, &params, &mut cache);
                                        if shadow == 0. {
                                            sunlit
                                        } else if shadow == 1. {
                                            shaded
                                        } else {
                                            round(light.surface(building.roof, up, 1., shadow))
                                        }
                                    });
                                }
                            }
                        });
                    }
                } else if let Some(canvas) = &mut canvas {
                    let mut spare = Vec::new();
                    let triangles = match footprint.outline {
                        Some(edges) => {
                            if scan.runs(clip, &top_pts, edges, |y, from, to, _| {
                                canvas.put_run(y, from, to, depth, sunlit)
                            }) {
                                &[]
                            } else {
                                spare.extend(footprint.triangulate());
                                spare.as_slice()
                            }
                        }
                        None => triangles,
                    };
                    for triangle in triangles {
                        let Some(setup) = raster::Setup::new(clip, triangle.map(|i| top_pts[i as usize])) else {
                            continue;
                        };
                        setup.runs(|y, from, to| canvas.put_run(y, from, to, depth, sunlit));
                    }
                }
            }
            if building.height <= building.base {
                continue;
            }
            // Cut walls that reach the camera at the near plane.
            let share = if top > near { 1. } else { (bottom - near) / (bottom - top) };
            let share_over_upper = share / top_clamped;
            let steep = (building.height / 150.).sqrt() as f32;
            let least = 0.98 - 0.28 * light.intensity;
            let [low, high] = [0., 1.].map(|v| ((v + building.base as f32) * steep).clamp(least, 1.));
            let h_span = building.height - building.base;
            let mut start = 0;
            for (k, &len) in footprint.ring_lens.iter().enumerate() {
                let (ring, points) = (&footprint.points[start..start + len], &screen[start..start + len]);
                let placed = start..start + len;
                start += len;
                if entirely_outside(ring) {
                    continue;
                }
                let turn = if building.is_area() && super::clockwise(ring) != (k == 0) { -1. } else { 1. };
                // A line has no wall from its end to its start.
                let walls = if building.is_area() { len } else { len.saturating_sub(1) };
                let crosses_tile = patterned && ring.as_flattened().iter().any(|v| !(0.0..=EXTENT).contains(v));
                let mut distance_along: f64 = 0.;
                for i in 0..walls {
                    let j = (i + 1) % len;
                    if on_boundary([ring[i], ring[j]]) {
                        continue;
                    }
                    // Count hidden walls too. GL JS stores the rounded distances
                    // in signed 16-bit attributes with the next vertex first.
                    let mut edge = [0.; 2];
                    if pattern.is_some() {
                        let len = (ring[j][0] - ring[i][0]).hypot(ring[j][1] - ring[i][1]);
                        if distance_along + len > 32768. {
                            distance_along = 0.;
                        }
                        edge = [(distance_along + len).round(), distance_along.round()];
                        distance_along += len;
                    }
                    let clipped_wall = ![ring[i], ring[j]].as_flattened().iter().all(|v| (0.0..=EXTENT).contains(v));
                    // GL JS paints the buffered wall from the first tile. Keep
                    // that origin for both pieces, while clipping geometry for hits.
                    let mut wall_pattern = None;
                    if crosses_tile && let Some(image) = building.pattern {
                        let id = tile.canonical;
                        let endpoints = [ring[i], ring[j]].map(|[x, y]| {
                            [(f64::from(id.x) * EXTENT + x).to_bits(), (f64::from(id.y) * EXTENT + y).to_bits()]
                        });
                        let key = (id.z, tile.wrap, endpoints);
                        let (first, distances) = *wall_origins.entry(key).or_insert((*tile, edge));
                        if first != *tile {
                            wall_pattern = Some(super::Pattern::new(ctx, layer, &first, image));
                            edge = distances;
                        }
                    }
                    let (a, b) = if clipped_wall {
                        let vertex = |[x, y]: Point| [x, y, 0.];
                        let Some([a, b, _, _]) = crate::render::fill::clip_wall(vertex(ring[i]), vertex(ring[j]), 0.)
                        else {
                            continue;
                        };
                        (to_screen([a[0], a[1]]), to_screen([b[0], b[1]]))
                    } else {
                        (points[i], points[j])
                    };
                    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                    if dx == 0. && dy == 0. {
                        continue;
                    }
                    // The texture advances along the original edge, including
                    // the part clipped away at the tile boundary.
                    if clipped_wall && pattern.is_some() {
                        let [x, y] = points[i];
                        let (u, v) = (points[j][0] - x, points[j][1] - y);
                        let span = edge[1] - edge[0];
                        edge = [a, b].map(|p| {
                            let t = if u.abs() > v.abs() { (p[0] - x) / u } else { (p[1] - y) / v };
                            edge[0] + t * span
                        });
                    }
                    // The camera sees only the front of a wall.
                    if (dy * (eye[0] - a[0]) - dx * (eye[1] - a[1])) * turn <= 0. {
                        continue;
                    }
                    // Not `hypot`, which is slow without a fused multiply-add as in Wasm.
                    let length = (dx * dx + dy * dy).sqrt();
                    if length == 0. || !length.is_finite() {
                        continue;
                    }
                    let normal = [dy / length * turn, -dx / length * turn];
                    let facing = light.facing([normal[0] as f32, normal[1] as f32, 0.]);
                    let [from, to] = if gradient { [low, high] } else { [1.; 2] };
                    let [from, to] = [from, to].map(|v| light.surface(building.wall, facing, v, 0.));
                    let flat = (from == to).then(|| round(from));
                    // How much of the light remains with a shadow and near the ground.
                    // Pattern lighting uses the midpoint luminance independently of the solid wall color.
                    let base = if pattern.is_some() { [0.5; 3] } else { building.wall.map(|v| f32::from(v) / 255.) };
                    let shares = light.shares(base, facing);
                    let inv_share_sum = [0, 1, 2].map(|c| 1. / (shares[0][c] + shares[1][c]).max(1e-6));
                    let darkest = [0, 1, 2].map(|c| light.darkest(c));
                    let shadows = shadows.filter(|_| facing > 0.);
                    let wall_off = shadows.map_or([0., 0.], |(_, g)| {
                        let away = 0.75 * g.scale;
                        [normal[0] * away, normal[1] * away]
                    });
                    let mut wall_cache = StripCache::default();
                    let mut dim = |rgb: [f32; 3], p: Point, z: f32| {
                        let shadow = shadows.map_or(0., |(f, g)| {
                            // Read outside of the wall.
                            f.shadow_cached(g, [p[0] + wall_off[0], p[1] + wall_off[1]], z, &mut wall_cache)
                                * light.shadow_intensity
                        });
                        let ao = if wall_ao > 0. { wall_ao * (1. - z / ao_reach).max(0.) } else { 0. };
                        if shadow == 0. && ao == 0. {
                            return rgb;
                        }
                        let [ambient, direct] = shares;
                        std::array::from_fn(|c| {
                            let left = ambient[c] * (1. - ao) + direct[c] * (1. - shadow);
                            (rgb[c] * left * inv_share_sum[c]).max(darkest[c])
                        })
                    };
                    let plain = shadows.is_none() && wall_ao == 0.;
                    let corner = |p: Point, w: f64, up: f64| {
                        let [x, y] = at(p, w);
                        [x, y, 1. / w, up / w]
                    };
                    let mut shade_runs = |runs: Runs, [depth, rise]: [[f64; 3]; 2], range: [f64; 2]| {
                        let Some(canvas) = &mut canvas else { return };
                        let opaque = canvas.colors.is_empty();
                        let no_cull = !canvas.target.cull;
                        if let Some(texture) = wall_pattern.as_ref().or(pattern.as_ref()) {
                            let [lo, hi] = if gradient { [low, high] } else { [1.; 2] };
                            runs(&mut |y, left, right| {
                                for x in left..right {
                                    let pixel = [x as f64 + 0.5, y as f64 + 0.5];
                                    let q = side(depth, pixel).clamp(range[0], range[1]);
                                    canvas.put_rgba(x, y, q as f32, || {
                                        // Invert perspective at the actual depth, including
                                        // clipped corners and the eaves of a shaped roof.
                                        let p = ground(pixel, 1. / q);
                                        let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / (length * length))
                                            .clamp(0., 1.);
                                        let along = edge[0] + t * (edge[1] - edge[0]);
                                        let v = (side(rise, pixel) / q).clamp(0., 1.);
                                        let z = building.base + h_span * v;
                                        let shade = light.pattern_light(facing, lo + (hi - lo) * v as f32, 0.);
                                        pack(texture.wall(along, z, dim(shade, p, z as f32)))
                                    });
                                }
                            });
                        } else if plain && let Some(flat_rgb) = flat {
                            runs(&mut |y, left, right| {
                                let start = depth[1] * (y as f64 + 0.5) + depth[2];
                                canvas.put_plane(y, left, right, [depth[0], start], range, flat_rgb);
                            });
                        } else if plain {
                            let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
                            runs(&mut |y, left, right| {
                                let cy = y as f64 + 0.5;
                                let [d, r] = [depth, rise].map(|p| p[1] * cy + p[2]);
                                if no_cull && opaque {
                                    let row = y * canvas.target.w;
                                    let depths = &mut canvas.target.depth[row + left..row + right];
                                    let pixels = &mut canvas.target.px[row + left..row + right];
                                    for (k, (px, nearest)) in pixels.iter_mut().zip(depths.iter_mut()).enumerate() {
                                        let cx = (left + k) as f64 + 0.5;
                                        let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                                        let qf = q as f32;
                                        if qf >= *nearest {
                                            let v = ((rise[0] * cx + r) / q).clamp(0., 1.) as f32;
                                            let [cr, cg, cb] = round([
                                                from[0] + delta[0] * v,
                                                from[1] + delta[1] * v,
                                                from[2] + delta[2] * v,
                                            ]);
                                            *px = [cr, cg, cb, alpha];
                                            *nearest = qf;
                                        }
                                    }
                                } else if no_cull {
                                    let row = y * canvas.target.w;
                                    let crow = (y - y0) * (x1 - x0);
                                    let depths = &mut canvas.target.depth[row + left..row + right];
                                    let pixels = &mut canvas.colors[crow + left - x0..crow + right - x0];
                                    for (k, (px, nearest)) in pixels.iter_mut().zip(depths.iter_mut()).enumerate() {
                                        let cx = (left + k) as f64 + 0.5;
                                        let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                                        let qf = q as f32;
                                        if qf > *nearest || (qf == *nearest && px[3] == 0) {
                                            let v = ((rise[0] * cx + r) / q).clamp(0., 1.) as f32;
                                            let [cr, cg, cb] = round([
                                                from[0] + delta[0] * v,
                                                from[1] + delta[1] * v,
                                                from[2] + delta[2] * v,
                                            ]);
                                            *px = [cr, cg, cb, alpha];
                                            *nearest = qf;
                                        }
                                    }
                                } else {
                                    for x in left..right {
                                        let cx = x as f64 + 0.5;
                                        let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                                        canvas.put(x, y, q as f32, || {
                                            let v = ((rise[0] * cx + r) / q).clamp(0., 1.) as f32;
                                            round([
                                                from[0] + delta[0] * v,
                                                from[1] + delta[1] * v,
                                                from[2] + delta[2] * v,
                                            ])
                                        });
                                    }
                                }
                            });
                        } else {
                            let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
                            runs(&mut |y, left, right| {
                                let cy = y as f64 + 0.5;
                                let [d, r] = [depth, rise].map(|p| p[1] * cy + p[2]);
                                if no_cull && opaque {
                                    let row = y * canvas.target.w;
                                    let depths = &mut canvas.target.depth[row + left..row + right];
                                    let pixels = &mut canvas.target.px[row + left..row + right];
                                    for (k, (px, nearest)) in pixels.iter_mut().zip(depths.iter_mut()).enumerate() {
                                        let cx = (left + k) as f64 + 0.5;
                                        let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                                        let qf = q as f32;
                                        if qf >= *nearest {
                                            let v = ((rise[0] * cx + r) / q).clamp(0., 1.);
                                            let vf = v as f32;
                                            let rgb = [
                                                from[0] + delta[0] * vf,
                                                from[1] + delta[1] * vf,
                                                from[2] + delta[2] * vf,
                                            ];
                                            let z = building.base + h_span * v;
                                            let [cr, cg, cb] = round(dim(rgb, ground([cx, cy], 1. / q), z as f32));
                                            *px = [cr, cg, cb, alpha];
                                            *nearest = qf;
                                        }
                                    }
                                } else {
                                    for x in left..right {
                                        let cx = x as f64 + 0.5;
                                        let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                                        canvas.put(x, y, q as f32, || {
                                            let v = ((rise[0] * cx + r) / q).clamp(0., 1.);
                                            let vf = v as f32;
                                            let rgb = [
                                                from[0] + delta[0] * vf,
                                                from[1] + delta[1] * vf,
                                                from[2] + delta[2] * vf,
                                            ];
                                            let z = building.base + h_span * v;
                                            round(dim(rgb, ground([cx, cy], 1. / q), z as f32))
                                        });
                                    }
                                }
                            });
                        }
                    };
                    let level = roof.is_none() && tilt.is_none();
                    let mut draw_panel_quad = |corners: &[Corner], range: [f64; 2]| {
                        // Below a level roof, the whole wall is one plane with parallel edges.
                        if level
                            && index.is_none()
                            && let &[a, b, c, d] = corners
                        {
                            if let Some(setup) = raster::Setup::quad(clip, [a, b, c, d].map(|c| [c[0], c[1]])) {
                                let planes = [2, 3].map(|k| plane(&[d, c, a], k));
                                shade_runs(&|f| setup.runs_dyn(f), planes, range);
                            }
                            return;
                        }
                        for tri in fan(corners) {
                            if let Some(hits) = &mut index {
                                hits.building_face(tri.map(|[x, y, z, _]| [x, y, z]));
                            }
                            let Some(setup) = raster::Setup::new(clip, tri.map(|c| [c[0], c[1]])) else { continue };
                            shade_runs(&|f| setup.runs_dyn(f), [2, 3].map(|k| plane(&tri, k)), range);
                        }
                    };
                    // The height of a wall at its two ends, and how much of the whole height that is.
                    let upright = |a: Point, b: Point, [upper_a, upper_b]: [[f64; 2]; 2]| {
                        let corner = |[x, y]: Point, [z, up]: [f64; 2]| [x, y, z * px_per_m, up];
                        let foot = [building.base, 0.];
                        [corner(a, foot), corner(b, foot), corner(b, upper_b), corner(a, upper_a)]
                    };
                    let Some((roof, creases)) = &roof else {
                        if let Some(tilt) = tilt {
                            let quad = upright(a, b, [[building.height, 1.]; 2]);
                            tilt.polygon(&quad, &mut |seen| draw_panel_quad(seen, depth_range(seen)));
                            continue;
                        }
                        let (ring_base, ring_top) = (&base_pts[placed.clone()], &top_pts[placed.clone()]);
                        let [ba, bb] = if clipped_wall {
                            [a, b].map(|p| at_scale(p, s_bottom))
                        } else {
                            [ring_base[i], ring_base[j]]
                        };
                        let [ta, tb] = if clipped_wall {
                            [a, b].map(|p| at_scale(p, s_top_clamped))
                        } else {
                            [ring_top[i], ring_top[j]]
                        };
                        let quad = [
                            [ba[0], ba[1], inv_bottom, 0.],
                            [bb[0], bb[1], inv_bottom, 0.],
                            [tb[0], tb[1], inv_top_clamped, share_over_upper],
                            [ta[0], ta[1], inv_top_clamped, share_over_upper],
                        ];
                        draw_panel_quad(&quad, [inv_bottom, inv_top_clamped]);
                        continue;
                    };
                    let mut panel = |a: Point, b: Point, [upper_a, upper_b]: [[f64; 2]; 2]| {
                        if let Some(tilt) = tilt {
                            let quad = upright(a, b, [upper_a, upper_b]);
                            tilt.polygon(&quad, &mut |seen| draw_panel_quad(seen, depth_range(seen)));
                            return;
                        }
                        let quad = [
                            corner(a, bottom, 0.),
                            corner(b, bottom, 0.),
                            corner(b, upper_b[0], upper_b[1]),
                            corner(a, upper_a[0], upper_a[1]),
                        ];
                        draw_panel_quad(&quad, [inv_bottom, 1. / upper_a[0].min(upper_b[0])]);
                    };
                    // The wall ends at the roof, which can bend above it.
                    let mut cuts = creases.cuts(a, b);
                    // Around a courtyard, a radial roof can bend anywhere.
                    if roof.radial.is_some() && k != 0 {
                        cuts.extend((1..STRIPS).map(|i| i as f64 / STRIPS as f64));
                    }
                    cuts.sort_unstable_by(f64::total_cmp);
                    let rim = |p: Point| {
                        // The distance to a radial roof can miss 1 at the edge by its rounding.
                        let z = if roof.radial.is_some() && k == 0 { roof.eaves } else { roof.at(p).0 };
                        if tilt.is_some() {
                            let z = f64::from(z).clamp(building.base, building.height);
                            return [z, (z - building.base) / h_span];
                        }
                        let w = distance(f64::from(z)).max(near).min(bottom);
                        [w, (bottom - w) / (bottom - top)]
                    };
                    let (mut p, mut start) = (a, rim(a));
                    for q in cuts.into_iter().map(|t| mix(a, b, t)).chain([b]) {
                        let end = rim(q);
                        if start[1] > 0. || end[1] > 0. {
                            panel(p, q, [start, end]);
                        }
                        (p, start) = (q, end);
                    }
                }
            }
        }
        if let Some(hits) = &mut index {
            hits.finish_feature(&tiles[i], building.feature);
        }
    });

    let Some(Canvas { target, colors, .. }) = canvas else { return };
    for (row, y) in colors.chunks_exact(x1 - x0).zip(y0..) {
        let pixels = &mut target.px[y * target.w + x0..][..x1 - x0];
        if patterned {
            for (px, &src) in pixels.iter_mut().zip(row) {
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
