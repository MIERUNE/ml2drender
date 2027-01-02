//! Uneven ground on a globe, or in its transition from or to a flat map.
//!
//! Its layers are painted on a globe that is seen from above and has no heights, the picture of the ground. The grids
//! of elevations then carry that picture in front of the real camera.
use super::camera::HeightField;
use super::relief::RAISE;
use crate::{
    View,
    tile::{Reach, mercator_x},
};
use std::{f64::consts::TAU, sync::Arc};

pub(crate) const EARTH: f64 = 6_371_008.8;
const EXTENT: f64 = 8192.;
/// Vec4s of `Bent` in executor.ts.
const NUMBERS: usize = 15 * 4;
/// The largest picture of the ground, in heights of the view. The regions of the executor get coarser with it.
const LARGEST: f64 = 24.;
/// The most cells that a ray crosses.
const CELLS: usize = 4096;

type V = [f64; 3];

fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The camera of a globe. Its space has the center of the view as its origin, x to the right of the view, y to its top
/// and z up from the ground, in output pixels.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Eye {
    /// The center of the view, as parts of the world for the flat map, and the sine and cosine of its latitude.
    center: [f64; 2],
    lat: [f64; 2],
    /// Those of the bearing, as `Transform` has them.
    turn: [f64; 2],
    /// The sine and the cosine of the pitch.
    pitch: [f64; 2],
    half: [f64; 2],
    radius: f64,
    distance: f64,
    world: f64,
    globeness: f64,
    ratio: f64,
}

impl Eye {
    pub(crate) fn new(view: &View, warp: &crate::reproject::Warp) -> Self {
        Self::tilted(view, warp.globeness(), warp.tilt().map_or([0., 1.], |t| t.0))
    }

    /// The same with the sine and the cosine of the pitch.
    pub(super) fn tilted(view: &View, globeness: f64, pitch: [f64; 2]) -> Self {
        let (_, radius, distance, _) = crate::reproject::Warp::globe_projection(view, globeness, 0.);
        let ratio = view.pixel_ratio;
        let world = 512. * 2f64.powf(view.zoom) * ratio;
        let lat = view.center[1].clamp(-crate::tile::MAX_LAT, crate::tile::MAX_LAT);
        let (sin, cos) = view.center[1].clamp(-90., 90.).to_radians().sin_cos();
        let (turn_sin, turn_cos) = (-view.bearing.to_radians()).sin_cos();
        Self {
            center: [mercator_x(view.center[0]), crate::tile::mercator_y(lat)],
            lat: [sin, cos],
            turn: [turn_sin, turn_cos],
            pitch,
            half: [view.width, view.height].map(|n| (f64::from(n) * ratio).round() / 2.),
            radius: radius * ratio,
            distance: distance * ratio,
            world,
            globeness: if globeness >= 0.9999 { 1. } else { globeness },
            ratio,
        }
    }

    /// Output pixels of a meter upwards.
    pub(crate) fn meter(&self) -> f64 {
        self.radius / EARTH
    }

    fn turned(&self, east: f64, north: f64) -> [f64; 2] {
        let [s, c] = self.turn;
        [east * c + north * s, north * c - east * s]
    }

    fn unturned(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [s, c] = self.turn;
        [x * c - y * s, x * s + y * c]
    }

    /// What all points of a column of a grid share: its longitude as a part of the world, and the sine and cosine of the
    /// angle from the center.
    fn column(&self, x: f64) -> V {
        let (sin, cos) = ((x - self.center[0]) * TAU).sin_cos();
        [x, sin, cos]
    }

    /// The same for a row: its part of the world, and the sine and cosine of the latitude.
    fn row(&self, y: f64) -> V {
        let t = (1. - 2. * y) * TAU / 2.;
        [y, t.tanh(), 1. / t.cosh()]
    }

    fn round(&self, [_, sin_lng, cos_lng]: V, [_, sin, cos]: V, height: f64) -> V {
        let [sin_c, cos_c] = self.lat;
        let grow = 1. + height / EARTH;
        let [x, y] = self.turned(cos * sin_lng * grow, (sin * cos_c - cos * sin_c * cos_lng) * grow);
        [x, y, (sin * sin_c + cos * cos_c * cos_lng) * grow - 1.].map(|v| v * self.radius)
    }

    fn flat(&self, m: [f64; 2], height: f64) -> V {
        let [x, y] = self.turned((m[0] - self.center[0]) * self.world, (self.center[1] - m[1]) * self.world);
        [x, y, height * self.meter()]
    }

    /// Where a point (world = 1) at a height in meters is.
    fn at(&self, m: [f64; 2], height: f64) -> V {
        self.meet(self.column(m[0]), self.row(m[1]), height)
    }

    /// The same where a column and a row meet.
    fn meet(&self, column: V, row: V, height: f64) -> V {
        let round = self.round(column, row, height);
        if self.globeness == 1. {
            return round;
        }
        let flat = self.flat([column[0], row[0]], height);
        std::array::from_fn(|i| flat[i] + (round[i] - flat[i]) * self.globeness)
    }

    /// The point and the height of a place if the ground were that of a sphere.
    fn on_sphere(&self, p: V) -> ([f64; 2], f64) {
        let [e, n] = self.unturned([p[0], p[1]]).map(|v| v / self.radius);
        let u = p[2] / self.radius + 1.;
        let [sin_c, cos_c] = self.lat;
        let length = (e * e + n * n + u * u).sqrt();
        let sin = ((n * cos_c + u * sin_c) / length).clamp(-1. + 1e-15, 1. - 1e-15);
        let lng = e.atan2(u * cos_c - n * sin_c);
        ([self.center[0] + lng / TAU, 0.5 - sin.atanh() / TAU], (length - 1.) * EARTH)
    }

    fn on_plane(&self, p: V) -> ([f64; 2], f64) {
        let [e, n] = self.unturned([p[0], p[1]]);
        ([self.center[0] + e / self.world, self.center[1] - n / self.world], p[2] / self.meter())
    }

    /// The point and the height of a place, by Newton's method in a transition. `near` is a guess.
    fn ground(&self, p: V, near: Option<([f64; 2], f64)>) -> Option<([f64; 2], f64)> {
        if self.globeness == 1. {
            return Some(self.on_sphere(p));
        }
        let (mut m, mut h) =
            near.unwrap_or_else(|| if self.globeness > 0.5 { self.on_sphere(p) } else { self.on_plane(p) });
        for _ in 0..12 {
            let here = self.at(m, h);
            let off: V = std::array::from_fn(|i| p[i] - here[i]);
            if dot(off, off) < 1e-6 {
                return Some((m, h));
            }
            // Steps of about a pixel.
            let step = [1. / self.world, 1. / self.world, 1. / self.meter()];
            let column = |to: V| -> V { std::array::from_fn(|i| to[i] - here[i]) };
            let a = column(self.at([m[0] + step[0], m[1]], h));
            let b = column(self.at([m[0], m[1] + step[1]], h));
            let c = column(self.at(m, h + step[2]));
            let cross =
                |a: V, b: V| -> V { [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]] };
            let det = dot(a, cross(b, c));
            if det.abs() < 1e-12 {
                return None;
            }
            m[0] += dot(off, cross(b, c)) / det * step[0];
            m[1] += dot(a, cross(off, c)) / det * step[1];
            h += dot(a, cross(b, off)) / det * step[2];
            if !(m[0].is_finite() && m[1].is_finite() && h.is_finite()) || (m[0] - self.center[0]).abs() > 1. {
                return None;
            }
        }
        None
    }

    /// The output pixel and the distance from the camera, which looks at a point `focus` pixels above the center.
    fn project(&self, [x, y, z]: V, focus: f64) -> ([f64; 2], f64) {
        let ([sin, cos], z) = (self.pitch, z - focus);
        let w = self.distance + y * sin - z * cos;
        let s = self.distance / w;
        ([self.half[0] + x * s, self.half[1] - (y * cos + z * sin) * s], w)
    }

    /// The places that a pixel shows: the first one, and the way for each pixel of distance.
    fn ray(&self, pixel: [f64; 2], focus: f64) -> [V; 2] {
        let [sin, cos] = self.pitch;
        let (u, v) = ((pixel[0] - self.half[0]) / self.distance, (self.half[1] - pixel[1]) / self.distance);
        let d = self.distance;
        [[0., -d * sin, focus + d * cos], [u, v * cos + sin, v * sin - cos]]
    }

    /// The distances between which a ray is at a height or below it, on a sphere and on a plane.
    fn below(&self, [from, way]: [V; 2], height: f64) -> [Option<[f64; 2]>; 2] {
        let from_middle = [from[0], from[1], from[2] + self.radius];
        let r = self.radius * (1. + height / EARTH);
        let (a, b, c) = (dot(way, way), dot(from_middle, way), dot(from_middle, from_middle) - r * r);
        let root = b * b - a * c;
        let sphere = (root >= 0.).then(|| [-b - root.sqrt(), -b + root.sqrt()].map(|v| v / a));
        let plane = (way[2] < 0.).then(|| [(height * self.meter() - from[2]) / way[2], f64::INFINITY]);
        [sphere, plane]
    }

    /// The points of the ground, as parts of the world, that the camera shows at the ends of a range of heights, if it
    /// looks at one of a height in meters.
    pub(crate) fn shown(&self, heights: [f64; 2], focus: f64) -> Vec<[f64; 2]> {
        let mut points = Vec::new();
        const STEPS: i32 = 12;
        for (i, j) in (0..=STEPS).flat_map(|i| (0..=STEPS).map(move |j| (i, j))) {
            let pixel = |k: i32, half: f64| f64::from(k) / f64::from(STEPS) * 2. * half;
            let ray = self.ray([pixel(i, self.half[0]), pixel(j, self.half[1])], focus * self.meter());
            for [sphere, plane] in heights.map(|height| self.below(ray, height)) {
                let at = |w: f64| -> V { std::array::from_fn(|i| ray[0][i] + ray[1][i] * w) };
                if let Some([w, _]) = sphere.filter(|w| w[0] > 0.) {
                    points.push(self.on_sphere(at(w)).0);
                }
                if let Some([w, _]) = plane.filter(|w| self.globeness < 1. && w[0] > 0.) {
                    points.push(self.on_plane(at(w)).0);
                }
            }
        }
        points.retain(|m| (m[0] - self.center[0]).abs() <= 0.5);
        points
    }

    /// By how many pixels the picture of a globe without heights, as the camera shows it, has to be larger than the
    /// view on the left, at the top, on the right and at the bottom to have all ground between two heights in meters.
    /// It cannot have what is behind its horizon.
    pub(super) fn more(&self, heights: [f64; 2], focus: f64) -> [f64; 4] {
        let [sin, cos] = self.pitch;
        let camera = [0., -self.distance * sin, self.distance * cos];
        let mut more = [0_f64; 4];
        for m in self.shown(heights, focus) {
            let p = self.at(m, 0.);
            let way: V = std::array::from_fn(|i| camera[i] - p[i]);
            let [east, north, up] = self.round(self.column(m[0]), self.row(m[1]), 0.);
            let behind = self.globeness > 0.2 && dot(way, [east, north, up + self.radius]) <= 0.;
            let ([x, y], w) = self.project(p, 0.);
            if behind || w < self.distance * 0.01 {
                continue;
            }
            for (most, over) in more.iter_mut().zip([-x, -y, x - 2. * self.half[0], y - 2. * self.half[1]]) {
                // Level ground needs nothing.
                *most = most.max((over - 1e-3).ceil());
            }
        }
        more
    }

    /// The height of the camera above a level that is where it looks at, in meters.
    pub(crate) fn altitude(&self) -> f64 {
        self.distance * self.pitch[1] / self.meter()
    }

    /// How much larger than the view its picture of the ground is, so that this has all that the camera shows of
    /// ground between two heights in meters. `None` if a camera above the center cannot see that.
    pub(super) fn reach(&self, [low, high]: [f64; 2], focus: f64) -> Option<Reach> {
        let mut points: Vec<V> = self.shown([low, high], focus).into_iter().map(|m| self.at(m, 0.)).collect();
        let focus = focus * self.meter();
        // The horizon, and the hills behind it.
        let [sin, cos] = self.pitch;
        let camera = [0., -self.distance * sin, focus + self.distance * cos + self.radius];
        let far = dot(camera, camera).sqrt();
        let up = camera.map(|v| v / far);
        let ahead = [0., up[2], -up[1]];
        let angle = (self.radius / far).min(1.).acos() + (1. / (1. + high.max(0.) / EARTH)).acos();
        for i in 0..96 {
            let (s, c) = (f64::from(i) / 96. * TAU).sin_cos();
            let side = [s, ahead[1] * c, ahead[2] * c];
            let p: V = std::array::from_fn(|i| (up[i] * angle.cos() + side[i] * angle.sin()) * self.radius);
            let p = [p[0], p[1], p[2] - self.radius];
            let (at, w) = self.project(p, focus);
            if w > 0. && (0..2).all(|i| (at[i] - self.half[i]).abs() < self.half[i] * 1.1) {
                points.push(p);
            }
        }
        let mut height = self.half[1] * 2.;
        while height <= self.half[1] * 2. * LARGEST {
            let distance = 1.5 * height;
            // In front of the horizon of the picture, with some room.
            let seen = points.iter().all(|p| {
                self.globeness < 0.2 || (p[2] + self.radius) * (distance + self.radius) >= self.radius * self.radius
            });
            let on = |p: &V| [p[0], -p[1]].map(|v| v * distance / (distance - p[2]));
            let far = points.iter().map(on).fold([0_f64; 2], |a, p| [a[0].max(p[0].abs()), a[1].max(p[1].abs())]);
            if seen && far[1] <= height / 2. {
                let margin = [(far[0] - self.half[0]).max(0.).ceil(), ((height / 2.) - self.half[1]).ceil()];
                let middle = [0, 1].map(|i| self.half[i] + margin[i]);
                let (low, high) =
                    points.iter().map(on).fold(([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]), |(a, b), p| {
                        ([a[0].min(p[0]), a[1].min(p[1])], [b[0].max(p[0]), b[1].max(p[1])])
                    });
                let corner = |x: f64, y: f64| [x + middle[0], y + middle[1]];
                let corners = vec![
                    corner(low[0], low[1]),
                    corner(high[0], low[1]),
                    corner(high[0], high[1]),
                    corner(low[0], high[1]),
                ];
                return Some(Reach { margin, corners });
            }
            height *= 1.1;
        }
        None
    }
}

/// The ground of a frame: the camera, the picture and the grids.
pub(crate) struct Bent {
    eye: Eye,
    near: Arc<HeightField>,
    /// With the cells that it leaves to the near grid.
    far: Option<(Arc<HeightField>, [usize; 4])>,
    /// The height at the center in meters.
    focus: f64,
    /// Of the picture: the distance of its camera, and what it has more on each side.
    above: f64,
    margin: [f64; 2],
    heights: [f64; 2],
    pub(super) reach: Reach,
    /// For the picture of the CPU, which is already tilted: how many more output pixels than the view it has on the
    /// left, at the top, on the right and at the bottom.
    tilted: Option<[f64; 4]>,
}

#[cfg(feature = "cpu")]
/// Finds what is right above or below the ground at sea level, which is what the picture has there.
pub(super) struct Places {
    middle: f64,
    /// The point of the picture with the center of the view.
    center: [f64; 2],
    /// The camera and, for the distance of the center, the way from there to the middle of the row. Both are only
    /// northwards and up, since a row only changes the way to the side.
    from: [f64; 2],
    way: [f64; 2],
    radius: f64,
    distance: f64,
    pitch: [f64; 2],
}

#[cfg(feature = "cpu")]
impl super::software::Places for Places {
    fn places<const N: usize>(&self, x: usize, near: &[f32], [xs, ys]: &mut [[f32; N]; 2]) {
        let first = x as f64 + 0.5 - self.middle;
        for (i, ((near, to_x), to_y)) in near.iter().zip(xs).zip(ys).enumerate() {
            [*to_x, *to_y] = self.place(first + i as f64, f64::from(*near)).map(|v| v as f32);
        }
    }
}

#[cfg(feature = "cpu")]
impl Places {
    /// That of a point `side` pixels to the right of the middle.
    #[inline(always)]
    fn place(&self, side: f64, near: f64) -> [f64; 2] {
        let Self { center, from, way, radius, distance, pitch: [sin, cos], .. } = *self;
        let (per_radius, least) = (1. / radius, distance * 0.01);
        let far = 1. / near;
        let p = [side * far, from[0] + way[0] * far, from[1] + way[1] * far];
        // Scale the place to the radius of the globe. Near the center of the view, that is the difference of two
        // large numbers, so only compute how far the scale is from 1.
        let t = (2. * p[2] + dot(p, p) * per_radius) * per_radius;
        let s = (1. + t).sqrt();
        let e = -t / (s * (1. + s));
        let [px, py, pz] = [p[0] + p[0] * e, p[1] + p[1] * e, p[2] + (p[2] + radius) * e];
        let w = distance + py * sin - pz * cos;
        let scale = if w > least { distance / w } else { f64::NAN };
        [center[0] + px * scale, center[1] - (py * cos + pz * sin) * scale]
    }

    /// The row in the picture of a point `x` pixels from the left.
    pub(super) fn row(&self, x: f64, near: f64) -> f64 {
        self.place(x - self.middle, near)[1]
    }
}

impl std::fmt::Debug for Bent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bent").field("eye", &self.eye).finish_non_exhaustive()
    }
}

type Far = (Arc<HeightField>, [usize; 4]);

impl Bent {
    /// `None` if one picture cannot have all that the camera shows, which is only so far above a tilted globe that
    /// heights are hardly to be seen.
    pub(super) fn new(eye: Eye, near: &Arc<HeightField>, far: Option<&Far>) -> Option<Self> {
        Self::with_picture(eye, near, far, None)
    }

    pub(super) fn with_picture(
        eye: Eye,
        near: &Arc<HeightField>,
        far: Option<&Far>,
        tilted: Option<[f64; 4]>,
    ) -> Option<Self> {
        let focus = near.sample(eye.center);
        let ranges = std::iter::once(near.range).chain(far.map(|(grid, _)| grid.range));
        let heights = ranges.fold([0_f64; 2], |[low, high], [lo, hi]| [low.min(lo), high.max(hi)]);
        let reach =
            if tilted.is_some() { Reach { margin: [0.; 2], corners: Vec::new() } } else { eye.reach(heights, focus)? };
        let above = 3. * (eye.half[1] + reach.margin[1]);
        let (near, far, margin) = (Arc::clone(near), far.cloned(), reach.margin);
        Some(Self { eye, near, far, focus, above, margin, heights, reach, tilted })
    }

    /// Whether `new` makes the same of these.
    pub(super) fn is_of(&self, eye: &Eye, near: &Arc<HeightField>, far: Option<&Far>) -> bool {
        let same = match (&self.far, far) {
            (Some((a, skip)), Some((b, other))) => Arc::ptr_eq(a, b) && skip == other,
            (a, b) => a.is_none() && b.is_none(),
        };
        same && Arc::ptr_eq(&self.near, near) && self.eye == *eye
    }

    #[cfg(feature = "cpu")]
    /// `more` of a picture that is already tilted.
    pub(super) fn tilted(&self) -> Option<[f64; 4]> {
        self.tilted
    }

    /// The height of the camera's aim in radii of the globe.
    pub(super) fn focus(&self) -> f64 {
        self.focus / EARTH
    }

    fn lift(&self) -> f64 {
        self.focus * self.eye.meter()
    }

    fn grid(&self, m: [f64; 2]) -> &HeightField {
        match &self.far {
            Some((far, _)) if !self.near.covers(m) && far.covers(m) => far,
            _ => &self.near,
        }
    }

    fn place(&self, m: [f64; 2]) -> Option<([f64; 2], f64)> {
        self.place_at(m, 0., false)
    }

    fn place_at(&self, m: [f64; 2], height_m: f64, absolute: bool) -> Option<([f64; 2], f64)> {
        let base = if absolute { 0. } else { self.grid(m).sample(m) };
        let place = self.eye.project(self.eye.at(m, base + height_m), self.lift());
        (place.1 > self.eye.distance * 0.01).then_some(place)
    }

    /// NaN behind the camera.
    pub(super) fn screen(&self, m: [f64; 2]) -> [f64; 2] {
        self.place(m).map_or([f64::NAN; 2], |(at, _)| at)
    }

    /// How large something looks, compared with the center of the view.
    pub(super) fn size(&self, m: [f64; 2]) -> f64 {
        self.place(m).map_or(0., |(_, w)| self.eye.distance / w)
    }

    /// `Warp::globe_pitched_correction`.
    pub(super) fn correction(&self, m: [f64; 2]) -> f64 {
        let grow = ((1. - 2. * m[1]) * TAU / 2.).cosh() * self.eye.lat[1].max(1e-6);
        1. + (grow - 1.) * self.eye.globeness
    }

    /// Whether the ground hides what stands at a point. Outside the view, nothing in front of the horizon is hidden.
    pub(super) fn hides(&self, m: [f64; 2]) -> bool {
        self.hides_at(m, 0., false)
    }

    pub(super) fn project_elevated(&self, m: [f64; 2], height_m: f64, absolute: bool) -> ([f64; 2], f64, bool, f64) {
        let Some((at, w)) = self.place_at(m, height_m, absolute) else {
            return ([f64::NAN; 2], 0., true, self.correction(m));
        };
        let occluded = self.hides_at(m, height_m, absolute);
        (at, self.eye.distance / w, occluded, self.correction(m))
    }

    fn hides_at(&self, m: [f64; 2], height_m: f64, absolute: bool) -> bool {
        // The other side of the world has another copy.
        if (m[0] - self.eye.center[0]).abs() > 0.5 {
            return true;
        }
        let Some((_, w)) = self.place_at(m, height_m, absolute) else { return true };
        let eye = &self.eye;
        let up = RAISE * eye.ratio * w / eye.distance / eye.meter();
        let base = if absolute { 0. } else { self.grid(m).sample(m) };
        let from = eye.at(m, base + height_m + up);
        let (at, w) = eye.project(from, self.lift());
        if w <= eye.distance * 0.01 {
            return true;
        }
        let ray = eye.ray(at, self.lift());
        // A globe hides at least what is behind its lowest ground.
        if eye.globeness == 1. && eye.below(ray, self.heights[0] - 1.)[0].is_some_and(|[near, _]| 0. < near && near < w)
        {
            return true;
        }
        let way = ray[1];
        let outside = (0..2).any(|i| (at[i] - eye.half[i]).abs() > eye.half[i]);
        let mut near = Some((m, 0.));
        let mut left = w;
        for _ in 0..CELLS {
            let grid = self.grid(near.map_or(m, |n| n.0));
            left -= self.step(grid);
            if left <= 0. {
                return false;
            }
            let p = std::array::from_fn(|i| from[i] - way[i] * (w - left));
            near = eye.ground(p, near);
            let Some((m, height)) = near else { return false };
            if height > self.heights[1] {
                return false;
            }
            // Only the globe itself hides something outside the view, for which the grids may have no heights.
            if height < if outside { self.heights[0].min(0.) - 1. } else { self.grid(m).sample(m) } {
                return true;
            }
        }
        false
    }

    /// Half a cell in output pixels.
    fn step(&self, grid: &HeightField) -> f64 {
        (grid.cells()[0] * self.eye.world / 2.).max(0.5)
    }

    /// The first point of the ground that a pixel shows, and its distance from the camera.
    pub(crate) fn pick(&self, pixel: [f64; 2]) -> Option<([f64; 2], f64)> {
        let eye = &self.eye;
        let ray = eye.ray(pixel, self.lift());
        let kinds = |height: f64| {
            let [sphere, plane] = eye.below(ray, height);
            [sphere, plane.filter(|_| eye.globeness < 1.)]
        };
        let [low, high] = self.heights.map(kinds);
        let start = high.into_iter().flatten().map(|v| v[0]).fold(f64::INFINITY, f64::min).max(eye.distance * 0.01);
        // Below the lowest ground, or out of the highest again.
        let ends = [low[0].map(|v| v[0]).or(high[0].map(|v| v[1])), low[1].map(|v| v[0])];
        let end = ends.into_iter().flatten().fold(f64::NEG_INFINITY, f64::max) + 1.;
        let place = |w: f64| -> V { std::array::from_fn(|i| ray[0][i] + ray[1][i] * w) };
        let mut near = None;
        let above = |w: f64, near: &mut Option<([f64; 2], f64)>| {
            *near = eye.ground(place(w), *near).or_else(|| eye.ground(place(w), None));
            near.map(|(m, height)| height - self.grid(m).sample(m))
        };
        if start > end {
            return None;
        }
        let (mut last, mut w) = (start, start);
        loop {
            if above(w, &mut near)? <= 0. {
                let (mut a, mut b) = (last, w);
                for _ in 0..40 {
                    let middle = (a + b) / 2.;
                    if above(middle, &mut near)? <= 0. { b = middle } else { a = middle }
                }
                above(b, &mut near)?;
                return near.filter(|(m, _)| (m[0] - eye.center[0]).abs() <= 0.5).map(|(m, _)| (m, b));
            }
            if w >= end {
                return None;
            }
            last = w;
            w += self.step(self.grid(near?.0)).max(w / eye.distance / 2.).max((end - start) / CELLS as f64);
            w = w.min(end);
        }
    }

    /// The same as the depth of a building there.
    pub(crate) fn depth(&self, w: f64) -> f64 {
        1. - 0.01 * self.eye.distance / w
    }

    /// The pixel in the picture of the ground.
    pub(crate) fn in_picture(&self, m: [f64; 2]) -> [f64; 2] {
        if let Some([left, top, ..]) = self.tilted {
            let [x, y] = self.eye.project(self.eye.at(m, 0.), 0.).0;
            return [x + left, y + top];
        }
        let [x, y, z] = self.eye.at(m, 0.);
        let s = self.above / (self.above - z);
        [self.eye.half[0] + self.margin[0] + x * s, self.eye.half[1] + self.margin[1] - y * s]
    }

    /// The triangles of the ground for the camera, whose corners are the pixels from the middle of the view to the
    /// right and down and the distance, the same at sea level, where the picture shows them, and the light.
    fn surface(&self, mut emit: impl FnMut([[f64; 7]; 3])) {
        let eye = &self.eye;
        let [sin, cos] = eye.pitch;
        let camera = |[x, y, z]: V, focus: f64| {
            let z = z - focus;
            [x, -y * cos - z * sin, eye.distance + y * sin - z * cos]
        };
        let grids = std::iter::once((&self.near, None)).chain(self.far.as_ref().map(|(g, skip)| (g, Some(*skip))));
        for (grid, skip) in grids {
            let clamped = |x: f64| x.clamp(eye.center[0] - 0.5, eye.center[0] + 0.5);
            let columns: Vec<V> = (0..grid.size[0]).map(|x| eye.column(clamped(grid.point(x, 0)[0]))).collect();
            let rows: Vec<V> = (0..grid.size[1]).map(|y| eye.row(grid.point(0, y)[1])).collect();
            let point = |x: usize, y: usize| {
                let (column, row) = (columns[x], rows[y]);
                let [u, v, w] = camera(eye.meet(column, row, grid.z(x, y)), self.lift());
                let [a, b, c] = camera(eye.meet(column, row, 0.), 0.);
                let [dx, dy] = grid.cells().map(|step| step * EARTH * TAU * row[2]);
                [u, v, w, a, b, c, grid.light(x, y, dx, dy)]
            };
            grid.triangles(skip, point, &mut emit);
        }
    }

    #[cfg(feature = "cpu")]
    /// Stream clipped vertices to the software rasterizer. The source picture
    /// has the same pitch at sea level. Carry its homogeneous coordinates
    /// through clipping and perspective interpolation, including at transitions.
    pub(super) fn triangles(&self, mut emit: impl FnMut([f32; 3], [f64; 5])) {
        let eye = &self.eye;
        self.surface(|tri| {
            super::camera::project(tri, eye.half, eye.distance, false, |pos, [_, _, w, u, v, q, light]| {
                emit(pos, [u * eye.distance / w, v * eye.distance / w, q / w, light / w, 1. / w]);
            });
        });
    }

    /// By how many pixels the picture of the globe without heights, as the camera shows it, has to be larger than the
    /// view on the left, at the top, on the right and at the bottom for all the ground that shows. It cannot have what
    /// is behind its horizon.
    pub(super) fn more(&self) -> [f64; 4] {
        let mut beyond = super::terrain::Beyond::new(self.eye.half, self.eye.distance);
        self.surface(|tri| beyond.add(tri.map(|[x, y, w, a, b, q, _]| [x, y, w, a, b, q])));
        beyond.more()
    }

    #[cfg(feature = "cpu")]
    /// The places in the picture of the pixels of a row, unless the globe is in its transition.
    pub(super) fn places(&self, y: f64) -> Option<Places> {
        let eye = &self.eye;
        let ([sin, cos], d) = (eye.pitch, eye.distance);
        let [left, top, ..] = self.tilted.filter(|_| eye.globeness == 1.)?;
        let [from, way] = eye.ray([eye.half[0], y], self.lift());
        Some(Places {
            middle: eye.half[0],
            center: [eye.half[0] + left, eye.half[1] + top],
            from: [from[1], from[2]],
            way: [way[1], way[2]].map(|v| v * d),
            radius: eye.radius,
            distance: d,
            pitch: [sin, cos],
        })
    }

    /// Runs of the indices of the blocks that may show.
    pub(super) fn pieces(&self, level: usize) -> Vec<[usize; 2]> {
        let (grid, skip) = match &self.far {
            Some((far, skip)) if level == 1 => (far, Some(*skip)),
            _ => (&self.near, None),
        };
        let eye = &self.eye;
        let mut runs: Vec<[usize; 2]> = Vec::new();
        let mut first = 0;
        for (start, end, heights, count) in grid.parts() {
            let skipped =
                skip.is_some_and(|[x0, y0, x1, y1]| (x0..x1).contains(&start[0]) && (y0..y1).contains(&start[1]));
            let angle = grid.cells()[0] * (end[0] - start[0]).max(end[1] - start[1]) as f64 * TAU;
            let shows = || {
                if angle > 0.3 {
                    return true;
                }
                // The middle of a block is farther out than its corners.
                let slack = eye.radius * angle * angle + 2.;
                let mut outside = 31u8;
                for i in [start[0], end[0]] {
                    for j in [start[1], end[1]] {
                        for h in heights {
                            let [x, y, z] = eye.at(grid.point(i, j), h);
                            let ([sin, cos], z) = (eye.pitch, z - self.lift());
                            let w = eye.distance + y * sin - z * cos;
                            let v = y * cos + z * sin;
                            let edge = [0, 1].map(|i| eye.half[i] / eye.distance * w + slack * 2.);
                            let mut mask = u8::from(w < -slack);
                            mask |= u8::from(x < -edge[0]) << 1;
                            mask |= u8::from(x > edge[0]) << 2;
                            mask |= u8::from(v < -edge[1]) << 3;
                            mask |= u8::from(v > edge[1]) << 4;
                            outside &= mask;
                        }
                    }
                }
                outside == 0
            };
            if !skipped && shows() {
                match runs.last_mut() {
                    Some([start, len]) if *start + *len == first => *len += count,
                    _ => runs.push([first, count]),
                }
            }
            first += count;
        }
        let caps = grid.index_count() - first;
        if caps > 0 {
            runs.push([first, caps]);
        }
        runs
    }

    /// `Bent` in executor.ts. All is relative to the middle of a tile near the center, as 32 bits are few.
    pub(super) fn numbers(&self) -> Vec<f32> {
        let eye = &self.eye;
        let z = (eye.world / eye.ratio / 512.).log2().round().clamp(0., 22.) as u8;
        let count = 2f64.powi(z.into());
        let middle = eye.center.map(|v| ((v * count).floor() + 0.5) / count);
        let unit = 1. / count / EXTENT;
        let t = (1. - 2. * middle[1]) * TAU / 2.;
        let (sin_t, cos_t) = (t.tanh(), 1. / t.cosh());
        let (sin_l, cos_l) = ((middle[0] - eye.center[0]) * TAU).sin_cos();
        let [sin_c, cos_c] = eye.lat;
        // [east, north, up] at the center, for the axes of the frame of the tile, as in `GlobeCamera::axes`.
        let e = [cos_l, 0., sin_l];
        let n = [sin_l * sin_c, cos_c, -cos_l * sin_c];
        let u = [-sin_l * cos_c, sin_c, cos_l * cos_c];
        let ([s, c], g) = (eye.turn, eye.globeness);
        let rows: [V; 3] =
            [std::array::from_fn(|i| e[i] * c + n[i] * s), std::array::from_fn(|i| n[i] * c - e[i] * s), u];
        let mut out: Vec<f64> = Vec::with_capacity(NUMBERS);
        for (row, offset) in rows.iter().zip(eye.round(eye.column(middle[0]), eye.row(middle[1]), 0.)) {
            out.extend(row.map(|v| v * eye.radius * g));
            out.push(offset * g);
        }
        // The flat map.
        let px = unit * eye.world * (1. - g);
        let [ax, ay] = eye.turned(px, 0.);
        let [bx, by] = eye.turned(0., -px);
        let [tx, ty, _] = eye.flat(middle, 0.).map(|v| v * (1. - g));
        out.extend([ax, bx, tx, eye.meter() * (1. - g)]);
        out.extend([ay, by, ty, 1. / EARTH]);
        out.extend([unit * TAU, sin_t, cos_t, self.lift()]);
        out.extend([eye.pitch[0], eye.pitch[1], eye.distance, eye.distance * 0.01]);
        out.extend([eye.half[0], eye.half[1], self.margin[0], self.margin[1]]);
        let units = |x: f64, i: usize| (x - middle[i]) / unit;
        out.extend([self.above, RAISE * eye.ratio, units(eye.center[0] - 0.5, 0), units(eye.center[0] + 0.5, 0)]);
        for grid in [&self.near, self.far.as_ref().map_or(&self.near, |far| &far.0)] {
            let [x, y] = grid.point(0, 0);
            let [cx, cy] = grid.size.map(|n| n as f64);
            out.extend([units(x, 0), units(y, 1), grid.cells()[0] / unit, grid.cells()[1] / unit]);
            out.extend([cx, cy, f64::from(u8::from(self.far.is_some())), 0.]);
        }
        // From pixels of the picture on a flat map to units of the tile.
        let k = 1. / (eye.world * unit);
        out.extend([c * k, s * k, -s * k, c * k]);
        // The globe hides its other side. At high zooms that is far away from the view.
        let radius = if g > 0.2 && eye.radius < 1e5 { eye.radius } else { 0. };
        out.extend([units(eye.center[0], 0), units(eye.center[1], 1), eye.meter(), radius]);
        debug_assert_eq!(out.len(), NUMBERS);
        out.into_iter().map(|v| v as f32).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{render::globe::GlobeCamera, reproject::Warp, tile::RenderTile, tile::TileId};

    const VIEWS: [([f64; 2], f64, f64, f64, f64); 6] = [
        // The center, the zoom, the bearing, the globeness and the pitch.
        ([138.73, 35.36], 10., 0., 1., 60.),
        ([138.73, 35.36], 5., 40., 1., 45.),
        ([-179.9, -60.], 7.3, 200., 1., 30.),
        ([10., 80.], 4., 10., 1., 0.),
        ([20., 47.], 11.4, -30., 0.5, 55.),
        ([20., 47.], 12., 15., 0.02, 40.),
    ];

    fn view((center, zoom, bearing, ..): ([f64; 2], f64, f64, f64, f64)) -> View {
        View { center, zoom, bearing, width: 401, height: 300, pixel_ratio: 2., margin: 0, tiled: false }
    }

    /// Ground around the center, with hills that are so many pixels high.
    fn hills(eye: &Eye, pixels: f64) -> Arc<HeightField> {
        const SIDE: usize = 65;
        // Whole tiles of a grid, so that the corner is exact.
        let step = 2f64.powi(-((eye.world / 1024.).log2().ceil() as i32) - 5);
        let origin = eye.center.map(|v| (v / step).round() * step - step * (SIDE / 2) as f64);
        let origin = [origin[0], origin[1].clamp(0., 1. - step * (SIDE - 1) as f64)];
        let height =
            |i: usize| pixels / eye.meter() * ((i % SIDE) as f64 * 0.9).sin() * ((i / SIDE) as f64 * 0.7).cos();
        let samples = (0..SIDE * SIDE).map(|i| height(i) as f32).collect();
        Arc::new(HeightField::on([origin, [step; 2]], [SIDE; 2], samples).with_poles())
    }

    fn near(a: [f64; 2], b: [f64; 2], within: f64) -> bool {
        (a[0] - b[0]).hypot(a[1] - b[1]) < within
    }

    /// Points around the center of the view.
    fn around(eye: &Eye) -> impl Iterator<Item = [f64; 2]> + '_ {
        let at = |i: i32, k: usize| (eye.center[k] + f64::from(i) * 60. / eye.world).clamp(0., 1.);
        (-4..=4).flat_map(move |i| (-4..=4).map(move |j| [eye.center[0] + f64::from(i) * 60. / eye.world, at(j, 1)]))
    }

    #[test]
    fn level_ground_is_where_the_globe_is() {
        for of in VIEWS {
            let view = view(of);
            let (warp, _) = Warp::new_tilted_globe(&view, of.3, of.4);
            let eye = Eye::new(&view, &warp);
            for m in around(&eye) {
                let (at, _) = eye.project(eye.at(m, 0.), 0.);
                let there = warp.world_to_screen(m);
                assert!(near(at, there, 0.01), "{of:?} {m:?}: {at:?} and {there:?}");
                let (back, height) = eye.ground(eye.at(m, 3. / eye.meter()), None).unwrap();
                assert!(near(back.map(|v| v * eye.world), m.map(|v| v * eye.world), 0.01), "{of:?}");
                assert!((height * eye.meter() - 3.).abs() < 0.01);
            }
        }
    }

    #[test]
    fn buildings_stand_on_the_same_ground() {
        for of in VIEWS {
            let view = view(of);
            let (warp, _) = Warp::new_tilted_globe(&view, of.3, of.4);
            let bent = Bent::new(Eye::new(&view, &warp), &hills(&Eye::new(&view, &warp), 20.), None).unwrap();
            let mut camera = GlobeCamera::new(&view, &warp);
            camera.aim(bent.focus());
            let z = view.zoom.floor() as u8;
            let count = f64::from(1u32 << z);
            let [x, y] = bent.eye.center.map(|v| (v * count).floor());
            let tile = RenderTile { overscaled_z: z, wrap: 0, canonical: TileId { z, x: x as u32, y: y as u32 } };
            let corner = camera.flat.world_to_screen([x, y].map(|v| v / count * camera.flat.world_size));
            let side = camera.flat.world_to_screen([(x + 1.) / count, y / count].map(|v| v * camera.flat.world_size));
            let length = (side[0] - corner[0]).hypot(side[1] - corner[1]);
            let place = crate::render::globe::Place {
                numbers: camera.numbers(&tile, [0.; 2]),
                turn: [(side[0] - corner[0]) / length, (side[1] - corner[1]) / length],
                to_screen: [length / EXTENT, length / EXTENT, corner[0], corner[1]],
            };
            for m in around(&bent.eye) {
                let p = [(m[0] * count - x) * EXTENT, (m[1] * count - y) * EXTENT];
                let height = bent.grid(m).sample(m);
                let Some(([u, v, _, w, ..], _)) = camera.raise(&place, p, height) else { continue };
                let there = bent.screen(m);
                assert!(near([u / w, v / w], there, 0.05), "{of:?}: {:?} and {there:?}", [u / w, v / w]);
                assert!((1. / w - bent.size(m)).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn the_picture_has_all_that_the_view_shows() {
        for of in VIEWS {
            let view = view(of);
            let (warp, _) = Warp::new_tilted_globe(&view, of.3, of.4);
            let eye = Eye::new(&view, &warp);
            let bent = Bent::new(eye.clone(), &hills(&eye, 25.), None).unwrap();
            let above = GlobeCamera::from_above(&view, &warp, &bent.reach);
            let size = above.flat.pixel_size();
            assert_eq!(size[0] as f64, 2. * (eye.half[0] + bent.margin[0]));
            let picture = Warp::from_above(&view, warp.globeness(), size);
            let mut found = 0;
            for (i, j) in (0..=20).flat_map(|i| (0..=20).map(move |j| (i, j))) {
                let pixel = [f64::from(i) / 10. * eye.half[0], f64::from(j) / 10. * eye.half[1]];
                let Some((m, w)) = bent.pick(pixel) else { continue };
                // The ray ends on the ground, which nothing hides.
                let (at, there) = eye.project(eye.at(m, bent.grid(m).sample(m)), bent.lift());
                assert!(near(at, pixel, 0.05) && (w - there).abs() < 0.05, "{of:?} {pixel:?} {at:?}");
                let on = bent.in_picture(m);
                assert!((0..2).all(|k| -0.5 <= on[k] && on[k] <= size[k] as f64 + 0.5), "{of:?} {on:?} {size:?}");
                assert!(near(on, picture.world_to_screen(m), 0.02), "{of:?}");
                found += 1;
            }
            assert!(found > 200, "{of:?} {found}");
        }
    }

    #[test]
    fn a_hill_hides_what_is_behind_it() {
        let of = VIEWS[0];
        let view = view(of);
        let (warp, _) = Warp::new_tilted_globe(&view, of.3, of.4);
        let eye = Eye::new(&view, &warp);
        let flat = hills(&eye, 0.);
        let level = Bent::new(eye.clone(), &flat, None).unwrap();
        let bumpy = Bent::new(eye.clone(), &hills(&eye, 40.), None).unwrap();
        let mut hidden = 0;
        for m in around(&eye) {
            assert!(!level.hides(m), "{m:?}");
            // The same as that a ray to the point above it ends elsewhere.
            let up = RAISE * eye.ratio / bumpy.size(m) / eye.meter();
            let (at, w) = eye.project(eye.at(m, bumpy.grid(m).sample(m) + up), bumpy.lift());
            if (0..2).any(|i| (at[i] - eye.half[i]).abs() > eye.half[i]) {
                continue;
            }
            let first = bumpy.pick(at).map_or(f64::INFINITY, |first| first.1);
            // Not where the ray only grazes a hill.
            if (w - first).abs() > 10. {
                assert_eq!(bumpy.hides(m), first < w, "{m:?} {w} {first}");
                hidden += i32::from(bumpy.hides(m));
            }
        }
        assert!(hidden > 3, "{hidden}");
        // Beyond the horizon, the globe itself does.
        assert!(level.hides([eye.center[0] + 0.3, eye.center[1]]));
        assert!(level.hides([eye.center[0] + 0.7, eye.center[1]]));
    }

    /// What the vertex shader does with the numbers.
    #[test]
    fn the_numbers_of_the_shader_give_the_same_places() {
        for of in VIEWS {
            let view = view(of);
            let (warp, _) = Warp::new_tilted_globe(&view, of.3, of.4);
            let eye = Eye::new(&view, &warp);
            let grid = hills(&eye, 25.);
            let bent = Bent::new(eye.clone(), &grid, None).unwrap();
            let n = bent.numbers();
            let v = |i: usize| -> [f32; 4] { std::array::from_fn(|k| n[i * 4 + k]) };
            for (i, j) in [(3, 5), (32, 32), (40, 20), (64, 64)] {
                let [x0, y0, dx, dy] = v(9);
                let u = [(x0 + dx * i as f32).clamp(v(8)[2], v(8)[3]), y0 + dy * j as f32];
                let m = grid.point(i, j);
                let h = grid.sample(m) as f32;
                let [rad, sin_t, cos_t, focus] = v(5);
                let (a, b) = (u[0] * rad / 2., -u[1] * rad / 2.);
                let s = b.sinh();
                let double = 2. * s * (1. + s * s).sqrt();
                let grow = 2. * s * s + sin_t * double;
                let c = cos_t / (1. + grow);
                let at = [
                    2. * a.sin() * a.cos() * c,
                    double * c * cos_t,
                    -cos_t * grow / (1. + grow) - 2. * a.sin() * a.sin() * c,
                ];
                let up = h * v(4)[3];
                let at = [at[0] * (1. + up), at[1] + (at[1] + sin_t) * up, at[2] + (at[2] + cos_t) * up];
                let row = |i: usize| v(i)[0] * at[0] + v(i)[1] * at[1] + v(i)[2] * at[2] + v(i)[3];
                let p = [
                    row(0) + v(3)[0] * u[0] + v(3)[1] * u[1] + v(3)[2],
                    row(1) + v(4)[0] * u[0] + v(4)[1] * u[1] + v(4)[2],
                    row(2) + v(3)[3] * h - focus,
                ];
                let [sin, cos, distance, _] = v(6);
                let w = distance + p[1] * sin - p[2] * cos;
                let [hx, hy, ..] = v(7);
                let shown = [hx + p[0] * distance / w, hy - (p[1] * cos + p[2] * sin) * distance / w];
                let there = bent.screen(m);
                let within = if near(there, eye.half, 2000.) { 0.05 } else { f64::INFINITY };
                assert!(near(shown.map(f64::from), there, within), "{of:?}: {shown:?} and {there:?}");
            }
            // From the pixels of the flat map to units of the reference tile.
            let above = GlobeCamera::from_above(&view, &warp, &bent.reach);
            let m = [eye.center[0] + 37. / eye.world, eye.center[1] - 21. / eye.world];
            let q = above.flat.world_to_screen(m.map(|v| v * above.flat.world_size));
            let q = [q[0] as f32 - v(7)[0] - v(7)[2], q[1] as f32 - v(7)[1] - v(7)[3]];
            let u = [v(13)[0] * q[0] + v(13)[1] * q[1] + v(14)[0], v(13)[2] * q[0] + v(13)[3] * q[1] + v(14)[1]];
            let cell = [(u[0] - v(9)[0]) / v(9)[2], (u[1] - v(9)[1]) / v(9)[3]].map(f64::from);
            let first = grid.point(0, 0);
            let there = [0, 1].map(|i| (m[i] - first[i]) / grid.cells()[i]);
            assert!(near(cell, there, 0.01), "{of:?}: {cell:?} and {there:?}");
        }
    }
}
