//! Globe atmosphere. The camera, light and optical constants follow
//! GL JS's draw_sky.ts and atmosphere.fragment.glsl (wwwtyro/glsl-atmosphere).
use super::light::{DEFAULT_POSITION, position as light_position};
use super::raster::{BitSet, Target};
use crate::expression::style::{Light, PaintTransition, RootProperties, Sky};
use crate::expression::{Environment, EvalContext, PropertyValue, Value};
use crate::transition::{AtmosphereKey, PaintTransitions};
use crate::{View, reproject::Warp};
use std::cell::RefCell;
use std::f32::consts::PI;
use std::sync::{Arc, Mutex, Weak};

pub(crate) struct Atmosphere {
    sky: RootProperties<Sky>,
    light: Option<RootProperties<Light>>,
    // By AtmosphereKey.
    timing: [PaintTransition; AtmosphereKey::COUNT],
}

const EARTH: f32 = 6_371_000.;
const AIR: f32 = EARTH + 100_000.;
const RAYLEIGH: [f32; 3] = [5.5e-6, 13e-6, 22.4e-6];
const MIE: f32 = 21e-6;
type Vec3 = [f32; 3];

/// The air as the camera sees it. Lengths are in meters, and `focal` is in output pixels.
pub(crate) struct Air {
    pub(crate) camera: Vec3,
    pub(crate) focal: f32,
    /// The direction towards the sun, with y up and z towards the camera.
    pub(crate) sun: Vec3,
    pub(crate) blend: f32,
    /// The sine and cosine of the angle from the axis of a tilted camera to the center of the globe. `sun`
    /// and `camera` are relative to the latter.
    pub(crate) tilt: Option<[f32; 2]>,
    /// The sine and cosine of the roll, which comes before the tilt on the way from the screen.
    pub(crate) roll: [f32; 2],
}

/// Undo the roll of a direction from the screen, whose y goes up.
fn upright([x, y, z]: Vec3, [s, c]: [f32; 2]) -> Vec3 {
    [x * c + y * s, y * c - x * s, z]
}

/// Turn around the x axis by an angle with this sine and cosine.
fn turn([x, y, z]: Vec3, [s, c]: [f32; 2]) -> Vec3 {
    [x, y * c - z * s, y * s + z * c]
}

/// Parse a `<property>-transition` of `sky` or `light` as the style VM does for layer paint.
pub(crate) fn parse_timing(value: &serde_json::Value) -> PaintTransition {
    let field = |name| value.get(name).and_then(serde_json::Value::as_f64).filter(|v| v.is_finite() && *v >= 0.);
    let mut timing = PaintTransition::default();
    timing.duration = field("duration");
    timing.delay = field("delay");
    timing
}

impl Atmosphere {
    pub(crate) fn rebind_state_defaults(&self, defaults: &crate::expression::GlobalState) -> Option<Self> {
        let sky = self.sky.rebind_state_defaults(defaults);
        let light = self.light.as_ref().and_then(|l| l.rebind_state_defaults(defaults));
        if sky.is_none() && light.is_none() {
            return None;
        }
        Some(Self::new(sky.unwrap_or_else(|| self.sky.clone()), light.or_else(|| self.light.clone()), self.timing))
    }

    pub fn new(
        sky: RootProperties<Sky>,
        light: Option<RootProperties<Light>>,
        timing: [PaintTransition; AtmosphereKey::COUNT],
    ) -> Self {
        Self { sky, light, timing }
    }

    pub(crate) fn timing(&self, key: AtmosphereKey) -> PaintTransition {
        self.timing[key as usize]
    }

    pub(crate) fn property(&self, key: AtmosphereKey) -> PropertyValue {
        let sky = |key| (self.sky.get(key), Value::Number(0.));
        let (value, default) = match key {
            AtmosphereKey::Blend => sky(Sky::AtmosphereBlend),
            AtmosphereKey::SkyColor => sky(Sky::SkyColor),
            AtmosphereKey::HorizonColor => sky(Sky::HorizonColor),
            AtmosphereKey::FogColor => sky(Sky::FogColor),
            AtmosphereKey::FogGroundBlend => sky(Sky::FogGroundBlend),
            AtmosphereKey::HorizonFogBlend => sky(Sky::HorizonFogBlend),
            AtmosphereKey::SkyHorizonBlend => sky(Sky::SkyHorizonBlend),
            AtmosphereKey::Sun => (
                self.light.as_ref().and_then(|light| light.get(Light::Position)),
                Value::Array(DEFAULT_POSITION.map(Value::Number).into()),
            ),
        };
        value.cloned().unwrap_or_else(|| default.into())
    }

    fn sun(&self, view: &View, pitch: Option<[f64; 2]>, roll: f64, env: &Environment<'_>, position: &Value) -> Vec3 {
        // The normalized sun direction is independent of the light distance.
        let property = |k| self.light.as_ref()?.evaluate(k, env);
        let [_, azimuth, polar] = light_position(Some(position));
        let (sa, ca) = (azimuth + 90.).to_radians().sin_cos();
        let (sp, cp) = polar.to_radians().sin_cos();
        let (mut x, mut y, mut z) = (-ca * sp, -sa * sp, -cp);
        if property(Light::Anchor).as_ref().and_then(Value::as_str) == Some("map") {
            let (s, c) = (-view.center[0]).to_radians().sin_cos();
            (x, z) = (x * c + z * s, z * c - x * s);
            let (s, c) = view.center[1].to_radians().sin_cos();
            (y, z) = (y * c - z * s, y * s + z * c);
            let (s, c) = view.bearing.to_radians().sin_cos();
            (x, y) = (x * c - y * s, x * s + y * c);
            if let Some([s, c]) = pitch {
                (y, z) = (y * c + z * s, z * c - y * s);
            }
            let (s, c) = roll.to_radians().sin_cos();
            (x, y) = (x * c - y * s, x * s + y * c);
        }
        [x as f32, y as f32, z as f32]
    }

    /// The sky and the fog around and above the ground.
    pub(crate) fn sky(&self, env: &Environment<'_>, transitions: &PaintTransitions) -> super::sky::Sky {
        let ctx = EvalContext::from(env);
        let eval = |key| transitions.evaluate_atmosphere(key, &self.property(key), &ctx);
        let color = |key| super::color(&eval(key), 1.);
        let share = |key| eval(key).as_f64().unwrap_or(0.).clamp(0., 1.);
        super::sky::Sky {
            sky: color(AtmosphereKey::SkyColor),
            horizon: color(AtmosphereKey::HorizonColor),
            fog: color(AtmosphereKey::FogColor),
            fog_ground_blend: share(AtmosphereKey::FogGroundBlend),
            horizon_fog_blend: share(AtmosphereKey::HorizonFogBlend),
            sky_horizon_blend: share(AtmosphereKey::SkyHorizonBlend),
            atmosphere_blend: share(AtmosphereKey::Blend),
        }
    }

    /// What shows of the air, or `None` if nothing does. `departing` fades out an atmosphere the
    /// current style no longer has.
    pub(crate) fn air(
        &self,
        view: &View,
        warp: &Warp,
        env: &Environment<'_>,
        transitions: &PaintTransitions,
        departing: bool,
    ) -> Option<Air> {
        let ctx = EvalContext::from(env);
        let to = if departing { Value::Number(0.).into() } else { self.property(AtmosphereKey::Blend) };
        let Value::Number(blend) = transitions.evaluate_atmosphere(AtmosphereKey::Blend, &to, &ctx) else {
            return None;
        };
        let radius = warp.globe_radius_px();
        let distance = 1.5 * view.height as f64;
        // Altitude in atmosphere heights. GL JS fades in between 1 and 10.
        let h = (distance / radius * EARTH as f64 / f64::from(AIR - EARTH) - 1.) / 9.;
        let t = h.clamp(0., 1.);
        let blend = (blend.clamp(0., 1.) * warp.globeness() * t * t * (3. - 2. * t)) as f32;
        if !blend.is_finite() || blend <= 0. {
            return None;
        }
        let position = transitions.evaluate_atmosphere(AtmosphereKey::Sun, &self.property(AtmosphereKey::Sun), &ctx);
        let tilt = warp.tilt();
        let mut sun = self.sun(view, tilt.map(|t| t.0), warp.roll, env, &position);
        let mut camera = [0., 0., (radius + distance) as f32 * EARTH / radius as f32];
        let focal = (distance * view.pixel_ratio) as f32;
        let roll = warp.roll.to_radians().sin_cos();
        let roll = [roll.0 as f32, roll.1 as f32];
        let tilt = tilt.map(|(_, axis, far)| {
            let axis = axis.map(|v| v as f32);
            sun = turn(upright(sun, roll), axis);
            camera[2] = far as f32 * EARTH;
            axis
        });
        Some(Air { camera, focal, sun, blend, tilt, roll })
    }

    #[expect(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        rays: &RefCell<RayCache>,
        target: &mut Target,
        view: &View,
        warp: &Warp,
        env: &Environment<'_>,
        transitions: &PaintTransitions,
        departing: bool,
        retain: bool,
    ) {
        let Some(air) = self.air(view, warp, env, transitions, departing) else {
            if retain {
                *rays.borrow_mut() = RayCache::default();
            }
            return;
        };
        // The cache relies on the symmetry of a camera that looks straight down.
        if let Some(axis) = air.tilt {
            // Not the middle of an output that has more on one side.
            air.draw_tilted(target, axis, warp.crs_to_screen([0.; 2]).map(|v| v as f32));
            return;
        }
        let Air { camera, focal, sun, blend, .. } = air;
        let mut cache = retain.then(|| rays.borrow_mut());
        RayCache::draw(cache.as_deref_mut(), target, camera, focal, sun, blend);
    }
}

impl Air {
    /// The ray through a place to the right of and above the middle of the screen.
    fn tilted_ray(&self, axis: [f32; 2], x: f32, y: f32) -> Vec3 {
        turn(upright([x, y, -self.focal], self.roll), axis)
    }

    fn draw_tilted(&self, target: &mut Target, axis: [f32; 2], middle: [f32; 2]) {
        let ([x0, y0, x1, y1], w) = (target.clip, target.w);
        for y in y0..y1 {
            let row = &mut target.px[y * w..(y + 1) * w];
            let dy = middle[1] - y as f32 - 0.5;
            let mut sample = |x: usize| {
                let ray = normalize(self.tilted_ray(axis, x as f32 + 0.5 - middle[0], dy));
                let (rgba, ground) = integrate(self.camera, ray, self.sun, &[])?;
                Some((rgba.map(|v| v * self.blend), ground))
            };
            // The angle between a ray and the center of the globe has one extremum along the row: where its
            // derivative is zero. On either side it is monotone, so that equal endpoints cannot conceal a limb.
            let nearest = self.tilted_ray(axis, 0., dy);
            let along = turn(upright([1., 0., 0.], self.roll), axis);
            let turning = middle[0] + along[2] * dot(nearest, nearest) / nearest[2];
            let mid = ((turning - 0.5).ceil() as usize).clamp(x0, x1);
            for range in [x0..mid, mid..x1] {
                let Some(last) = range.clone().last() else { continue };
                let mut left = sample(range.start);
                for x in (range.start..last).step_by(SPAN) {
                    let end = (x + SPAN).min(last);
                    let right = sample(end);
                    shade_span(&mut row[x..end], x, left, right, &mut sample);
                    left = right;
                }
                if let Some((rgba, _)) = left {
                    screen(&mut row[last], rgba);
                }
            }
        }
    }
}

impl RayCache {
    fn draw(shared: Option<&mut Self>, target: &mut Target, camera: Vec3, focal: f32, sun: Vec3, blend: f32) {
        let [x0, y0, x1, y1] = target.clip;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let cx = target.w as f32 * 0.5 - 0.5;
        let key = RayKey { camera, focal, sun, size: [target.w, target.h], clip: target.clip };
        let mid = (target.w / 2).clamp(x0, x1);
        // Each half-row has a left endpoint and one block per span.
        let count = |n: usize| if n == 0 { 0 } else { 1 + (n - 1).div_ceil(SPAN) };
        let per_row = count(mid - x0) + count(x1 - mid);
        // Don't scan for opacity or populate an endpoint cache during sustained
        // camera or sun changes. A horizontal pan with a fixed viewport light
        // can keep exactly the same rays across frames.
        let use_chords = shared.as_ref().is_some_and(|rays| {
            (!rays.moving || rays.key.as_ref() == Some(&key)) && key.prefer_chords(target, per_row)
        });
        // The opaque chord cache indexes complete half-rows. Only pack
        // spans in the sparse cache, where an uncached row is also valid.
        let radius2 = if use_chords { f64::INFINITY } else { air_radius_squared(camera[2], focal) };
        let max_blocks = if use_chords { MAX_ENDPOINTS } else { MAX_BLOCKS };
        // Chords store the result for one opaque row. Only sparse spans
        // can accept different subdivision requests from the opposite row.
        let whole = target.px.base == 0 && target.px.data.len() == target.w * target.h;
        let paired = whole && !use_chords && key.can_pair_rows();
        let end_y = if paired { target.h.div_ceil(2) } else { y1 };
        let height = end_y - y0;
        let rows = if shared.is_some() { height.min(max_blocks / per_row) } else { 0 };
        let first = if paired { end_y - rows } else { y0 + (height - rows) / 2 };
        // One-shot renderers can share a sky with a retained renderer.
        let mut bypass = Sparse::default();
        let (storage, table) = match shared {
            Some(rays) => {
                if use_chords {
                    rays.prepare_chords(key, rows * per_row, blend);
                } else {
                    rays.prepare(key, rows * per_row);
                }
                (Some(&mut rays.storage), rays.table.as_deref().map_or(&[][..], Vec::as_slice))
            }
            None => (None, &[][..]),
        };
        let (Sparse { blocks, samples }, mut chords) = match storage {
            Some(Storage::Sparse(sparse)) => (sparse, None),
            Some(Storage::Chords(chords)) => (&mut bypass, Some(chords)),
            None => (&mut bypass, None),
        };
        let mut blocks = blocks.iter_mut();
        // Keep sequential access when no rows can be gained. Otherwise
        // pack from the middle out until blocks.next() runs out.
        let cy = target.h as f64 * 0.5 - 0.5;
        let pack = rows != 0 && rows < height && radius2 < f64::from(cx).powi(2) + cy * cy;
        let center = y0 + (y1 - y0) / 2;
        for i in 0..height {
            let y = if !pack {
                y0 + i
            } else if paired {
                end_y - 1 - i
            } else if i % 2 == 0 {
                center + i / 2
            } else {
                center - 1 - i / 2
            };
            let dy = target.h as f32 * 0.5 - (y as f32 + 0.5);
            let Some([x0, x1]) = air_row(radius2, dy, cx, [x0, mid, x1]) else { continue };
            let cached = if pack { blocks.len() != 0 } else { (first..first + rows).contains(&y) };
            let mut next_block = || if cached { blocks.next() } else { None };
            let ray = |x: usize| integrate(camera, normalize([x as f32 - cx, dy, -focal]), sun, table);
            let (top, bottom) = target.px.data.split_at_mut((y + 1) * target.w - target.px.base);
            let row = &mut top[y * target.w - target.px.base..];
            let reflected = target.h - 1 - y;
            let mut opposite = (paired && y < reflected).then(|| {
                let start = (reflected - y - 1) * target.w;
                &mut bottom[start..start + target.w]
            });
            if cached && let Some(chords) = &mut chords {
                let mut offset = (y - first) * per_row;
                for range in [x0..mid, mid..x1] {
                    if !range.is_empty() {
                        let x = range.start;
                        offset = chords.draw(&mut row[range], offset, |i| {
                            ray(x + i).map(|(rgba, ground)| (rgba.map(|v| v * blend), ground))
                        });
                    }
                }
                continue;
            }
            // Distance from the axis is monotone on each half-row, so equal
            // endpoint regions cannot conceal either sphere's silhouette.
            for range in [x0..mid, mid..x1] {
                if range.is_empty() {
                    continue;
                }
                let last = range.end - 1;
                let mut left = samples.span(next_block(), ray, blend)(range.start);
                for x in (range.start..last).step_by(SPAN) {
                    let end = (x + SPAN).min(last);
                    let block = next_block();
                    // On replay a block containing just one miss has no
                    // colors to advance over. Two misses on a half-row
                    // leave the whole interval outside the atmosphere.
                    if left.is_none()
                        && block
                            .as_deref()
                            .is_some_and(|b| b.stored == 0 && b.ground == 0 && b.seen == 1 << (end % SPAN))
                    {
                        continue;
                    }
                    let mut sample = samples.span(block, ray, blend);
                    let right = sample(end);
                    // Both rows use the same endpoints and sample cache. Coverage
                    // can differ, so split and composite each span independently.
                    shade_span(&mut row[x..end], x, left, right, &mut sample);
                    if let Some(other) = &mut opposite {
                        shade_span(&mut other[x..end], x, left, right, &mut sample);
                    }
                    left = right;
                }
                if let Some((rgba, _)) = left {
                    screen(&mut row[last], rgba);
                    if let Some(other) = &mut opposite {
                        screen(&mut other[last], rgba);
                    }
                }
            }
        }
    }
}

// Project the tangent cone from the camera to the outer atmosphere.
// In interval(), the discriminant for a normalized viewing ray is
// AIR² - z² * r² / (r² + focal²), where r is the screen-space radius.
// Pad the squared sphere radius on the scale of z² to cover f32 rounding
// in normalization and both dot products, including distant cameras.
fn air_radius_squared(z: f32, focal: f32) -> f64 {
    let z2 = f64::from(z).powi(2);
    let air2 = f64::from(AIR).powi(2) + 32. * f64::from(f32::EPSILON) * z2;
    if z2 <= air2 || !(z * z).is_finite() {
        return f64::INFINITY;
    }
    f64::from(focal).powi(2) * air2 / (z2 - air2)
}

// Round outwards to the original endpoints on each half-row. Shifting
// their phase would change the midpoint test and the interpolated colors.
fn air_row(radius2: f64, dy: f32, cx: f32, [x0, mid, x1]: [usize; 3]) -> Option<[usize; 2]> {
    let dx2 = radius2 - f64::from(dy).powi(2);
    if dx2 < 0. {
        return None;
    }
    let cx = f64::from(cx);
    if dx2 >= cx * cx {
        return Some([x0, x1]);
    }
    let dx = dx2.sqrt();
    let lo = ((cx - dx) as usize).clamp(x0, mid);
    let hi = ((cx + dx).ceil() as usize).clamp(mid, x1);
    let start = x0 + (lo - x0) / SPAN * SPAN;
    let end = (mid + (hi - mid).next_multiple_of(SPAN) + 1).min(x1);
    Some([start, end])
}

// A ray can miss the air entirely, hit the surface, or just skim the limb.
type Sample = Option<([f32; 4], bool)>;

#[derive(PartialEq)]
struct RayKey {
    camera: Vec3,
    focal: f32,
    sun: Vec3,
    size: [usize; 2],
    clip: [usize; 4],
}

const SPAN: usize = u16::BITS as usize;
/// The change along a chord from which its middle alone does not show that it fits.
const STEEP: f32 = 4. / 255.;
// One MiB per sky, at most a quarter for the index. The independent
// density table can use another MiB shared across active skies.
const CACHE_BYTES: usize = 1024 * 1024;
const MAX_BLOCKS: usize = CACHE_BYTES / 4 / size_of::<Block>();
// One RGB endpoint and one bit per slot, rounded down to entire bitset words.
const MAX_ENDPOINTS: usize = CACHE_BYTES / (64 * size_of::<Vec3>() + size_of::<u64>()) * 64;
type DensityTable = Vec<[f32; 2]>;

impl RayKey {
    fn can_pair_rows(&self) -> bool {
        let [w, h] = self.size;
        if self.clip[1] + self.clip[3] != h {
            return false;
        }
        // Reflecting the view ray about y = 0 preserves all sphere
        // intersections and optical depths for a sun in the xz plane.
        if self.sun[1] == 0. {
            return true;
        }

        // sin(pi) from an exactly horizontal light can leave a tiny y.
        // Only share when that term rounds away in every f32 operation.
        // Even width keeps x off the axis. In the bounds below, nonzero
        // |ray.x| and |ray.y| exceed 1/65536. View midpoints are at least
        // 1e6 m along the ray, so |p.x * sun.x| > 7 m and |p.y| > 15 m.
        // The y term in dot() and displacement along the sun ray are
        // then below half an ulp. See the derivation in globe-atmosphere.md.
        w.is_multiple_of(2)
            && w.max(h) <= 16384
            && self.focal <= 24576.
            && (8e6..=8e7).contains(&self.camera[2])
            && self.sun[1].abs() <= 2e-16
            && self.sun[0].abs() >= 0.5
    }

    // Large opaque ground views can exhaust the ray cache even when every
    // span passes the midpoint test. Leave the limb and transparent sky to
    // the sparse cache, which also tracks misses and the two silhouettes.
    fn prefer_chords(&self, target: &Target, per_row: usize) -> bool {
        let [x0, y0, x1, y1] = self.clip;
        let slots = per_row * (y1 - y0);
        // The sparse path usually needs one endpoint and one midpoint per block.
        if slots <= CACHE_BYTES / (size_of::<Block>() + 2 * size_of::<[f32; 4]>()) {
            return false;
        }
        let corner = normalize([(self.size[0] - 1) as f32 * 0.5, (self.size[1] - 1) as f32 * 0.5, -self.focal]);
        let Some([near, _]) = interval(self.camera, corner, EARTH) else { return false };
        if slots <= MAX_BLOCKS {
            // Near the terminator many spans split. If the sparse index can
            // cover every row, keep its individual samples unless even the
            // corner facing away from the sun is lit.
            let [x, y, z] = along(self.camera, corner, near);
            if z * self.sun[2] <= x * self.sun[0].abs() + y * self.sun[1].abs() {
                return false;
            }
        }
        (y0..y1).all(|y| opaque(&target.px[y * target.w + x0..y * target.w + x1]))
    }
}

#[derive(Default)]
struct Chords {
    blend: f32,
    rgb: Vec<Vec3>,
    valid: BitSet,
}

impl Chords {
    fn prepare(&mut self, n: usize, blend: f32, reuse: bool) {
        debug_assert!(n <= MAX_ENDPOINTS);
        if self.valid.words().len() != n.div_ceil(64) {
            *self = Self::default();
            self.valid = BitSet::zeroed(n);
        } else if !reuse || self.blend != blend {
            self.valid.clear_range(0..n);
        }
        self.blend = blend;
    }

    fn record(&mut self, i: usize, a: [f32; 4], b: [f32; 4]) {
        self.valid.set(i);
        if self.rgb.is_empty() {
            // In full shadow a valid interval needs only its bit. If the
            // first lit chord comes later the zero fill covers earlier ones.
            if a[3] == 0. && b[3] == 0. {
                return;
            }
            self.rgb = vec![[0.; 3]; self.valid.words().len() * 64];
        }
        self.rgb[i - 1] = rgb(a);
        self.rgb[i] = rgb(b);
    }

    // The bit at the right endpoint certifies the entire interval to its
    // left, including its midpoint test. Adjacent intervals share RGB.
    fn draw(&mut self, row: &mut [[u8; 4]], mut i: usize, mut sample: impl FnMut(usize) -> Sample) -> usize {
        let last = row.len() - 1;
        let mut left = None;
        for x in (0..last).step_by(SPAN) {
            let end = (x + SPAN).min(last);
            let pixels = &mut row[x..end];
            i += 1;
            if self.valid.get(i) {
                if !self.rgb.is_empty() {
                    let [r, g, b] = self.rgb[i - 1];
                    let a = [r, g, b, 0.];
                    let [r, g, b] = self.rgb[i];
                    let b = [r, g, b, 0.];
                    let step = std::array::from_fn(|c| (b[c] - a[c]) / pixels.len() as f32);
                    screen_span(pixels, a, step);
                }
                // A later split needs the full RGBA endpoint.
                left = None;
            } else {
                let a = left.unwrap_or_else(|| sample(x));
                let b = sample(end);
                if draw_span(pixels, x, a, b, &mut sample)
                    && let (Some((a, _)), Some((b, _))) = (a, b)
                {
                    self.record(i, a, b);
                }
                left = Some(b);
            }
        }
        if self.valid.get(i) {
            if !self.rgb.is_empty() {
                screen(&mut row[last], self.rgb[i]);
            }
        } else if let Some((color, _)) = left.unwrap_or_else(|| sample(last)) {
            screen(&mut row[last], color);
        }
        i + 1
    }
}

#[derive(Default)]
pub(crate) struct RayCache {
    key: Option<RayKey>,
    storage: Storage,
    table: Option<Arc<DensityTable>>,
    moving: bool,
}

enum Storage {
    Sparse(Sparse),
    Chords(Chords),
}

impl Default for Storage {
    fn default() -> Self {
        Self::Sparse(Sparse::default())
    }
}

#[derive(Default)]
struct Sparse {
    blocks: Vec<Block>,
    samples: Samples,
}

impl RayCache {
    fn begin(&mut self, key: RayKey) -> bool {
        if self.key.as_ref() == Some(&key) {
            self.table = None;
            self.moving = false;
            return true;
        }
        // Wait for consecutive changes so isolated edits and pairs of
        // identical frames don't repeatedly allocate a density table.
        let busy = match &self.storage {
            Storage::Sparse(s) => s.samples.hits >= 10_000,
            Storage::Chords(_) => true,
        };
        if self.moving && busy {
            self.table.get_or_insert_with(density_table);
        } else {
            self.table = None;
        }
        self.moving = self.key.is_some();
        self.key = Some(key);
        false
    }

    fn prepare_chords(&mut self, key: RayKey, n: usize, blend: f32) -> &mut Chords {
        let reuse = self.begin(key);
        if !matches!(self.storage, Storage::Chords(_)) {
            self.storage = Storage::Chords(Chords::default());
        }
        let Storage::Chords(chords) = &mut self.storage else { unreachable!() };
        chords.prepare(n, blend, reuse);
        chords
    }

    fn prepare(&mut self, key: RayKey, n: usize) -> &mut Sparse {
        let reuse = self.begin(key);
        if !matches!(self.storage, Storage::Sparse(_)) {
            self.storage = Storage::default();
        }
        let Storage::Sparse(sparse) = &mut self.storage else { unreachable!() };
        sparse.prepare(n, reuse);
        sparse
    }
}

impl Sparse {
    fn prepare(&mut self, n: usize, reuse: bool) {
        debug_assert!(n <= MAX_BLOCKS);
        if reuse && self.blocks.len() == n {
            self.samples.limit = 0;
            self.samples.offset = 0;
            return;
        }
        if self.blocks.len() != n {
            self.samples.colors = Vec::new();
            self.blocks = vec![Block::default(); n];
        } else {
            self.blocks.fill(Block::default());
            self.samples.colors.clear();
        }
        self.samples.limit = (CACHE_BYTES - n * size_of::<Block>()) / size_of::<[f32; 4]>();
        self.samples.hits = 0;
    }
}

// Keep three bit masks for each 16-pixel span. The left endpoint is
// shared with the previous span, with a separate block at the row start.
// A miss needs only a seen bit, a dark ground hit needs no color either.
#[derive(Default, Clone, Copy)]
struct Block {
    seen: u16,
    ground: u16,
    stored: u16,
}

#[derive(Default)]
struct Samples {
    colors: Vec<[f32; 4]>,
    // On replay limit is zero and offset walks the stored colors.
    offset: usize,
    limit: usize,
    hits: usize,
}

impl Samples {
    // Blocks are always visited in order. Within a block the blend and
    // coverage can change which pixels are sampled and in which order.
    // Each block covers at most SPAN consecutive positions, so x % SPAN
    // gives a distinct bit. Store in bit order and look up by rank.
    #[inline]
    fn span<'a>(
        &'a mut self,
        block: Option<&'a mut Block>,
        ray: impl Fn(usize) -> Sample + 'a,
        blend: f32,
    ) -> impl FnMut(usize) -> Sample + 'a {
        let start = if self.limit != 0 {
            self.colors.len()
        } else {
            let start = self.offset;
            if let Some(b) = &block {
                self.offset += b.stored.count_ones() as usize;
            }
            start
        };
        let mut block = block;
        move |x| {
            let value =
                if let Some(b) = &mut block { self.sample(b, start, 1 << (x % SPAN), || ray(x)) } else { ray(x) };
            value.map(|(rgba, ground)| (rgba.map(|v| v * blend), ground))
        }
    }

    #[inline]
    fn sample(&mut self, b: &mut Block, start: usize, bit: u16, compute: impl FnOnce() -> Sample) -> Sample {
        let index = || start + (b.stored & (bit - 1)).count_ones() as usize;
        if b.seen & bit != 0 {
            let ground = b.ground & bit != 0;
            if b.stored & bit == 0 {
                return ground.then_some(([0.; 4], true));
            }
            return Some((self.colors[index()], ground));
        }
        let value = compute();
        if self.limit == 0 {
            return value;
        }
        if let Some((rgba, ground)) = value {
            self.hits += 1;
            if !ground || rgba != [0.; 4] {
                let len = self.colors.len();
                if len >= self.limit {
                    return value;
                }
                if len == self.colors.capacity() {
                    self.colors.reserve_exact(len.clamp(256, 4096).min(self.limit - len));
                }
                // Inserting into the current block moves at most 15 colors.
                self.colors.insert(index(), rgba);
                b.stored |= bit;
            }
            if ground {
                b.ground |= bit;
            }
        }
        b.seen |= bit;
        value
    }
}

fn screen<const N: usize>(pixel: &mut [u8; 4], scatter: [f32; N]) {
    for (dst, src) in pixel.iter_mut().zip(scatter) {
        let value = *dst as f32 + (255. - *dst as f32) * src;
        // Match simd::round_bytes. Adding 0.5 itself would also round
        // the f32 just below 0.5 up to 1.
        *dst = (value + 0.5_f32.next_down()) as u8;
    }
}

// The caller checked opacity. Screen leaves each destination alpha at 255.
#[inline]
fn screen_span(pixels: &mut [[u8; 4]], a: [f32; 4], step: [f32; 4]) {
    let (start, tail) = cfg_select! {
        simd => {{
            let (chunks, tail) = pixels.as_chunks_mut::<4>();
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                super::simd::screen_atmosphere(simd, chunks, a, step);
            });
            (chunks.len() * 4, tail)
        }}
        _ => { (0, pixels) }
    };
    for (i, dst) in tail.iter_mut().enumerate() {
        screen::<3>(dst, std::array::from_fn(|c| a[c] + (start + i) as f32 * step[c]));
    }
}

// Check a full span with one reduction. A single missing alpha bit
// disqualifies the span, even when every other pixel is opaque.
#[inline]
fn opaque(pixels: &[[u8; 4]]) -> bool {
    let (spans, tail) = pixels.as_chunks::<SPAN>();
    spans.iter().all(|span| span.iter().fold(255, |mask, p| mask & p[3]) == 255) && tail.iter().all(|p| p[3] == 255)
}

fn rgb([r, g, b, _]: [f32; 4]) -> Vec3 {
    [r, g, b]
}

fn shade_span(pixels: &mut [[u8; 4]], x: usize, left: Sample, right: Sample, sample: &mut impl FnMut(usize) -> Sample) {
    // No subspan of a translucent ground run can use opaque
    // interpolation. Walk it once without recursive bisection.
    if pixels[0][3] != 255
        && let (Some((rgba, true)), Some((_, true))) = (left, right)
        && pixels[1..].iter().all(|p| p[3] != 255)
    {
        screen(&mut pixels[0], rgba);
        for (i, pixel) in pixels.iter_mut().enumerate().skip(1) {
            if let Some((rgba, _)) = sample(x + i) {
                screen(pixel, rgba);
            }
        }
    } else {
        draw_span(pixels, x, left, right, sample);
    }
}

// Draw [x, x + len), sharing the right endpoint with the next span. Check the
// midpoint against the chord in premultiplied RGBA, down to individual pixels
// at a silhouette. At most four splits for the 16 input intervals.
// Return true only if one opaque ground chord covered the entire interval.
fn draw_span(
    pixels: &mut [[u8; 4]],
    x: usize,
    left: Sample,
    right: Sample,
    sample: &mut impl FnMut(usize) -> Sample,
) -> bool {
    if left.is_none() && right.is_none() {
        return false;
    }
    if pixels.len() == 1 {
        if let Some((rgba, _)) = left {
            screen(&mut pixels[0], rgba);
        }
        return false;
    }
    let mid = pixels.len() / 2;
    let middle = sample(x + mid);
    // Even a one-code difference in premultiplied color can become large
    // after unpremultiplication on the transparent halo. Shade it exactly.
    if let (Some((a, true)), Some((b, true)), Some((m, true))) = (left, right, middle)
        && pixels.iter().all(|p| p[3] == 255)
    {
        let step: [f32; 4] = std::array::from_fn(|c| (b[c] - a[c]) / pixels.len() as f32);
        let fits = |at: usize, s: [f32; 4]| (0..4).all(|c| (a[c] + step[c] * at as f32 - s[c]).abs() <= 0.25 / 255.);
        // The color bends both ways at the edge of the night, where a chord can cross it at the middle alone.
        // Check a steep chord once more, between the middle and the right end.
        let other = (mid + pixels.len()) / 2;
        let steep = other != mid && (0..4).any(|c| (b[c] - a[c]).abs() > STEEP);
        if fits(mid, m) && (!steep || sample(x + other).is_some_and(|(rgba, ground)| ground && fits(other, rgba))) {
            if a[3] == 0. && b[3] == 0. {
                // Premultiplied endpoints give zero RGB throughout this chord.
                return true;
            }
            screen_span(pixels, a, step);
            return true;
        }
    }
    let (l, r) = pixels.split_at_mut(mid);
    draw_span(l, x, left, middle, sample);
    draw_span(r, x + mid, middle, right, sample);
    false
}

fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(a: Vec3) -> Vec3 {
    let r = dot(a, a).sqrt().recip();
    a.map(|v| v * r)
}

fn along(origin: Vec3, dir: Vec3, t: f32) -> Vec3 {
    std::array::from_fn(|i| origin[i] + dir[i] * t)
}

// Distances to the near and far intersections with a concentric sphere.
fn interval(origin: Vec3, ray: Vec3, radius: f32) -> Option<[f32; 2]> {
    let a = dot(ray, ray);
    let b = -dot(origin, ray);
    let d = b * b - a * (dot(origin, origin) - radius * radius);
    if d < 0. {
        return None;
    }
    let s = d.sqrt();
    Some([(b - s) / a, (b + s) / a])
}

fn air_density(radius: f32) -> [f32; 2] {
    let h = radius - EARTH;
    [(-h / 8000.).exp(), (-h / 1200.).exp()]
}

// The outer 65.536 km capture many of the sun samples. Use adjacent
// f32 radii (0.5 m apart), without introducing additional rounding.
// A sky drops its strong reference on the next repeated view or when
// disabled. A Weak referencing the Vec does not retain its buffer.
fn density_table() -> Arc<DensityTable> {
    static TABLE: Mutex<Weak<DensityTable>> = Mutex::new(Weak::new());
    let mut table = TABLE.lock().unwrap();
    if let Some(existing) = table.upgrade() {
        return existing;
    }
    let n = CACHE_BYTES / size_of::<[f32; 2]>();
    let values = Arc::new((0..n).map(|i| air_density(f32::from_bits(AIR.to_bits() - i as u32))).collect());
    *table = Arc::downgrade(&values);
    values
}

fn density(table: &[[f32; 2]], p: Vec3, step: f32) -> [f32; 2] {
    let radius = dot(p, p).sqrt();
    // Lower altitudes and samples outside the atmosphere use the same
    // exponential calculation as a first draw, including below ground.
    let index = AIR.to_bits().wrapping_sub(radius.to_bits()) as usize;
    let [r, m] = table.get(index).copied().unwrap_or_else(|| air_density(radius));
    [r * step, m * step]
}

const SUN_STEPS: usize = 3;
// The second solar sample is halfway from p to the far atmosphere.
// For a path of length d its squared radius is (|p|² + AIR²)/2 - d²/4.
// At d >= 2,400 km and |p| <= AIR it is over 12 km underground. Even
// this sample alone gives Mie depth >= 800,000 * exp(10), far past 5e6.
const SHADOW_PATH: f32 = 2_400_000.;

fn in_deep_shadow(p: Vec3, sun: Vec3) -> bool {
    // With a unit sun direction, d >= -2 * dot(p, sun) inside the sphere.
    dot(p, sun) < -SHADOW_PATH / 2. && (EARTH * EARTH..=AIR * AIR).contains(&dot(p, p))
}

fn opaque_solar_midpoint(p: Vec3, sun: Vec3, step: f32) -> bool {
    // Use the same rounded position as the second solar sample. At least
    // 4 km underground it contributes >= 500,000 * exp(4000/1200) to
    // the Mie depth, well above the 5e6 cutoff in the solar loop.
    if step < 500_000. {
        return false;
    }
    let middle = along(p, sun, step * 0.5 + step);
    dot(middle, middle) <= (EARTH - 4_000.).powi(2)
}

fn scattering_alpha(depth: f32, brightest: f32) -> f32 {
    // 1 - exp(-depth / 2.2) <= depth / 2.2 for nonnegative depth.
    // Leave room for f32 rounding even close to zero. Only skip the
    // power when the brightest channel already determines alpha.
    if brightest > depth * 0.5 + 1e-4 { brightest } else { brightest.max(1. - (-depth).exp().powf(1. / 2.2)) }
}

// Integrate through the visible atmosphere. Five midpoint samples along the
// camera ray each use three samples toward the sun to estimate optical depth.
fn integrate(camera: Vec3, ray: Vec3, sun: Vec3, table: &[[f32; 2]]) -> Sample {
    let [near, mut far] = interval(camera, ray, AIR)?;
    // The line also extends behind the camera.
    if far <= 0. {
        return None;
    }
    let near = near.max(0.);
    let surface = interval(camera, ray, EARTH).filter(|t| t[0] > 0.);
    if let Some([ground, _]) = surface {
        far = far.min(ground);
    }
    const STEPS: usize = 5;
    let step = (far - near) / STEPS as f32;
    let mut time = near + step * 0.5;
    // Use the same sequence of rounded positions as the integration loop.
    // A ray through dark air still counts as a hit for adaptive sampling.
    let mut probe = time;
    if (0..STEPS).all(|_| {
        let p = along(camera, ray, probe);
        probe += step;
        in_deep_shadow(p, sun)
    }) {
        return Some(([0.; 4], surface.is_some()));
    }
    let mut depth = [0., 0.];
    let mut molecular = [0.; 3];
    let mut aerosol = [0.; 3];
    'view: for _ in 0..STEPS {
        let p = along(camera, ray, time);
        time += step;
        let [dr, dm] = density(table, p, step);
        depth[0] += dr;
        depth[1] += dm;
        let light_step = interval(p, sun, AIR)?[1] / SUN_STEPS as f32;
        // A partially lit ray still accumulates view depth through shadow.
        if opaque_solar_midpoint(p, sun, light_step) && dr.is_finite() && dm.is_finite() {
            continue;
        }
        let mut light_time = light_step * 0.5;
        let mut light_depth = [0., 0.];
        for _ in 0..SUN_STEPS {
            let [r, m] = density(table, along(p, sun, light_time), light_step);
            light_depth[0] += r;
            light_depth[1] += m;
            // A sun ray through the planet can have enormous optical depth.
            // exp(-21e-6 * 5e6) rounds to zero in f32, even without Rayleigh.
            if light_depth[1] >= 5e6 && dr.is_finite() && dm.is_finite() {
                continue 'view;
            }
            light_time += light_step;
        }
        for i in 0..3 {
            let transmission = (-MIE * (depth[1] + light_depth[1]) - RAYLEIGH[i] * (depth[0] + light_depth[0])).exp();
            molecular[i] += dr * transmission;
            aerosol[i] += dm * transmission;
        }
    }
    const G: f32 = 0.758;
    let mu = dot(ray, sun);
    let phase = 3. / (16. * PI) * (1. + mu * mu);
    let mie = 2. * phase * (1. - G * G) / ((1. + G * G - 2. * G * mu).powf(1.5) * (2. + G * G));
    let depth = dot(RAYLEIGH, RAYLEIGH).sqrt() * dot(molecular, molecular).sqrt() + MIE * dot(aerosol, aerosol).sqrt();
    let mut out = [0.; 4];
    for i in 0..3 {
        let radiance = 22. * (phase * RAYLEIGH[i] * molecular[i] + mie * MIE * aerosol[i]);
        out[i] = (1. - (-radiance).exp()).powf(1. / 2.2);
        out[3] = out[3].max(out[i]);
    }
    out[3] = scattering_alpha(depth, out[3]);
    Some((out, surface.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Renderer;
    use proptest::{prelude::*, strategy::ValueTree};
    use serde_json::json;

    #[test]
    fn air_rows_preserve_the_grid_and_only_discard_misses() {
        assert_eq!(air_row(31. * 31., 0., 65., [4, 65, 127]), Some([20, 98]));
        assert_eq!(air_row(31. * 31., 32., 65., [4, 65, 127]), None);
        let focal = 150.;
        for (w, x0, x1) in [(160, 0, 160), (161, 7, 154), (160, 6, 48), (161, 81, 160)] {
            let cx = w as f32 * 0.5 - 0.5;
            let mid = (w / 2).clamp(x0, x1);
            for z in [AIR.next_up(), 15e6, 30e6, 1e9, 1e12] {
                let radius2 = air_radius_squared(z, focal);
                for i in 0..=200 {
                    let dy = i as f32 * 0.5 - 50.;
                    let bounds = air_row(radius2, dy, cx, [x0, mid, x1]);
                    if let Some([lo, hi]) = bounds {
                        assert!(x0 <= lo && lo <= mid && mid <= hi && hi <= x1);
                        assert_eq!((lo - x0) % SPAN, 0);
                        assert!(hi == x1 || (hi - 1 - mid).is_multiple_of(SPAN));
                    }
                    for x in x0..x1 {
                        if bounds.is_none_or(|[lo, hi]| x < lo || x >= hi) {
                            let ray = normalize([x as f32 - cx, dy, -focal]);
                            assert!(interval([0., 0., z], ray, AIR).is_none(), "{z} {dy} {x}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wide_view_caches_the_disk_within_the_existing_index() {
        let style = crate::CompiledStyle::compile(
            r#"{"version":8,"sources":{},"projection":{"type":"globe"},"sky":{"atmosphere-blend":0.8},
                "layers":[{"id":"bg","type":"background"}]}"#,
        )
        .unwrap();
        let view = View { width: 1537, height: 513, zoom: 2., tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut renderer = Renderer::from_style(&style, view);
        let first = renderer.render().unwrap();
        // Full-width rows would exhaust the index. Skipping the outer
        // spans leaves room for both limbs and unused blocks at the end.
        let rays = renderer.atmosphere_rays.borrow();
        let Storage::Sparse(cache) = &rays.storage else { panic!() };
        assert!(cache.blocks[0].seen != 0 && cache.blocks.last().unwrap().seen == 0);
        assert!(cache.samples.colors.len() < cache.samples.limit);
        drop(rays);
        assert!(renderer.render().unwrap() == first);
    }

    #[test]
    fn density_lookup_matches_direct_evaluation_including_the_boundaries() {
        let table = density_table();
        assert_eq!(table.capacity() * size_of::<[f32; 2]>(), CACHE_BYTES);
        assert!(Arc::ptr_eq(&table, &density_table()));
        for (i, &entry) in table.iter().enumerate() {
            let radius = AIR - i as f32 * 0.5;
            assert_eq!(entry, air_density(radius));
        }
        let low = AIR - (table.len() - 1) as f32 * 0.5;
        for radius in [EARTH - 5_000., EARTH, low - 0.5, low, low + 0.5, AIR - 0.5, AIR, AIR + 0.5] {
            let p = [0., 0., radius];
            assert_eq!(density(&table, p, 1234.5), density(&[], p, 1234.5));
        }
    }

    #[test]
    fn scattering_alpha_matches_the_full_expression_at_the_cutoff() {
        for depth in [0.0_f32, 1e-8, 1e-5, 0.005, 0.125, 0.7, 1.99, 2., 10., 100.] {
            let alpha = 1. - (-depth).exp().powf(1. / 2.2);
            let bound = depth * 0.5 + 1e-4;
            for brightest in [0., alpha, bound.next_down(), bound, bound.next_up(), 1.] {
                if brightest <= 1. {
                    assert_eq!(scattering_alpha(depth, brightest).to_bits(), alpha.max(brightest).to_bits());
                }
            }
        }
    }

    #[test]
    fn shorter_solar_paths_can_still_be_opaque() {
        let p = [0., 0., EARTH + 50_000.];
        let z = -900_000. / p[2];
        let sun = [(1. - z * z).sqrt(), 0., z];
        let d = interval(p, sun, AIR).unwrap()[1];
        assert!(d < SHADOW_PATH);
        let step = d / SUN_STEPS as f32;
        assert!(opaque_solar_midpoint(p, sun, step));
        let middle = along(p, sun, step * 0.5 + step);
        let [_, m] = density(&[], middle, step);
        assert!(m >= 5e6);
        assert_eq!((-MIE * m).exp(), 0.);
        let up = [0., 0., 1.];
        assert!(!opaque_solar_midpoint(p, up, 500_000.));
        assert!(!opaque_solar_midpoint(p, [0., 0., -1.], 500_000_f32.next_down()));
    }

    #[test]
    fn shadow_bounds_imply_zero_transmission_at_the_middle_solar_sample() {
        for radius in [EARTH, EARTH + 50_000., AIR] {
            let p = [0., 0., radius];
            for b in [1_100_000., 1_199_990., 1_200_010., 1_800_010., radius] {
                let z = -b / radius;
                let sun = [(1. - z * z).sqrt(), 0., z];
                let d = interval(p, sun, AIR).unwrap()[1];
                assert_eq!(in_deep_shadow(p, sun), b > 1_200_000.);
                if in_deep_shadow(p, sun) {
                    assert!(d > SHADOW_PATH);
                }
                if d > SHADOW_PATH {
                    let step = d / SUN_STEPS as f32;
                    assert!(opaque_solar_midpoint(p, sun, step));
                    let middle = along(p, sun, step * 0.5 + step);
                    let [_, m] = density(&[], middle, step);
                    assert!(m >= 5e6);
                    assert_eq!((-MIE * m).exp(), 0.);
                }
            }
        }
        let down = [0., 0., -1.];
        assert_eq!(integrate([0., 0., 8e6], down, down, &[]), Some(([0.; 4], true)));
        let limb = [0.8, 0., -0.6];
        let sun = [-0.6, 0., -0.8];
        assert_eq!(integrate([0., 0., 8e6], limb, sun, &[]), Some(([0.; 4], false)));
    }

    #[test]
    fn shadowed_view_samples_still_attenuate_the_lit_limb() {
        // At 45 degrees this ray crosses from shadow into sunlight.
        // Omitting the shadowed part of the view depth changes blue to 55.
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let (rgba, ground) = integrate([0., 0., 8e6], [0.8, 0., -0.6], [s, 0., -s], &[]).unwrap();
        assert!(!ground);
        let mut pixel = [0; 4];
        screen(&mut pixel, rgba);
        assert_eq!(pixel, [47, 56, 54, 56]);
    }

    #[test]
    fn globe_blend_tracks_state_zoom_and_camera_changes() {
        let base = json!({
            "version":8,"sources":{},"projection":{"type":"globe"},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"black"}}],
            "light":{"anchor":"viewport","position":[1.5,0,180]},
            "state":{"amount":{"default":0.0}}
        });
        let mut sky = base.clone();
        sky["sky"] = json!({"atmosphere-blend":["global-state","amount"]});
        let view =
            View { zoom: 0.0, width: 97, height: 73, tiled: false, pixel_ratio: 1.5, ..View::tile(0, 0, 0, 512) };
        let mut r = Renderer::new(&sky.to_string(), view).unwrap();
        let clear = Renderer::new(&base.to_string(), view).unwrap().render().unwrap();
        assert!(r.render().unwrap() == clear);
        r.set_global_state_json(Some(r#"{"amount":1}"#)).unwrap();
        let lit = r.render().unwrap();
        assert!(lit != clear);
        assert_eq!(&lit[..4], &[0, 0, 0, 0]);
        r.set_view(View { margin: 16, ..view });
        assert!(r.render().unwrap() == lit);
        for zoom in [9., 12.] {
            let close = View { zoom, ..view };
            r.set_view(close);
            assert!(r.render().unwrap() == Renderer::new(&base.to_string(), close).unwrap().render().unwrap());
        }
        r.set_view(view);
        assert!(r.render().unwrap() == lit);
        r.set_global_state_json(None).unwrap();
        assert!(r.render().unwrap() == clear);
    }

    fn key(focal: f32) -> RayKey {
        RayKey { camera: [0., 0., 8e6], sun: [0., 0., 1.], focal, size: [512, 512], clip: [0, 0, 512, 512] }
    }

    #[test]
    fn row_pairing_requires_symmetric_clip_and_light() {
        let mut k = key(768.);
        k.sun = [1., 0., 0.];
        assert!(k.can_pair_rows());
        k.sun[1] = -(core::f64::consts::PI.sin() as f32);
        assert!(k.can_pair_rows());
        assert!(!RayKey { clip: [0, 1, 512, 512], ..k }.can_pair_rows());
        assert!(!RayKey { size: [513, 512], ..k }.can_pair_rows());
        assert!(!RayKey { sun: [1., 1e-8, 0.], ..k }.can_pair_rows());
        assert!(!RayKey { sun: [0., 1e-16, 1.], ..k }.can_pair_rows());
        assert!(!RayKey { camera: [0., 0., AIR + 1.], ..k }.can_pair_rows());
        assert!(!RayKey { camera: [0., 0., 9e7], ..k }.can_pair_rows());
        assert!(!RayKey { focal: 25000., ..k }.can_pair_rows());
    }

    #[test]
    fn reflected_rays_preserve_all_four_components_at_rounding_bounds() {
        for z in [8e6, 30e6, 8e7] {
            for sun in [[0.5, 2e-16, 0.8660254], [-0.5, -2e-16, -0.8660254], [1., -2e-16, 0.]] {
                for x in [0.5, -0.5, 1000.5, -3000.5, 8191.5] {
                    for y in [0.5, 1., 70.5, 1900.5, 8191.5] {
                        let scatter = |dy| {
                            integrate([0., 0., z], normalize([x, dy, -24576.]), sun, &[])
                                .map(|(rgba, ground)| (rgba.map(f32::to_bits), ground))
                        };
                        assert_eq!(scatter(y), scatter(-y));
                    }
                }
            }
        }
    }

    #[test]
    fn paired_rows_match_separate_clips_with_different_coverage() {
        let camera = [0., 0., 20e6];
        for (w, h, sun) in [(98, 80, [1., -1.2246469e-16, 0.]), (99, 79, [1., 0., 0.])] {
            let mut cache = RayCache::default();
            for (blend, flip) in [(1., false), (0.35, true), (1., false)] {
                let mut paired = Target::new(w, h);
                paired.clip = [2, 2, w - 2, h - 2];
                for (i, pixel) in paired.px.iter_mut().enumerate() {
                    let (x, y) = (i % w, i / w);
                    let alpha = if (y < h / 2) ^ flip || x % 3 == 0 { 255 } else { 96 };
                    *pixel = [x as u8 / 2, y as u8, 20, alpha];
                }
                // Two asymmetrical clips force independent integration.
                let mut separate = Target::from_pixels(w, h, paired.px.data.clone());
                for (lo, hi) in [(2, h / 2), (h / 2, h - 2)] {
                    separate.clip = [2, lo, w - 2, hi];
                    RayCache::draw(None, &mut separate, camera, 120., sun, blend);
                }
                RayCache::draw(Some(&mut cache), &mut paired, camera, 120., sun, blend);
                assert!(cache.key.as_ref().unwrap().can_pair_rows());
                assert!(paired.px == separate.px);
            }
        }
    }

    #[test]
    fn sparse_blocks_survive_different_traversal_and_blend() {
        let mut rays = RayCache::default();
        let ray = |x| match x {
            9 => None,
            10 => Some(([0.; 4], true)),
            11 => Some(([0.; 4], false)),
            _ => Some(([x as f32; 4], true)),
        };
        let cache = rays.prepare(key(768.), 2);
        {
            let mut sample = cache.samples.span(cache.blocks.first_mut(), ray, 1.);
            for x in [17, 9, 4, 16, 10, 11] {
                assert_eq!(sample(x), ray(x));
            }
        }
        assert_eq!(cache.samples.colors.len(), 4);
        cache.samples.span(cache.blocks.get_mut(1), ray, 1.)(22);
        let cache = rays.prepare(key(768.), 2);
        {
            let mut sample = cache.samples.span(
                cache.blocks.first_mut(),
                |x| {
                    assert_eq!(x, 5);
                    ray(x)
                },
                0.5,
            );
            for x in [11, 10, 9, 5, 16, 4, 17] {
                assert_eq!(sample(x), ray(x).map(|(rgba, ground)| (rgba.map(|v| v * 0.5), ground)));
            }
        }
        assert_eq!(cache.samples.span(cache.blocks.get_mut(1), |_| unreachable!(), 1.)(22), ray(22));
        assert_eq!(cache.samples.span(None, ray, 1.)(38), ray(38));
        let clipped = RayKey { clip: [1, 0, 512, 512], ..key(768.) };
        let cache = rays.prepare(clipped, 2);
        assert_eq!(cache.samples.span(cache.blocks.first_mut(), |_| None, 1.)(17), None);
    }

    #[test]
    fn full_cache_stays_within_budget_and_recomputes_overflow() {
        let mut rays = RayCache::default();
        let cache = rays.prepare(key(768.), MAX_BLOCKS);
        let limit = cache.samples.limit;
        let hit = Some(([0.25; 4], true));
        for block in cache.blocks.iter_mut().take(limit / SPAN + 1) {
            let mut sample = cache.samples.span(Some(block), |_| hit, 1.);
            for x in 0..SPAN {
                assert_eq!(sample(x), hit);
            }
        }
        assert_eq!(cache.samples.colors.len(), limit);
        let bytes =
            cache.blocks.capacity() * size_of::<Block>() + cache.samples.colors.capacity() * size_of::<[f32; 4]>();
        assert!(bytes <= CACHE_BYTES);
        let cache = rays.prepare(key(768.), MAX_BLOCKS);
        for (i, block) in cache.blocks.iter_mut().take(limit / SPAN + 1).enumerate() {
            let mut sample = cache.samples.span(Some(block), |_| None, 1.);
            for x in 0..SPAN {
                assert_eq!(sample(x), if i * SPAN + x < limit { hit } else { None });
            }
        }
    }

    #[test]
    fn opaque_spans_check_every_pixel_including_the_tail() {
        let mut row = [[1, 2, 3, 255]; SPAN * 2 + 3];
        assert!(opaque(&row));
        for i in 0..row.len() {
            row[i][3] ^= 1 << (i % 8);
            assert!(!opaque(&row));
            row[i][3] = 255;
        }
        let small = Target::cleared(512, 512, [0, 0, 0, 255]);
        let view = RayKey { size: [512, 512], clip: small.clip, ..key(768.) };
        assert!(!view.prefer_chords(&small, 34));
    }

    #[test]
    fn grazing_light_keeps_split_samples_when_the_sparse_index_covers_every_row() {
        for height in [512, 1024] {
            let mut target = Target::cleared(1024, height, [0, 0, 0, 255]);
            let mut view = RayKey { size: [1024, height], clip: target.clip, ..key(1536.) };
            assert!(view.prefer_chords(&target, 66));
            view.sun = [1., 0., 0.];
            assert_eq!(view.prefer_chords(&target, 66), height == 1024);
            target.px[17][3] = 254;
            assert!(!view.prefer_chords(&target, 66));
            target.px[17][3] = 255;
            view.focal = 100.;
            assert!(!view.prefer_chords(&target, 66));
        }
    }

    #[test]
    fn opaque_chords_reuse_only_whole_intervals_and_keep_the_last_pixel() {
        let mut chords = Chords::default();
        chords.prepare(5, 1., false);
        let sample = |x| {
            let v = if x == 24 { 1. } else { x as f32 / 64. };
            Some(([v, 0., v, v], true))
        };
        let mut a = [[0, 0, 0, 255]; 52];
        assert_eq!(chords.draw(&mut a, 0, sample), 5);
        // The spike splits the second interval. Its neighbors and the
        // short tail can all be replayed over a different background.
        let mut b = [[47, 63, 11, 255]; 52];
        let mut expected = b;
        for (x, pixel) in expected.iter_mut().enumerate() {
            screen(pixel, sample(x).unwrap().0);
        }
        chords.draw(&mut b, 0, |x| {
            assert!((16..=32).contains(&x));
            sample(x)
        });
        assert_eq!(b, expected);
    }

    #[test]
    fn chord_storage_is_bounded_and_replaces_the_sparse_cache() {
        let mut cache = RayCache::default();
        let sparse = cache.prepare(key(768.), 2);
        sparse.samples.span(sparse.blocks.first_mut(), |_| Some(([1.; 4], true)), 1.)(0);
        let chords = cache.prepare_chords(key(768.), MAX_ENDPOINTS, 1.);
        let mut row = [[90, 80, 70, 255]; 17];
        chords.draw(&mut row, 0, |_| Some(([0.; 4], true)));
        assert_eq!(chords.rgb.capacity(), 0);
        chords.draw(&mut row, MAX_ENDPOINTS - 2, |_| Some(([1.; 4], true)));
        let bytes = chords.rgb.capacity() * size_of::<Vec3>() + size_of_val(chords.valid.words());
        assert!(bytes <= CACHE_BYTES);
        let mut dark = [[90, 80, 70, 255]; 17];
        chords.draw(&mut dark, 0, |_| unreachable!());
        assert_eq!(dark, [[90, 80, 70, 255]; 17]);
        let chords = cache.prepare_chords(key(768.), MAX_ENDPOINTS, 0.5);
        assert!(!chords.valid.any());
        chords.record(1, [1.; 4], [1.; 4]);
        let chords = cache.prepare_chords(key(769.), MAX_ENDPOINTS, 0.5);
        assert!(!chords.valid.any());
        let sparse = cache.prepare(key(769.), 2);
        assert_eq!(sparse.blocks.len(), 2);
        assert!(sparse.samples.colors.is_empty());
    }

    #[test]
    fn large_opaque_pan_matches_a_fresh_draw_after_blend_and_coverage_changes() {
        let style = json!({
            "version":8,"sources":{},"projection":{"type":"globe"},
            "state":{"strength":{"default":1.0},"opacity":{"default":1.0}},
            "sky":{"atmosphere-blend":["global-state","strength"]},
            "light":{"anchor":"viewport","position":[1.5,210,150]},
            "layers":[{"id":"bg","type":"background","paint":{
                "background-color":"#345678","background-opacity":["global-state","opacity"]}}]
        })
        .to_string();
        let view = View { width: 673, height: 651, zoom: 4., tiled: false, margin: 3, ..View::tile(0, 0, 0, 512) };
        let mut live = Renderer::new(&style, view).unwrap();
        let mut reference = Renderer::new(&style, view).unwrap();
        reference.set_keep_buckets(false);
        for (lon, strength, opacity) in [(0., 1., 1.), (2., 1., 1.), (4., 0.3, 1.), (4., 0.3, 0.8), (4., 0.3, 1.)] {
            let state = json!({"strength":strength,"opacity":opacity}).to_string();
            for renderer in [&mut live, &mut reference] {
                renderer.set_view(View { center: [lon, 0.], ..view });
                renderer.set_global_state_json(Some(&state)).unwrap();
            }
            assert!(live.render().unwrap() == reference.render().unwrap());
            let rays = live.atmosphere_rays.borrow();
            assert_eq!(matches!(&rays.storage, Storage::Chords(c) if c.valid.any()), opacity == 1.);
        }
        // Sustained motion bypasses the endpoint cache until the camera settles.
        for (zoom, reuse) in [(4.1, true), (4.2, false), (4.2, true)] {
            for renderer in [&mut live, &mut reference] {
                renderer.set_view(View { zoom, ..view });
            }
            assert!(live.render().unwrap() == reference.render().unwrap());
            let rays = live.atmosphere_rays.borrow();
            assert_eq!(matches!(&rays.storage, Storage::Chords(c) if c.valid.any()), reuse);
        }
    }

    #[test]
    fn only_sustained_motion_holds_the_density_table() {
        let mut rays = RayCache::default();
        rays.prepare(key(768.), 1).samples.hits = 10_000;
        rays.prepare(key(769.), 1).samples.hits = 10_000;
        assert!(rays.table.is_none());
        let cache = rays.prepare(key(770.), 1);
        let hit = Some(([0.25; 4], true));
        cache.samples.span(cache.blocks.first_mut(), |_| hit, 1.)(1);
        assert!(rays.table.is_some());
        let cache = rays.prepare(key(770.), 1);
        assert_eq!(cache.samples.span(cache.blocks.first_mut(), |_| unreachable!(), 1.)(1), hit);
        cache.samples.hits = 10_000;
        assert!(rays.table.is_none());
        rays.prepare(key(771.), 1);
        assert!(rays.table.is_none());
    }

    #[test]
    fn one_shot_render_leaves_shared_sky_untouched() {
        let style = crate::CompiledStyle::compile(
            &json!({"version":8,"sources":{},"projection":{"type":"globe"},
                "sky":{"atmosphere-blend":1.0},"layers":[]})
            .to_string(),
        )
        .unwrap();
        let view = View { width: 125, height: 93, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut once = Renderer::from_style(&style, view);
        once.set_keep_buckets(false);
        let first = once.render().unwrap();
        assert!(once.atmosphere_rays.borrow().key.is_none());
        let mut live = Renderer::from_style(&style, view);
        assert!(first == live.render().unwrap());
        let rays = live.atmosphere_rays.borrow();
        let Storage::Sparse(cache) = &rays.storage else { panic!() };
        assert!(!cache.blocks.is_empty());
        assert!(!cache.samples.colors.is_empty());
        // Another renderer sharing the compiled style has its own ray cache.
        once.set_view(View { zoom: 1., ..view });
        once.render().unwrap();
        drop(rays);
        assert!(first == live.render().unwrap());
    }

    #[test]
    fn changing_coverage_blend_and_light_matches_a_fresh_renderer() {
        let style = json!({
            "version":8,"sources":{},"projection":{"type":"globe"},
            "state":{"strength":{"default":1.0},"opacity":{"default":1.0}},
            "sky":{"atmosphere-blend":["global-state","strength"]},
            "light":{"anchor":"map","position":[1.5,90,90]},
            "layers":[{"id":"bg","type":"background","paint":{
                "background-color":"#345678","background-opacity":["global-state","opacity"]}}]
        })
        .to_string();
        let view = View { width: 117, height: 87, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut live = Renderer::new(&style, view).unwrap();
        for (v, opacity, strength) in [
            (view, 1., 1.),
            (view, 0.5, 0.2),
            (view, 1., 0.7),
            (View { center: [80., 0.], ..view }, 1., 0.7),
            (View { zoom: 0.25, ..view }, 1., 0.7),
            (View { pixel_ratio: 2., ..view }, 1., 0.7),
        ] {
            let state = json!({"opacity":opacity,"strength":strength}).to_string();
            live.set_view(v);
            live.set_global_state_json(Some(&state)).unwrap();
            let mut fresh = Renderer::new(&style, v).unwrap();
            fresh.set_global_state_json(Some(&state)).unwrap();
            let expected = fresh.render().unwrap();
            assert!(live.render().unwrap() == expected);
            assert!(live.render().unwrap() == expected);
        }
    }

    #[test]
    fn a_sky_without_a_blend_draws_the_default_atmosphere() {
        let draw = |sky: Option<serde_json::Value>| {
            let mut style = json!({"version":8,"sources":{},"projection":{"type":"globe"},
                "light":{"anchor":"viewport","position":[1.5,90,180]},
                "layers":[{"id":"bg","type":"background","paint":{"background-color":"gray"}}]});
            if let Some(sky) = sky {
                style["sky"] = sky;
            }
            let view = View { tiled: false, ..View::tile(0, 0, 0, 64) };
            Renderer::new(&style.to_string(), view).unwrap().render().unwrap()
        };
        let default = draw(Some(json!({"atmosphere-blend":0.8})));
        let hidden = draw(None);
        assert!(default != hidden);
        assert!(draw(Some(json!({}))) == default);
        assert!(draw(Some(json!({"sky-color":"red"}))) == default);
        assert!(draw(Some(json!({"atmosphere-blend":0}))) == hidden);
    }

    #[test]
    fn light_anchor_selects_camera_or_rotating_map() {
        let view = View { bearing: 90., ..View::tile(0, 0, 0, 512) };
        let env = Environment::at_zoom(0.);
        for (anchor, expected) in [("map", [0., 1., 0.]), ("viewport", [1., 0., 0.])] {
            let sky = crate::style::Style::parse(json!({"version":8,"sky":{"atmosphere-blend":1.0},
                "light":{"anchor":anchor,"position":[1.5,90,90]}}))
            .atmosphere
            .unwrap();
            let sun =
                sky.sun(&view, None, 0., &env, &sky.property(AtmosphereKey::Sun).evaluate(&EvalContext::from(&env)));
            assert!(sun.into_iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-6), "{anchor} {sun:?}");
        }
    }

    #[test]
    fn screen_matches_scalar_rounding_at_byte_boundaries() {
        for n in 0..=255 {
            let s = (n as f32 + 0.5) / 255.;
            let scatter = [s.next_down(), s, s.next_up(), s];
            let mut pixel = [0; 4];
            screen(&mut pixel, scatter);
            assert_eq!(pixel, scatter.map(|x| (255. * x).round() as u8));
        }
    }

    #[test]
    fn opaque_screen_matches_individual_pixels_across_chunks_and_tails() {
        let a = [1., 0., 0.5, 1.];
        let b = [0., 0.9, 0.125, 1.];
        for len in 1..=SPAN {
            let step: [f32; 4] = std::array::from_fn(|c| (b[c] - a[c]) / len as f32);
            let mut row: [[u8; 4]; SPAN] = std::array::from_fn(|i| {
                let x = i as u8 * 17;
                [x, 255 - x, x ^ 0x55, 255]
            });
            let mut expected = row;
            for (i, pixel) in expected[..len].iter_mut().enumerate() {
                for c in 0..3 {
                    let dst = pixel[c] as f32;
                    let scatter = a[c] + i as f32 * step[c];
                    pixel[c] = (dst + (255. - dst) * scatter).round() as u8;
                }
            }
            screen_span(&mut row[..len], a, step);
            assert_eq!(row, expected, "span length {len}");
        }
    }

    #[test]
    fn dark_endpoints_still_require_the_midpoint_test() {
        let mut sample = |x: usize| Some(([if x == 8 { 1. } else { 0. }; 4], true));
        let mut row = [[20, 30, 40, 255]; 16];
        draw_span(&mut row, 0, sample(0), sample(16), &mut sample);
        assert_eq!(row[8], [255; 4]);
        assert_eq!(row[2], [20, 30, 40, 255]);
    }

    #[test]
    fn smooth_opaque_spans_need_few_samples_but_low_alpha_is_exact() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let mut sample = |x: usize| {
            calls.set(calls.get() + 1);
            Some(([x as f32 / 32.; 4], true))
        };
        let mut row = [[0, 0, 0, 255]; 16];
        draw_span(&mut row, 0, sample(0), sample(16), &mut sample);
        // Both ends, the middle and, as this chord is steep, one more.
        assert_eq!(calls.get(), 4);
        for (i, pixel) in row.into_iter().enumerate() {
            assert_eq!(pixel, [(i * 8) as u8, (i * 8) as u8, (i * 8) as u8, 255]);
        }
        calls.set(0);
        let mut gentle = |x: usize| sample(x).map(|(rgba, ground)| (rgba.map(|v| v / 64.), ground));
        draw_span(&mut [[0, 0, 0, 255]; 16], 0, gentle(0), gentle(16), &mut gentle);
        assert_eq!(calls.get(), 3);
        let mut translucent = [[0, 0, 0, 1]; 16];
        calls.set(0);
        draw_span(&mut translucent, 0, sample(0), sample(16), &mut sample);
        assert_eq!(calls.get(), 17);
    }

    #[test]
    fn interpolation_respects_both_silhouettes_and_the_exclusive_end() {
        let mut sample = |i| match i {
            0..=2 => None,
            3..=4 => Some(([0.3; 4], false)),
            _ => Some(([0.7; 4], true)),
        };
        for length in 1..=16 {
            let mut row = vec![[0; 4]; length];
            draw_span(&mut row, 0, sample(0), sample(length), &mut sample);
            for (i, px) in row.into_iter().enumerate() {
                let mut expected = [0; 4];
                if let Some((color, _)) = sample(i) {
                    screen(&mut expected, color);
                }
                assert_eq!(px, expected, "width {length}, pixel {i}");
            }
        }
    }

    /// Every pixel by itself.
    fn draw_tilted_plainly(air: &Air, target: &mut Target, axis: [f32; 2]) -> [usize; 2] {
        let [x0, y0, x1, y1] = target.clip;
        let middle = [target.w, target.h].map(|n| n as f32 * 0.5);
        let mut seen = [0; 2];
        for (y, x) in (y0..y1).flat_map(|y| (x0..x1).map(move |x| (y, x))) {
            // At the limb a pixel can depend on how its ray is rounded.
            let ray = normalize(air.tilted_ray(axis, x as f32 + 0.5 - middle[0], middle[1] - y as f32 - 0.5));
            if let Some((rgba, ground)) = integrate(air.camera, ray, air.sun, &[]) {
                seen[usize::from(ground)] += 1;
                screen(&mut target.px[y * target.w + x], rgba.map(|v| v * air.blend));
            }
        }
        seen
    }

    #[derive(Debug, Clone)]
    struct Tilted {
        size: [usize; 2],
        clip: [f32; 4],
        /// Earth radii from the center of the globe, and the angle between that and the axis of the camera.
        far: f32,
        axis: f32,
        roll: f32,
        focal: f32,
        sun: [f32; 2],
        blend: f32,
        alpha: u8,
    }

    impl Tilted {
        /// The largest difference from `draw_tilted_plainly`, and how many pixels show the halo and the ground.
        fn compare(&self) -> (u8, [usize; 2]) {
            let [w, h] = self.size;
            let axis: [f32; 2] = self.axis.to_radians().sin_cos().into();
            let ((sa, ca), (sp, cp)) = (self.sun[0].sin_cos(), self.sun[1].sin_cos());
            let air = Air {
                camera: [0., 0., self.far * EARTH],
                focal: self.focal * h as f32,
                sun: normalize([ca * sp, sa * sp, cp]),
                blend: self.blend,
                tilt: Some(axis),
                roll: self.roll.to_radians().sin_cos().into(),
            };
            // Only some of the pixels are opaque, so that spans of both kinds and mixed ones occur.
            let px: Vec<_> = (0..w * h)
                .map(|i| if i % w / 24 % 3 == 1 { [20, 40, 60, self.alpha] } else { [30, 90, 160, 255] })
                .collect();
            let [a, b, c, d] = self.clip;
            let part = |a: f32, b: f32, n: usize| [a.min(b), a.max(b)].map(|v| (v * n as f32).round() as usize);
            let ([x0, x1], [y0, y1]) = (part(a, b, w), part(c, d, h));
            let mut targets = [0, 1].map(|_| Target::from_pixels(w, h, px.clone()));
            for target in &mut targets {
                target.clip = [x0, y0, x1, y1];
            }
            let [fast, plain] = &mut targets;
            air.draw_tilted(fast, axis, [fast.w, fast.h].map(|n| n as f32 * 0.5));
            let seen = draw_tilted_plainly(&air, plain, axis);
            let pairs = fast.px.as_flattened().iter().zip(plain.px.as_flattened());
            (pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0), seen)
        }
    }

    fn tilted() -> impl Strategy<Value = Tilted> {
        let edge = |end: f32| prop_oneof![3 => Just(end), 1 => 0f32..=1.];
        let angle = prop_oneof![1 => Just(0f32), 1 => Just(90.), 1 => Just(180.), 4 => -180f32..180.];
        (
            [1usize..200, 1usize..48],
            (edge(0.), edge(1.), edge(0.), edge(1.)),
            prop_oneof![1 => 1.02f32..1.3, 2 => 1.3f32..12.],
            prop_oneof![1 => Just(0f32), 6 => 0f32..90.],
            angle,
            0.5f32..3.,
            [-PI..PI, 0f32..PI],
            prop_oneof![1 => Just(1f32), 1 => 0.01f32..1.],
            prop_oneof![1 => Just(255u8), 1 => Just(0), 1 => any::<u8>()],
        )
            .prop_map(|(size, (a, b, c, d), far, axis, roll, focal, sun, blend, alpha)| Tilted {
                size,
                clip: [a, b, c, d],
                far,
                axis,
                roll,
                focal,
                sun,
                blend,
                alpha,
            })
    }

    proptest! {
        #![proptest_config(crate::proptests::cases(256))]

        /// A chord may be a quarter of a code away at its middle, which can round to the next one. Elsewhere
        /// it can be a little further off: 3 of 48,000 views with the edge of the night in sight had a pixel two
        /// codes away, and none more.
        #[test]
        fn tilted_spans_match_single_pixels(view in tilted()) {
            let (worst, _) = view.compare();
            prop_assert!(worst <= 2, "{worst}");
        }
    }

    /// Chords across the edge of the night that fit at their middle and were up to eight codes away elsewhere.
    #[test]
    fn steep_chords_are_checked_beside_their_middle() {
        let view = |size, far, axis, focal, sun, blend| Tilted {
            size,
            clip: [0., 1., 0., 1.],
            far,
            axis,
            roll: 90.,
            focal,
            sun,
            blend,
            alpha: 255,
        };
        for view in [
            view([110, 43], 2.510139, 9.599122, 0.99587953, [-2.3864698, 0.9245828], 0.3603228),
            view([115, 41], 3.1110175, 4.8177075, 0.9641985, [-0.6238197, 0.9264543], 0.34910065),
        ] {
            let (worst, _) = view.compare();
            assert!(worst <= 2, "{worst} {view:?}");
        }
    }

    #[test]
    fn rays_away_from_the_globe_meet_no_air() {
        for far in [1.02, 1.4, 12.] {
            for lean in [0., 0.05, 0.2, 0.6] {
                let ray = normalize([lean, 0., 1.]);
                assert!(integrate([0., 0., far * EARTH], ray, [0., 0., 1.], &[]).is_none(), "{far} {lean}");
            }
        }
    }

    #[test]
    fn tilted_views_show_the_halo_and_the_ground() {
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        let mut shown = [0; 2];
        for _ in 0..64 {
            let (_, seen) = tilted().new_tree(&mut runner).unwrap().current().compare();
            shown = [0, 1].map(|k| shown[k] + usize::from(seen[k] > 0));
        }
        assert!(shown.iter().all(|n| *n >= 16), "{shown:?}");
    }
}
