//! Orthographic buildings on tiles, with perspective roofs and walls in Mercator views.
//!
//! Draws extruded building roofs into a per-layer height buffer (`height`, sloped `z(x, y)` for
//! `fill-extrusion-roof-*` shapes, and `base`), evaluates ground ambient occlusion from scanline
//! segments or a distance transform, sweeps directional shadows (`light.shadow-intensity`)
//! along the sun vector (including detached shadows for elevated `fill-extrusion-base > 0` spans),
//! and composites once with `fill-extrusion-opacity`.

use super::fill::{Building, Buildings, RoofShape};
use super::light::{Occlusion, SceneLight, SunDirection};
use super::{Ctx, Layer, Target, TileFeatures, raster};
use crate::expression::style::{Light, Paint, RootProperties};
use crate::tile::mercator_lat;

mod field;
mod pattern;
mod perspective;

use pattern::Pattern;

pub(crate) use field::Kept;

const EARTH_CIRCUMFERENCE_M: f64 = 40_075_016.685_578_49;
const MAX_PAD_PX: usize = 256;

#[derive(Clone, Copy, Debug)]
struct LightParams {
    /// Position of the light in screen space (`x` right, `y` down, `z` up). Its length is the
    /// radial coordinate of `light.position`, which scales direct light as in GL JS.
    dir: [f32; 3],
    /// Unit shadow travel direction in screen XY (away from light).
    shadow_xy: [f64; 2],
    /// Clockwise from north to the light.
    azimuth_deg: f64,
    /// `tan(polar)`: shadow length in pixels per pixel of vertical height.
    tan_polar: f64,
    /// Directional sunlight RGB in `[0, 1]`.
    color: [f32; 3],
    /// Directional sunlight intensity in `[0, 1]`.
    intensity: f32,
    /// Shadow intensity in `[0, 1]`.
    shadow_intensity: f32,
    /// Ambient light RGB (`ambient_color * ambient_intensity`) when explicitly specified.
    explicit_ambient: Option<[f32; 3]>,
    /// Ambient share of total horizontal ground illumination (`amb / (amb + dir)`), attenuated by Ground AO.
    ground_amb_share: [f32; 3],
    /// Direct share of total horizontal ground illumination (`dir / (amb + dir)`), attenuated by shadow.
    ground_dir_share: [f32; 3],
    /// True when all three RGB channels share the same ground illumination weights (gray/white light).
    #[cfg(simd)]
    ground_gray: bool,
    /// True when using implicit ambient with pure white directional light (`color == [1, 1, 1]`).
    #[cfg(simd)]
    white_light: bool,
}

impl LightParams {
    fn eval(light: Option<&RootProperties<Light>>, ctx: &Ctx) -> Self {
        let parsed = SceneLight::eval(light, ctx);
        let radius = parsed.radius;
        let color = parsed.color;
        let intensity = parsed.intensity;
        let shadow_intensity = parsed.shadow_intensity;

        // Bound the horizontal extent of CPU shadow sweeps near the horizon.
        let polar = parsed.polar_deg.clamp(0.0, 88.0).to_radians();
        let sun = SunDirection::new(parsed.screen_azimuth_rad(ctx), polar);
        let dir = sun.vector(radius);

        let explicit_ambient = parsed.ambient();

        // Separate horizontal ground irradiance into ambient (occluded by Ground AO) and direct
        // sunlight (occluded by directional shadow):
        //   factor[c] = (amb[c] * ao + dir[c] * (1 - shadow * shadow_intensity)) / (amb[c] + dir[c])
        // Avoids darkening sunlit direct light with AO or double-multiplying AO over shadows.
        let direct_scalar = intensity * dir[2].clamp(0.0, 1.0) as f32;
        let implicit_amb_i = 1.0 - intensity;
        let mut ground_amb_share = [0.0f32; 3];
        let mut ground_dir_share = [0.0f32; 3];
        for c in 0..3 {
            let amb = explicit_ambient.map_or(color[c] * implicit_amb_i, |a| a[c]);
            let dir = color[c] * direct_scalar;
            let total = (amb + dir).max(1e-5);
            ground_amb_share[c] = amb / total;
            ground_dir_share[c] = dir / total;
        }

        #[cfg(simd)]
        let ground_gray = ground_amb_share[0] == ground_amb_share[1]
            && ground_amb_share[1] == ground_amb_share[2]
            && ground_dir_share[0] == ground_dir_share[1]
            && ground_dir_share[1] == ground_dir_share[2];
        #[cfg(simd)]
        let white_light = explicit_ambient.is_none() && color == [1.0, 1.0, 1.0];

        Self {
            dir: dir.map(|v| v as f32),
            shadow_xy: sun.towards.map(|v| -v),
            azimuth_deg: parsed.azimuth_deg + if parsed.anchor_map { 0. } else { ctx.transform.heading_deg() },
            tan_polar: polar.tan(),
            color,
            intensity,
            shadow_intensity,
            explicit_ambient,
            ground_amb_share,
            ground_dir_share,
            #[cfg(simd)]
            ground_gray,
            #[cfg(simd)]
            white_light,
        }
    }

    /// Shade a surface with unit normal `n` and shadow occlusion `shadow` in `[0, 1]`.
    #[inline]
    fn shade_roof(&self, base_rgb: [u8; 3], n: [f32; 3], shadow: f32) -> [u8; 3] {
        let base = base_rgb.map(|v| f32::from(v) / 255.0);
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let peak = (1.0 - luminance + self.intensity).max(1.0);
        let low = 1.0 - self.intensity;
        let facing = self.facing(n) * (1.0 - shadow * self.shadow_intensity);
        let direct = (peak - low) * facing;
        let mut out = [0u8; 3];
        if let Some(amb) = self.explicit_ambient {
            for c in 0..3 {
                let lighting = amb[c] + direct * self.color[c];
                let v = ((base[c] + 0.03) * lighting).clamp(0.0, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        } else {
            let implicit_light = low + direct;
            for c in 0..3 {
                let minimum = 0.3 * (1.0 - self.color[c]);
                let v = ((base[c] + 0.03) * implicit_light * self.color[c]).clamp(minimum, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        }
        out
    }

    /// How much a surface with unit normal `n` faces the sun, as GL JS counts it.
    fn facing(&self, n: [f32; 3]) -> f32 {
        (n[0] * self.dir[0] + n[1] * self.dir[1] + n[2] * self.dir[2]).clamp(0.0, 1.0)
    }

    fn up(&self) -> f32 {
        self.facing([0.0, 0.0, 1.0])
    }

    /// The color of a surface as in the vertex shader of GL JS. `shade` darkens a wall towards the ground.
    fn surface(&self, base: [u8; 3], facing: f32, shade: f32, shadow: f32) -> [f32; 3] {
        let base = base.map(|v| f32::from(v) / 255.0);
        let [ambient, direct] = self.shares(base, facing);
        let sun = 1.0 - shadow * self.shadow_intensity;
        std::array::from_fn(|c| ((base[c] + 0.03) * (ambient[c] + direct[c] * sun) * shade).clamp(self.darkest(c), 1.0))
    }

    /// Ambient light and sunlight on a surface with a color in `[0, 1]`.
    fn shares(&self, base: [f32; 3], facing: f32) -> [[f32; 3]; 2] {
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let low = 1.0 - self.intensity;
        let direct = ((1.0 - luminance + self.intensity).max(1.0) - low) * facing;
        [self.explicit_ambient.unwrap_or(self.color.map(|c| c * low)), self.color.map(|c| c * direct)]
    }

    fn darkest(&self, c: usize) -> f32 {
        if self.explicit_ambient.is_some() { 0.0 } else { 0.3 * (1.0 - self.color[c]) }
    }

    /// Light multiplier for ground pixels: Ground AO attenuates only ambient light while
    /// directional shadow attenuates only direct sunlight.
    #[inline]
    fn ground_factor(&self, shadow: f32, ao: f32) -> [f32; 3] {
        let sun_vis = 1.0 - shadow.clamp(0.0, 1.0) * self.shadow_intensity;
        [
            (self.ground_amb_share[0] * ao + self.ground_dir_share[0] * sun_vis).clamp(0.0, 1.0),
            (self.ground_amb_share[1] * ao + self.ground_dir_share[1] * sun_vis).clamp(0.0, 1.0),
            (self.ground_amb_share[2] * ao + self.ground_dir_share[2] * sun_vis).clamp(0.0, 1.0),
        ]
    }
}

fn uses_radial_wedges(shape: RoofShape) -> bool {
    matches!(shape, RoofShape::Pyramidal | RoofShape::Dome)
}

/// One star-shaped radial wedge `(center, v0, v1)` from a footprint's centroid to one outer edge.
/// For any point `p` inside the wedge, writing `p - center = a*(v0 - c) + b*(v1 - c)` yields the
/// exact radial fraction `t = a + b` in `[0, 1]` and constant gradient `grad_t = (dt/dx, dt/dy)`.
#[derive(Clone, Copy)]
struct RadialWedge {
    /// Edge vector `e0 = v0 - center`.
    e0: [f64; 2],
    /// Edge vector `e1 = v1 - center`.
    e1: [f64; 2],
    /// `1 / cross(e0, e1)` (positive when oriented CCW in y-down screen coordinates).
    inv_det: f64,
    /// Constant gradient `(dt/dx, dt/dy)` in pixel units inside this wedge.
    grad_t: [f64; 2],
}

#[derive(Clone)]
pub(super) struct RadialFootprint {
    center: [f64; 2],
    wedges: Vec<RadialWedge>,
}

impl RadialFootprint {
    /// Build a radial decomposition around the area-weighted centroid of `outer` if every edge
    /// faces strictly outward from the centroid (i.e. star-shaped with respect to the centroid).
    pub(super) fn from_ring(outer: &[[f64; 2]]) -> Option<Self> {
        let mut m = outer.len();
        if m >= 2 && (outer[0][0] - outer[m - 1][0]).abs() < 1e-9 && (outer[0][1] - outer[m - 1][1]).abs() < 1e-9 {
            m -= 1;
        }
        if m < 3 {
            return None;
        }
        let ring = &outer[..m];

        // Area-weighted polygon centroid (exact for regular/irregular convex rings).
        let mut area2 = 0.0;
        let mut cx = 0.0;
        let mut cy = 0.0;
        for i in 0..m {
            let p = ring[i];
            let q = ring[(i + 1) % m];
            let cross = p[0] * q[1] - q[0] * p[1];
            area2 += cross;
            cx += (p[0] + q[0]) * cross;
            cy += (p[1] + q[1]) * cross;
        }
        if area2.abs() < 1e-6 {
            return None;
        }
        let center = [cx / (3.0 * area2), cy / (3.0 * area2)];
        let ccw = area2 > 0.0;

        let mut wedges = Vec::with_capacity(m);
        for i in 0..m {
            let (v0, v1) = if ccw { (ring[i], ring[(i + 1) % m]) } else { (ring[(i + 1) % m], ring[i]) };
            let e0 = [v0[0] - center[0], v0[1] - center[1]];
            let e1 = [v1[0] - center[0], v1[1] - center[1]];
            let det = e0[0] * e1[1] - e0[1] * e1[0];
            if det <= 1e-6 {
                // Non-star-shaped edge relative to centroid; fall back to OBB frame.
                return None;
            }
            let inv_det = 1.0 / det;
            // For p - c = [rx, ry]:
            //   a = (rx * e1.y - ry * e1.x) / det
            //   b = (e0.x * ry - e0.y * rx) / det
            //   t = a + b = (rx * (e1.y - e0.y) + ry * (e0.x - e1.x)) / det
            let grad_t = [(e1[1] - e0[1]) * inv_det, (e0[0] - e1[0]) * inv_det];
            wedges.push(RadialWedge { e0, e1, inv_det, grad_t });
        }
        Some(Self { center, wedges })
    }

    /// Return `(t, grad_t)` for point `p` inside the star-shaped footprint.
    #[inline]
    pub(super) fn eval(&self, p: [f64; 2]) -> Option<(f64, [f64; 2])> {
        let rx = p[0] - self.center[0];
        let ry = p[1] - self.center[1];
        for w in &self.wedges {
            let a = (rx * w.e1[1] - ry * w.e1[0]) * w.inv_det;
            if a < -1e-6 {
                continue;
            }
            let b = (w.e0[0] * ry - w.e0[1] * rx) * w.inv_det;
            if b < -1e-6 {
                continue;
            }
            let t = (a + b).clamp(0.0, 1.0);
            return Some((t, w.grad_t));
        }
        None
    }
}

// Flat roofs have a single normal. Precompute both endpoints and per-material
// lighting constants so fractional shadows avoid per-pixel luminance/ndotl math.
struct RoofPaint {
    opacity: f32,
    color: [u8; 3],
    sunlit: [u8; 3],
    shaded: [u8; 3],
    base_plus: [f32; 3],
    direct0: f32,
}

impl RoofPaint {
    fn new(light: &LightParams, color: [u8; 3], opacity: f32) -> Self {
        let up = [0.0, 0.0, 1.0];
        let base = color.map(|v| f32::from(v) / 255.0);
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let peak = (1.0 - luminance + light.intensity).max(1.0);
        let low = 1.0 - light.intensity;
        let ndotl = light.dir[2].clamp(0.0, 1.0);
        Self {
            color,
            opacity,
            sunlit: light.shade_roof(color, up, 0.0),
            shaded: light.shade_roof(color, up, 1.0),
            base_plus: [base[0] + 0.03, base[1] + 0.03, base[2] + 0.03],
            direct0: (peak - low) * ndotl,
        }
    }

    #[inline]
    fn lit_flat(&self, light: &LightParams, shadow: f32) -> [u8; 3] {
        if shadow == 0.0 {
            return self.sunlit;
        }
        if shadow == 1.0 {
            return self.shaded;
        }
        let direct = self.direct0 * (1.0 - shadow * light.shadow_intensity);
        let mut out = [0u8; 3];
        if let Some(amb) = light.explicit_ambient {
            for c in 0..3 {
                let v = (self.base_plus[c] * (amb[c] + direct * light.color[c])).clamp(0.0, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        } else {
            let implicit_light = (1.0 - light.intensity) + direct;
            for c in 0..3 {
                let minimum = 0.3 * (1.0 - light.color[c]);
                let v = (self.base_plus[c] * implicit_light * light.color[c]).clamp(minimum, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        }
        out
    }

    #[inline]
    fn lit(&self, light: &LightParams, normal: [f32; 3], shadow: f32) -> [u8; 3] {
        if normal[2] == 1.0 && normal[0] == 0.0 && normal[1] == 0.0 {
            return self.lit_flat(light, shadow);
        }
        light.shade_roof(self.color, normal, shadow)
    }
}

/// What a sloped roof leaves in each visible pixel.
enum Slopes<'a> {
    /// For shadows and patterns, which change the light later. Empty if all roofs are flat.
    Normals(&'a mut [[f32; 3]]),
    /// The color, for one paint without them. Most pixels repeat the last normal.
    Colors { buf: &'a mut [[u8; 4]], light: &'a LightParams, paint: &'a RoofPaint, last: ([f32; 3], [u8; 4]) },
}

impl Slopes<'_> {
    #[cfg(simd)]
    fn is_empty(&self) -> bool {
        matches!(self, Self::Normals(buf) if buf.is_empty())
    }

    #[inline(always)]
    fn set(&mut self, i: usize, normal: [f32; 3]) {
        match self {
            Self::Normals(buf) => {
                if !buf.is_empty() {
                    buf[i] = normal;
                }
            }
            Self::Colors { buf, light, paint, last } => {
                if last.0 != normal {
                    let [r, g, b] = paint.lit(light, normal, 0.);
                    *last = (normal, [r, g, b, 255]);
                }
                buf[i] = last.1;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum RoofFace {
    Triangle([[f64; 2]; 3]),
    Quad([[f64; 2]; 4]),
}

impl RoofFace {
    /// Call `f(y, x0, x1)` for each run of covered samples, in thirds of a pixel of a buffer
    /// with an origin and a size.
    #[inline(always)]
    fn runs(&self, (origin_x, origin_y, bw, bh): (f64, f64, usize, usize), mut f: impl FnMut(usize, usize, usize)) {
        // Reflect X to preserve right/bottom inclusion. The odd grid keeps
        // center samples for AO and shadows while unioning edge coverage.
        let width = 3 * bw;
        let clip = [0, 0, width, 3 * bh];
        let project = |p: [f64; 2]| [(bw as f64 - (p[0] - origin_x)) * 3.0, (p[1] - origin_y) * 3.0];
        let run = |y: usize, left: usize, right: usize| f(y, width - right, width - left);
        match *self {
            Self::Triangle(t) => {
                if let Some(setup) = raster::Setup::new(clip, t.map(project)) {
                    setup.runs_banded(run);
                }
            }
            Self::Quad(q) => {
                if let Some(setup) = raster::Setup::quad(clip, q.map(project)) {
                    setup.runs_banded(run);
                }
            }
        }
    }

    // The runs of a convex face arrive in subrow order. Group them so
    // height, material and edge coverage are updated once per pixel row.
    #[inline(always)]
    fn pixel_rows(&self, bounds: (f64, f64, usize, usize), mut flush: impl FnMut(usize, [(usize, usize); 3])) {
        let mut current = usize::MAX;
        let mut row_end = 0usize;
        let mut sub = [(0, 0); 3];
        self.runs(bounds, |sy, left, right| {
            if sy >= row_end {
                if current != usize::MAX {
                    flush(current, sub);
                    if sy < row_end + 3 {
                        current += 1;
                        row_end += 3;
                    } else {
                        current = sy / 3;
                        row_end = current * 3 + 3;
                    }
                } else {
                    current = sy / 3;
                    row_end = current * 3 + 3;
                }
                sub = [(0, 0); 3];
            }
            sub[sy - (row_end - 3)] = (left, right);
        });
        if current != usize::MAX {
            flush(current, sub);
        }
    }
}

// A roof's height and normal depend on the sample position, not on which
// triangle owns it. Joining convex pairs removes an internal edge and gives
// the span kernels longer runs, even for narrow buildings.
fn append_faces(out: &mut Vec<RoofFace>, points: &[[f64; 2]], indices: &[[u32; 3]]) {
    let mut triangles = indices.iter().copied().peekable();
    while let Some(a) = triangles.next() {
        let a_idx = a.map(|i| i as usize);
        if let Some(&b) = triangles.peek()
            && let Some(q) = raster::convex_quad(a_idx, b.map(|i| i as usize), points)
        {
            out.push(RoofFace::Quad(q));
            triangles.next();
        } else {
            out.push(RoofFace::Triangle(a_idx.map(|i| points[i])));
        }
    }
}

struct FeatureShape {
    faces: std::ops::Range<usize>,
    bbox: [f64; 4],
    height: f32,
    base: f32,
    eaves: f32,
    opacity: f32,
    color: [u8; 3],
    roof_shape: RoofShape,
    /// Oriented bounding box frame `(center, axis_u, axis_v, half_u, half_v)` for pitched roofs.
    frame: RoofFrame,
    /// Exact radial wedge decomposition of the outer footprint for `pyramidal` and `dome`.
    radial: Option<RadialFootprint>,
}

#[derive(Clone, Copy, Default)]
struct RoofFrame {
    center: [f64; 2],
    /// Unit descent axis (perpendicular to ridge for gabled/round/saltbox).
    u: [f64; 2],
    /// Unit ridge axis.
    v: [f64; 2],
    half_u: f64,
    half_v: f64,
}

impl RoofFrame {
    fn compute(pts: &[[f64; 2]], explicit_dir: Option<f64>) -> Self {
        let m = pts.len();
        if m == 0 {
            return Self { center: [0.0; 2], u: [1.0, 0.0], v: [0.0, 1.0], half_u: 1.0, half_v: 1.0 };
        }
        let u = if let Some(rad) = explicit_dir {
            // Azimuth clockwise from north -> screen (sin, -cos)
            [rad.sin(), -rad.cos()]
        } else {
            RoofShape::default_axis(pts)
        };
        let v = [-u[1], u[0]];
        let (mut min_u, mut max_u) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_v, mut max_v) = (f64::INFINITY, f64::NEG_INFINITY);
        for &p in pts {
            let pu = p[0] * u[0] + p[1] * u[1];
            let pv = p[0] * v[0] + p[1] * v[1];
            min_u = min_u.min(pu);
            max_u = max_u.max(pu);
            min_v = min_v.min(pv);
            max_v = max_v.max(pv);
        }
        let cu = 0.5 * (min_u + max_u);
        let cv = 0.5 * (min_v + max_v);
        let center = [u[0] * cu + v[0] * cv, u[1] * cu + v[1] * cv];
        let half_u = (0.5 * (max_u - min_u)).max(1e-3);
        let half_v = (0.5 * (max_v - min_v)).max(1e-3);
        Self { center, u, v, half_u, half_v }
    }
}

/// Meters per physical pixel at the viewport center.
fn meters_per_pixel(ctx: &Ctx) -> f64 {
    let t = ctx.transform;
    if let Some(warp) = t.warp() {
        return warp.meters_per_pixel().unwrap_or(f64::NAN);
    }
    let lat_deg = mercator_lat(t.center[1] / t.world_size);
    let cos_lat = lat_deg.to_radians().cos().max(1e-3);
    (EARTH_CIRCUMFERENCE_M * cos_lat) / (t.world_size * t.pixel_ratio)
}

/// Tile units to coordinates of the CRS of a projected output, moved by `fill-extrusion-translate`.
fn tile_to_crs<'a>(ctx: &'a Ctx, tile: &super::RenderTile, tr: [f64; 2]) -> Option<impl Fn([f64; 2]) -> [f64; 2] + 'a> {
    let warp = ctx.transform.warp()?;
    // Where a fill draws the same point.
    let (project, ..) = ctx.tile_to_crs(tile, super::Granularity::Fill)?;
    let (to_world, size) = (ctx.tile_to_world(tile), ctx.transform.world_size);
    Some(move |p| {
        if tr == [0.; 2] {
            return project(p);
        }
        let w = to_world(p);
        warp.world_to_crs([(w[0] + tr[0]) / size, (w[1] + tr[1]) / size])
    })
}

/// Tile units to output pixels, moved by `fill-extrusion-translate`.
fn tile_to_screen<'a>(layer: &Layer, ctx: &'a Ctx, tile: &super::RenderTile) -> impl Fn([f64; 2]) -> [f64; 2] + 'a {
    let tr = ctx.translate(layer, "fill-extrusion", tile);
    let (to_world, to_crs) = (ctx.tile_to_world(tile), tile_to_crs(ctx, tile, tr));
    move |p| {
        if let (Some(warp), Some(to_crs)) = (ctx.transform.warp(), &to_crs) {
            return warp.crs_to_screen(to_crs(p));
        }
        let w = to_world(p);
        ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
    }
}

/// Whether a projected output has no place for some of the points.
fn off_map(ctx: &Ctx, points: &[[f64; 2]]) -> bool {
    ctx.transform.is_projected() && points.iter().flatten().any(|v| !v.is_finite())
}

fn clockwise(ring: &[[f64; 2]]) -> bool {
    ring.iter().zip(ring.iter().cycle().skip(1)).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f64>() > 0.
}

/// Whether a footprint lies in the buffer of its tile while the tile that has all of it is drawn too.
/// The buffer cuts footprints, and a raised roof would follow the cut one.
fn repeated(tiles: &[TileFeatures], i: usize, outer: &[[f64; 2]]) -> bool {
    let beyond =
        |k: usize| i64::from(outer.iter().all(|p| p[k] > super::EXTENT)) - i64::from(outer.iter().all(|p| p[k] < 0.0));
    let (dx, dy) = (beyond(0), beyond(1));
    if dx == 0 && dy == 0 {
        return false;
    }
    has_neighbor(tiles, i, [dx, dy])
}

fn has_neighbor(tiles: &[TileFeatures], i: usize, [dx, dy]: [i64; 2]) -> bool {
    let place = |tile: &super::RenderTile| {
        let id = tile.canonical;
        (id.z, i64::from(id.x) + (i64::from(tile.wrap) << id.z), i64::from(id.y))
    };
    let (z, x, y) = place(&tiles[i].tile);
    tiles.iter().any(|tf| place(&tf.tile) == (z, x + dx, y + dy))
}

/// What the heights of a roof follow besides its footprint.
#[derive(Clone, Copy)]
struct Raised {
    shape: RoofShape,
    height: f32,
    base: f32,
    roof_height: Option<f64>,
    direction: Option<f64>,
}

impl Raised {
    /// `at` is a point of the footprint in tile units.
    fn new(b: &Building, ctx: &Ctx, tile: &super::RenderTile, at: [f64; 2]) -> Self {
        // Up in a projected output is the y axis of its CRS, not north.
        let north = |deg: f64| {
            let turn = ctx.transform.warp().map_or(0., |warp| {
                let project = Ctx::tile_projector(warp, tile);
                let (a, b) = (project(at), project([at[0], at[1] - 16.]));
                (b[0] - a[0]).atan2(b[1] - a[1]).to_degrees()
            });
            if turn.is_finite() { deg + turn } else { deg }
        };
        let (height, base) = (b.height as f32, b.base as f32);
        Self { shape: b.shape, height, base, roof_height: b.roof_height, direction: b.roof_direction.map(north) }
    }

    /// The frame over `outer` in output pixels, the height of the eaves, and the radial faces.
    fn over(&self, outer: &[[f64; 2]], bearing_deg: f64, m_per_px: f64) -> (RoofFrame, f32, Option<RadialFootprint>) {
        let Self { shape, height, base, roof_height, direction } = *self;
        if shape == RoofShape::Flat {
            return (RoofFrame::default(), height, None);
        }
        let frame = RoofFrame::compute(outer, direction.map(|deg| (deg - bearing_deg).to_radians()));
        let rise = roof_height.map_or_else(
            || {
                let half_m = frame.half_u.min(frame.half_v) * m_per_px;
                (RoofShape::default_rise(half_m) as f32).min(height - base)
            },
            |rise| rise as f32,
        );
        let eaves = (height - rise.max(0.0)).max(base);
        (frame, eaves, uses_radial_wedges(shape).then(|| RadialFootprint::from_ring(outer)).flatten())
    }
}

// Tile views sample the roof at the query point, including curved and
// radial profiles. A single profile is shared by the footprint's triangles.
pub(crate) struct TileRoof(perspective::Roof);
impl TileRoof {
    pub(crate) fn height(&self, p: [f64; 2]) -> f64 {
        f64::from(self.0.at(p).0)
    }
}

// Both drawing and deferred queries use the same level footprint, then
// project each clipped roof and wall with the tilt of the ground.
fn ground_and_tilt<'a>(
    ctx: &'a Ctx<'_>,
    level: Option<&'a (crate::tile::Transform, [f64; 2])>,
) -> (Option<Ctx<'a>>, Option<perspective::Tilt>) {
    match level {
        Some((t, pitch)) => (Some(ctx.seen_by(t)), Some(perspective::Tilt::new(t, *pitch, t.roll_deg))),
        None => (None, None),
    }
}

pub(crate) fn query(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    perspective: bool,
    index: &mut crate::FeatureIndex,
) {
    let level = ctx.transform.before_tilt();
    let (above, tilt) = ground_and_tilt(ctx, level.as_ref());
    let ctx = above.as_ref().unwrap_or(ctx);
    let tilt = tilt.as_ref();
    if ctx.transform.warp().is_some_and(|w| w.is_globe()) || tiles.is_empty() {
        return;
    }
    let m_per_px = meters_per_pixel(ctx);
    if !m_per_px.is_finite() {
        return;
    }
    let buildings = Buildings::new(layer, ctx, tiles);
    if perspective {
        let light = LightParams::eval(ctx.light, ctx);
        return perspective::draw(
            perspective::Output::Hits(clip, index),
            layer,
            ctx,
            tiles,
            &buildings,
            &light,
            buildings.uniform_opacity(),
            None,
            tilt,
        );
    }
    visit_roofs(layer, ctx, tiles, &buildings, clip.map(|v| v as f64), m_per_px, Some(index), |_, _, _, _| {});
}

#[allow(clippy::too_many_arguments)]
fn visit_roofs<'a>(
    layer: &Layer,
    ctx: &Ctx<'a>,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    [cull_min_x, cull_min_y, cull_max_x, cull_max_y]: [f64; 4],
    m_per_px: f64,
    mut index: Option<&mut crate::FeatureIndex>,
    mut visit: impl FnMut(FeatureShape, &[[f64; 2]], &[[u32; 3]], Option<Pattern<'a>>),
) {
    let mut screen = Vec::new();
    let mut clipped = Vec::new();
    let mut placed = None;
    buildings.visit(|i, building| {
        if !building.is_area() {
            return;
        }
        let tile = &tiles[i].tile;
        if placed.as_ref().is_none_or(|&(of, _, _)| of != i) {
            // Keep the outer buffer when no neighboring tile supplies the
            // shadow casters just beyond the view.
            let sides = [[-1, 0], [1, 0], [0, -1], [0, 1]].map(|d| has_neighbor(tiles, i, d));
            placed = Some((i, tile_to_screen(layer, ctx, tile), sides));
        }
        let Some((_, to_screen, sides)) = &placed else { return };
        let (height, base) = (building.height as f32, building.base as f32);
        for footprint in building.footprints() {
            if footprint.triangles.is_empty() || repeated(tiles, i, &footprint.points[..footprint.ring_lens[0]]) {
                continue;
            }
            screen.clear();
            screen.extend(footprint.points.iter().map(|&p| to_screen(p)));
            if off_map(ctx, &screen) {
                continue;
            }
            let outer = &screen[..footprint.ring_lens[0]];
            let (mut min_x, mut min_y, mut max_x, mut max_y) =
                (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for &[x, y] in outer {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
            if max_x <= cull_min_x || min_x >= cull_max_x || max_y <= cull_min_y || min_y >= cull_max_y {
                continue;
            }
            let (frame, eaves, radial) =
                Raised::new(building, ctx, tile, footprint.points[0]).over(outer, ctx.transform.bearing_deg, m_per_px);
            // Flat tile roofs can extend out of view to supply shadow and AO
            // samples. A pitched copy has its own slopes, so cut it at the seam.
            let triangles = if height > eaves || index.is_some() {
                footprint.roof_triangles(&mut screen, to_screen, *sides, &mut clipped)
            } else {
                footprint.triangles.as_chunks::<3>().0
            };
            if (height > eaves && triangles.is_empty()) || off_map(ctx, &screen) {
                continue;
            }
            if let Some(hits) = &mut index {
                let roof = (height > eaves).then(|| {
                    std::sync::Arc::new(TileRoof(perspective::Roof {
                        shape: building.shape,
                        frame,
                        radial: radial.clone(),
                        eaves,
                        rise: height - eaves,
                        m_per_px,
                    }))
                });
                for tri in triangles {
                    hits.tile_roof(
                        tri.map(|i| {
                            let [x, y] = screen[i as usize];
                            [x, y, f64::from(height)]
                        }),
                        roof.clone(),
                    );
                }
            }
            let triangles = if height > eaves { triangles } else { footprint.triangles.as_chunks::<3>().0 };
            visit(
                FeatureShape {
                    faces: 0..0,
                    bbox: [min_x, min_y, max_x, max_y],
                    height,
                    base,
                    eaves,
                    opacity: building.opacity,
                    color: building.roof,
                    roof_shape: building.shape,
                    frame,
                    radial,
                },
                &screen,
                triangles,
                building.pattern.map(|image| Pattern::new(ctx, layer, tile, image)),
            );
        }
        if let Some(hits) = &mut index {
            hits.finish_feature(&tiles[i], building.feature);
        }
    });
}

/// Draw a `fill-extrusion` layer with ground AO and directional shadows. Map tiles look at
/// every roof from straight above, so that separate tiles meet. Other views have a `perspective`.
pub fn draw_fill_extrusion(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    perspective: bool,
    partial: bool,
    mut index: Option<&mut crate::FeatureIndex>,
) {
    if let Some(hits) = &mut index {
        hits.begin_layer(layer, target.clip);
    }
    let level = ctx.transform.before_tilt();
    let (above, tilt) = ground_and_tilt(ctx, level.as_ref());
    let ctx = above.as_ref().unwrap_or(ctx);
    let tilt = tilt.as_ref();
    if ctx.transform.warp().is_some_and(|w| w.is_globe()) || tiles.is_empty() {
        return;
    }
    let buildings = Buildings::new(layer, ctx, tiles);
    let opacity = buildings.uniform_opacity();
    if opacity == Some(0.) {
        if perspective
            && !partial
            && let Some(store) = ctx.shadow_strips
        {
            store.borrow_mut().remove(layer.id());
        }
        return;
    }
    let ground = Occlusion::ground(layer, ctx);
    let ao_intensity = ground.intensity as f32;
    let ao_radius_m = ground.radius;

    let mut light = LightParams::eval(ctx.light, ctx);
    // A uniform opacity scales the light once. Otherwise each ray tracks its casters' weights.
    light.shadow_intensity *= opacity.unwrap_or(1.);
    let m_per_px = meters_per_pixel(ctx);
    if !m_per_px.is_finite() {
        return;
    }
    let ao_radius_px = if ao_intensity > 0.0 && ao_radius_m > 0.0 { (ao_radius_m / m_per_px) as f32 } else { 0.0 };

    let [cx0, cy0, cx1, cy1] = target.clip;
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }
    if perspective {
        let casts_shadows = light.shadow_intensity > 0.0 && light.tan_polar > 1e-4;
        let field = (ao_radius_px > 0.0 || casts_shadows).then(|| {
            let ao =
                field::Ao { intensity: if ao_radius_px > 0.0 { ao_intensity } else { 0.0 }, radius_m: ao_radius_m };
            // A roof or wall hides the ground nearer to the center of the view, which can be outside a partial clip.
            field::field(layer, ctx, tiles, &buildings, &light, &ao, m_per_px, partial, |height| {
                if let Some(tilt) = tilt {
                    return tilt.receivers([target.w, target.h].map(|v| v as f64));
                }
                let [l, t, r, b] = perspective::hidden_margin(ctx, target.clip, height / m_per_px).map(|v| v as f64);
                let (x, y) = ([cx0 as f64 - l, cx1 as f64 + r], [cy0 as f64 - t, cy1 as f64 + b]);
                vec![[x[0], y[0]], [x[1], y[0]], [x[1], y[1]], [x[0], y[1]]]
            })
        });
        let field = field.flatten();
        // Without a shadow, only the ground needs the field.
        let seen = field.as_ref().filter(|_| casts_shadows).map(|(f, g)| (f, g));
        // Opaque buildings leave less ground to darken.
        let opaque = opacity == Some(1.) && !layer.paint_properties().is_set(Paint::FillExtrusionPattern);
        if opaque {
            perspective::draw(
                perspective::Output::Frame(target, index.take()),
                layer,
                ctx,
                tiles,
                &buildings,
                &light,
                opacity,
                seen,
                tilt,
            );
        }
        if let Some((field, grid)) = &field {
            let shades = field::Shades::new(&light);
            let step = field::Field::row_step(grid);
            let shade = |x: usize, y: usize, px: &mut [[u8; 4]]| {
                let Some(tilt) = tilt else { return field.shade_row(grid, step, &shades, x, y, px) };
                if !tilt.keeps_rows() {
                    for (i, px) in px.iter_mut().enumerate() {
                        let p = [(x + i) as f64 + 0.5, y as f64 + 0.5];
                        if tilt.sees_ground(p) {
                            field.shade_line(grid, tilt.ground(p).0, [0; 2], &shades, std::slice::from_mut(px));
                        }
                    }
                    return;
                }
                // A row of the output is one of the ground, farther away.
                let (from, scale) = tilt.ground([x as f64 + 0.5, y as f64 + 0.5]);
                let step = [grid.x[0], grid.y[0]].map(|v| (v * scale * 65536.).round() as i64);
                field.shade_line(grid, from, step, &shades, px);
            };
            if !target.cull && opaque {
                for y in cy0..cy1 {
                    let row = y * target.w;
                    let depths = &target.depth[row + cx0..row + cx1];
                    let mut i = 0;
                    while i < depths.len() {
                        while i < depths.len() && depths[i] > 0.0 {
                            i += 1;
                        }
                        let from = i;
                        while i < depths.len() && depths[i] <= 0.0 {
                            i += 1;
                        }
                        if from < i {
                            shade(cx0 + from, y, &mut target.px[row + cx0 + from..row + cx0 + i]);
                        }
                    }
                }
            } else {
                for y in cy0..cy1 {
                    let row = y * target.w;
                    let mut x = cx0;
                    while x < cx1 {
                        let shown = |x: usize| target.visible(row + x) && !(opaque && target.depth[row + x] > 0.0);
                        let from = x;
                        let show = shown(x);
                        while x < cx1 && shown(x) == show {
                            x += 1;
                        }
                        if show {
                            shade(from, y, &mut target.px[row + from..row + x]);
                        }
                    }
                }
            }
        }
        if !opaque {
            perspective::draw(
                perspective::Output::Frame(target, index.take()),
                layer,
                ctx,
                tiles,
                &buildings,
                &light,
                opacity,
                seen,
                tilt,
            );
        }
        return;
    }

    let cw = cx1 - cx0;
    let ch = cy1 - cy0;
    let ao_pad = (ao_radius_px.ceil() as usize).min(MAX_PAD_PX);
    let maybe_shadows = light.shadow_intensity > 0.0 && light.tan_polar > 1e-4;
    let cull_pad = if maybe_shadows { MAX_PAD_PX } else { ao_pad.max(1) };
    let cull_min_x = cx0 as f64 - cull_pad as f64;
    let cull_max_x = cx1 as f64 + cull_pad as f64;
    let cull_min_y = cy0 as f64 - cull_pad as f64;
    let cull_max_y = cy1 as f64 + cull_pad as f64;

    // Each visible shape in a patterned layer has an image. Missing images
    // were filtered out by Buildings before any roof got an owner ID.
    let mut patterns = Vec::new();
    let mut shapes: Vec<FeatureShape> = Vec::new();
    let mut max_height_m: f32 = 0.0;
    let mut any_elevated = false;
    let mut faces = Vec::new();
    visit_roofs(
        layer,
        ctx,
        tiles,
        &buildings,
        [cull_min_x, cull_min_y, cull_max_x, cull_max_y],
        m_per_px,
        index,
        |mut shape, screen, triangles, texture| {
            any_elevated |= shape.base > 0.01 && shape.height > shape.base;
            max_height_m = max_height_m.max(shape.height);
            let start = faces.len();
            append_faces(&mut faces, screen, triangles);
            shape.faces = start..faces.len();
            if let Some(texture) = texture {
                patterns.push(texture);
            }
            shapes.push(shape);
        },
    );

    if shapes.is_empty() {
        return;
    }

    // Pad the height/AO buffer so buildings just outside the tile/clip cast AO and shadows seamlessly in.
    // Cap the border before adding it to window coordinates. The radius
    // itself still controls the falloff, even when it exceeds usize::MAX.
    let shadows = maybe_shadows && max_height_m > 0.0;
    let shadow_reach =
        if shadows { ((f64::from(max_height_m) / m_per_px) * light.tan_polar).ceil() as usize } else { 0 };
    let sun_x = -light.shadow_xy[0];
    let sun_y = -light.shadow_xy[1];
    // The silhouette may sample one pixel outside the clip. Its 3x3
    // shadow filter needs one more, including on the side away from the sun.
    let min_pad = ao_pad.max(if shadows { 2 } else { 0 });
    let pad = |sun: f64| min_pad.max((sun.max(0.) * shadow_reach as f64).ceil() as usize).min(MAX_PAD_PX);
    let (pad_l, pad_r) = (pad(-sun_x), pad(sun_x));
    let (pad_t, pad_b) = (pad(-sun_y), pad(sun_y));

    let bw = cw + pad_l + pad_r;
    let bh = ch + pad_t + pad_b;
    let origin_x = cx0 as f64 - pad_l as f64;
    let origin_y = cy0 as f64 - pad_t as f64;

    // Heights outside the view can cast shadows in. AO emitters only matter
    // within `ao_pad` of `window`, while materials, normals and subpixel masks
    // only need the one-pixel silhouette border around the clip.
    let window = RoofWindow {
        x0: pad_l.saturating_sub(1),
        y0: pad_t.saturating_sub(1),
        x1: (pad_l + cw + 1).min(bw),
        y1: (pad_t + ch + 1).min(bh),
    };
    let ao_win = RoofWindow {
        x0: window.x0.saturating_sub(ao_pad),
        y0: window.y0.saturating_sub(ao_pad),
        x1: (window.x1 + ao_pad).min(bw),
        y1: (window.y1 + ao_pad).min(bh),
    };
    let visible = window.width() * (window.y1 - window.y0);
    let ao_n = ao_win.width() * (ao_win.y1 - ao_win.y0);
    let n = bw * bh;
    let flat = shapes.iter().all(|s| s.height <= s.eaves + 1e-4);
    let same_paint = shapes.iter().all(|s| s.color == shapes[0].color && s.opacity == shapes[0].opacity);
    let unlit = patterns.is_empty() && flat && !shadows && ao_radius_px <= 0.0;
    if unlit && same_paint {
        // It does not matter which roof a pixel shows, only how much of it they cover.
        // Without shadows and occlusion there is no padding either.
        let mut coverage = vec![0u16; n];
        #[cfg(simd)]
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            for face in &faces {
                face.pixel_rows((origin_x, origin_y, bw, bh), |y, sub| {
                    mark_pixel_row_simd(simd, sub, &mut coverage[y * bw..(y + 1) * bw]);
                });
            }
        });
        #[cfg(not(simd))]
        for face in &faces {
            face.pixel_rows((origin_x, origin_y, bw, bh), |y, sub| {
                mark_pixel_row_scalar(sub, &mut coverage[y * bw..(y + 1) * bw]);
            });
        }
        let paint = [RoofPaint::new(&light, shapes[0].color, shapes[0].opacity)];
        for (y, masks) in (cy0..cy1).zip(coverage.chunks_exact(bw)) {
            blend_roofs(target, y, masks, None, &paint);
        }
        return;
    }

    // Precompute per-shape AO strengths so we can pack `ao_emitter` into a 1-byte sorted palette
    // (4x smaller memory & cache footprint) whenever <= 255 distinct positive strengths occur.
    let mut strengths = AoStrengths::default();
    let mut shape_ao: Vec<f32> = Vec::new();
    let mut palette: Vec<f32> = Vec::new();
    if ao_radius_px > 0.0 && ao_radius_m > 0.0 {
        let r = ao_radius_m as f32;
        shape_ao.reserve(shapes.len());
        for shape in &shapes {
            let in_bounds = shape.bbox[2] > origin_x
                && shape.bbox[0] < origin_x + bw as f64
                && shape.bbox[3] > origin_y
                && shape.bbox[1] < origin_y + bh as f64;
            let s = if in_bounds {
                let lifted = 1.0 - (shape.base / r).clamp(0.0, 1.0);
                let wall_ratio = ((shape.height - shape.base) / r).clamp(0.0, 1.0);
                ao_intensity * shape.opacity * lifted * lifted.sqrt() * wall_ratio
            } else {
                0.0
            };
            shape_ao.push(s);
            if s > 0.0 {
                strengths.include(s);
                if palette.len() <= 255 && !palette.contains(&s) {
                    palette.push(s);
                }
            }
        }
        if palette.len() <= 255 {
            palette.sort_by(f32::total_cmp);
        }
    }

    let mut height_buf = vec![-1.0f32; n];
    let sweep = shadows.then(|| ShadowSweep::new(bw, bh, light.shadow_xy, (m_per_px / light.tan_polar) as f32));
    let mut columns = sweep.as_ref().and_then(|s| s.columns(&shapes, any_elevated, opacity.is_none()));
    let mut ao_emitter = if strengths.peak <= 0.0 {
        AoEmitter::Empty
    } else if palette.len() <= 255 {
        let ao_h = ao_win.y1 - ao_win.y0;
        AoEmitter::Indexed {
            buf: vec![0u8; ao_n],
            palette,
            weak_rows: if strengths.mixed { vec![(usize::MAX, 0); ao_h] } else { Vec::new() },
        }
    } else {
        AoEmitter::F32(vec![0.0f32; ao_n])
    };
    // Without shadows and patterns, the color of a sloped roof only depends on its normal.
    let colored = !flat && !shadows && patterns.is_empty() && same_paint;
    let mut normal_buf = if flat || colored { Vec::new() } else { vec![[0.0f32, 0.0, 1.0]; visible] };
    // Transparent where no roof covers the center of the pixel.
    let mut color_buf = if colored { vec![[0u8; 4]; visible] } else { Vec::new() };
    let mut roof_ids = vec![0u32; visible];
    let mut coverage = vec![0u16; visible];
    let paints: Vec<RoofPaint> = if same_paint {
        vec![RoofPaint::new(&light, shapes[0].color, shapes[0].opacity)]
    } else {
        shapes.iter().map(|s| RoofPaint::new(&light, s.color, s.opacity)).collect()
    };

    let mut slopes = if colored {
        Slopes::Colors { buf: &mut color_buf, light: &light, paint: &paints[0], last: ([f32::NAN; 3], [0; 4]) }
    } else {
        Slopes::Normals(&mut normal_buf)
    };

    // 1. Rasterize roofs into the 2.5D height buffer (higher elevation wins; ties follow style order).
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        for (id, shape) in shapes.iter().enumerate() {
            if shape.bbox[2] <= origin_x
                || shape.bbox[0] >= origin_x + bw as f64
                || shape.bbox[3] <= origin_y
                || shape.bbox[1] >= origin_y + bh as f64
            {
                continue;
            }
            let ao_strength = shape_ao.get(id).copied().unwrap_or(0.0);
            let ao_code = ao_emitter.code_for(ao_strength, shape.bbox, (origin_x, origin_y), ao_win);
            rasterize_roof(
                simd,
                &shapes,
                &faces[shape.faces.clone()],
                window,
                ao_win,
                ao_strength,
                ao_code,
                m_per_px,
                (origin_x, origin_y, bw, bh),
                &mut height_buf,
                columns.as_mut(),
                &mut ao_emitter,
                &mut slopes,
                &mut roof_ids,
                &mut coverage,
                id as u32,
            );
        }
    });
    #[cfg(not(simd))]
    for (id, shape) in shapes.iter().enumerate() {
        if shape.bbox[2] <= origin_x
            || shape.bbox[0] >= origin_x + bw as f64
            || shape.bbox[3] <= origin_y
            || shape.bbox[1] >= origin_y + bh as f64
        {
            continue;
        }
        let ao_strength = shape_ao.get(id).copied().unwrap_or(0.0);
        let ao_code = ao_emitter.code_for(ao_strength, shape.bbox, (origin_x, origin_y), ao_win);
        rasterize_roof(
            &shapes,
            &faces[shape.faces.clone()],
            window,
            ao_win,
            ao_strength,
            ao_code,
            m_per_px,
            (origin_x, origin_y, bw, bh),
            &mut height_buf,
            columns.as_mut(),
            &mut ao_emitter,
            &mut slopes,
            &mut roof_ids,
            &mut coverage,
            id as u32,
        );
    }

    // 2. Release the roof geometry before computing ground ambient occlusion.
    // Solve AO directly into `window` (relative to `ao_win`) before allocating shadow buffers.
    drop(shapes);
    drop(faces);
    drop(shape_ao);
    let ao_buf = if strengths.peak > 0.0 {
        let local = RoofWindow {
            x0: window.x0 - ao_win.x0,
            y0: window.y0 - ao_win.y0,
            x1: window.x1 - ao_win.x0,
            y1: window.y1 - ao_win.y0,
        };
        compute_ground_ao_emitter(ao_emitter, ao_win.width(), ao_win.y1 - ao_win.y0, ao_radius_px, local, strengths)
    } else {
        drop(ao_emitter);
        Vec::new()
    };

    // 3. Grounded geometry needs only a running horizon. Elevated geometry can leave gaps.
    let shadow_buf = if let Some(sweep) = sweep {
        let raw = sweep.shadows(&height_buf, columns.as_ref());
        drop(columns);
        // A partially covered pixel can sample a direct neighbor. The
        // smoothing kernel can still read the original shadow beyond it.
        smooth_shadows_depth_aware(raw, &height_buf, bw, bh, [window.x0, window.y0, window.x1, window.y1])
    } else {
        Vec::new()
    };
    // Stage 4 only checks whether a pixel center hit a roof (`coverage & 0x10 != 0`).
    drop(height_buf);

    // 4. Composite ground shadows/AO and shaded roofs once onto target.px inside `target.clip`.
    if unlit {
        for (y, (masks, ids)) in (cy0..cy1).zip(coverage.chunks_exact(bw).zip(roof_ids.chunks_exact(bw))) {
            blend_roofs(target, y, masks, (!same_paint).then_some(ids), &paints);
        }
        return;
    }
    #[cfg(simd)]
    if patterns.is_empty() {
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => composite_rows(
            simd,
            target,
            &light,
            &paints,
            same_paint,
            &coverage,
            &roof_ids,
            &normal_buf,
            &color_buf,
            &shadow_buf,
            &ao_buf,
            bw,
            pad_l,
            pad_t,
            window,
            flat,
        ));
        return;
    }
    composite_rows_scalar(
        target,
        &light,
        &paints,
        same_paint,
        &coverage,
        &roof_ids,
        &normal_buf,
        &color_buf,
        &shadow_buf,
        &ao_buf,
        bw,
        pad_l,
        pad_t,
        window,
        flat,
        &patterns,
    );
}

#[cfg(simd)]
#[allow(clippy::too_many_arguments)]
fn composite_rows<S: fearless_simd::Simd>(
    simd: S,
    target: &mut Target,
    light: &LightParams,
    paints: &[RoofPaint],
    same_paint: bool,
    coverage: &[u16],
    roof_ids: &[u32],
    normal_buf: &[[f32; 3]],
    color_buf: &[[u8; 4]],
    shadow_buf: &[f32],
    ao_buf: &[f32],
    bw: usize,
    pad_l: usize,
    pad_t: usize,
    window: RoofWindow,
    flat: bool,
) {
    let [cx0, cy0, cx1, cy1] = target.clip;
    let cw = cx1 - cx0;
    let w = target.w;
    let layer_id = target.layer;
    let cull = target.cull;
    let has_ground_fx = !shadow_buf.is_empty() || !ao_buf.is_empty();
    let opaque_flat = flat && paints.iter().all(|p| p.opacity == 1.);
    let wx_off = pad_l - window.x0;
    for y in cy0..cy1 {
        let by = (y - cy0) + pad_t;
        let row_t = y * w + cx0;
        let row_b = by * bw + pad_l;
        let row_v = window.index(pad_l, by);
        let cov_row = &coverage[row_v..row_v + cw];
        let ids_row = &roof_ids[row_v..row_v + cw];
        let sh_row = if shadow_buf.is_empty() { None } else { Some(&shadow_buf[row_b..row_b + cw]) };
        let ao_row = if ao_buf.is_empty() { None } else { Some(&ao_buf[row_v..row_v + cw]) };
        let mut dx = 0usize;
        while dx < cw {
            if dx + 4 <= cw {
                let masks = &cov_row[dx..dx + 4];
                if masks == [0; 4] {
                    if !cull || target.occ[row_t + dx..row_t + dx + 4].iter().all(|&id| id <= layer_id) {
                        if has_ground_fx {
                            let dst = &mut target.px[row_t + dx..row_t + dx + 4];
                            let shadows = sh_row.map(|s| &s[dx..dx + 4]);
                            let ao = ao_row.map(|a| &a[dx..dx + 4]);
                            shade_ground4(simd, light, dst, shadows, ao);
                        }
                        dx += 4;
                        continue;
                    }
                } else if flat
                    && masks == [0x1ff; 4]
                    && (!cull || target.occ[row_t + dx..row_t + dx + 4].iter().all(|&id| id <= layer_id))
                {
                    let paint = if same_paint {
                        Some(&paints[0])
                    } else {
                        let id = ids_row[dx];
                        (ids_row[dx..dx + 4] == [id; 4]).then(|| &paints[id as usize])
                    };
                    if let Some(paint) = paint {
                        let dst = &mut target.px[row_t + dx..row_t + dx + 4];
                        let shadows = sh_row.map(|s| &s[dx..dx + 4]);
                        shade_flat_roof4(simd, light, paint, dst, shadows);
                        dx += 4;
                        continue;
                    }
                }
            }
            let t_idx = row_t + dx;
            let mask = cov_row[dx];
            if cull && target.occ[t_idx] > layer_id {
                dx += 1;
                continue;
            }
            if mask == 0 {
                if has_ground_fx {
                    let ground_shadow = sh_row.map_or(0.0, |s| s[dx]);
                    let ao = ao_row.map_or(1.0, |a| a[dx]);
                    if ground_shadow > 0.0 || ao < 1.0 {
                        let factor = light.ground_factor(ground_shadow, ao);
                        let dst = &mut target.px[t_idx];
                        let a = dst[3];
                        for c in 0..3 {
                            dst[c] = ((f32::from(dst[c]) * factor[c]).round() as u8).min(a);
                        }
                    }
                }
                dx += 1;
                continue;
            }
            if opaque_flat && mask == 0x1ff {
                let shadow = sh_row.map_or(0.0, |s| s[dx]);
                let paint = if same_paint { &paints[0] } else { &paints[ids_row[dx] as usize] };
                let lit = paint.lit_flat(light, shadow);
                target.px[t_idx] = [lit[0], lit[1], lit[2], 255];
                dx += 1;
                continue;
            }
            if mask == 0x1ff && !color_buf.is_empty() && paints[0].opacity >= 1. {
                target.px[t_idx] = color_buf[row_v + dx];
                dx += 1;
                continue;
            }
            let b_idx = row_b + dx;
            let v_idx = row_v + dx;
            let wx = wx_off + dx;
            dx += 1;
            composite_one(
                target,
                t_idx,
                b_idx,
                v_idx,
                wx,
                bw,
                window,
                light,
                paints,
                same_paint,
                coverage,
                roof_ids,
                normal_buf,
                color_buf,
                shadow_buf,
                ao_buf,
                flat,
                &[],
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn composite_rows_scalar(
    target: &mut Target,
    light: &LightParams,
    paints: &[RoofPaint],
    same_paint: bool,
    coverage: &[u16],
    roof_ids: &[u32],
    normal_buf: &[[f32; 3]],
    color_buf: &[[u8; 4]],
    shadow_buf: &[f32],
    ao_buf: &[f32],
    bw: usize,
    pad_l: usize,
    pad_t: usize,
    window: RoofWindow,
    flat: bool,
    patterns: &[Pattern],
) {
    let [cx0, cy0, cx1, cy1] = target.clip;
    let w = target.w;
    let layer_id = target.layer;
    let cull = target.cull;
    for y in cy0..cy1 {
        let by = (y - cy0) + pad_t;
        let row_t = y * w;
        let row_b = by * bw;
        let row_v = window.index(pad_l, by);
        for x in cx0..cx1 {
            let t_idx = row_t + x;
            if cull && target.occ[t_idx] > layer_id {
                continue;
            }
            let b_idx = row_b + (x - cx0) + pad_l;
            let v_idx = row_v + (x - cx0);
            let wx = (pad_l - window.x0) + (x - cx0);
            composite_one(
                target, t_idx, b_idx, v_idx, wx, bw, window, light, paints, same_paint, coverage, roof_ids, normal_buf,
                color_buf, shadow_buf, ao_buf, flat, patterns,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn composite_one(
    target: &mut Target,
    t_idx: usize,
    b_idx: usize,
    v_idx: usize,
    wx: usize,
    bw: usize,
    window: RoofWindow,
    light: &LightParams,
    paints: &[RoofPaint],
    same_paint: bool,
    coverage: &[u16],
    roof_ids: &[u32],
    normal_buf: &[[f32; 3]],
    color_buf: &[[u8; 4]],
    shadow_buf: &[f32],
    ao_buf: &[f32],
    flat: bool,
    patterns: &[Pattern],
) {
    let mask = coverage[v_idx];
    let center_roof = (mask & 0x10) != 0;
    let mut lighting = (b_idx, v_idx);
    if mask != 0x1ff {
        // Sample the missing surface across a silhouette. Using the
        // roof's shadow for the exposed ground leaves a bright seam.
        let mut ground = (b_idx, v_idx);
        if mask != 0 {
            let peer = window.edge_neighbor(b_idx, v_idx, wx, bw, coverage, roof_ids);
            if !center_roof {
                lighting = peer;
            } else {
                ground = peer;
            }
        }
        let ground_shadow = shadow_buf.get(ground.0).copied().unwrap_or(0.0);
        let ao = ao_buf.get(ground.1).copied().unwrap_or(1.0);
        if ground_shadow > 0.0 || ao < 1.0 {
            let factor = light.ground_factor(ground_shadow, ao);
            let dst = &mut target.px[t_idx];
            let a = dst[3];
            for c in 0..3 {
                dst[c] = ((f32::from(dst[c]) * factor[c]).round() as u8).min(a);
            }
        }
    }
    if mask != 0 {
        let paint = if same_paint { &paints[0] } else { &paints[roof_ids[v_idx] as usize] };
        let opacity = paint.opacity;
        let opacity = if mask == 0x1ff { opacity } else { opacity * (mask.count_ones() as f32 / 9.0) };
        let shadow = shadow_buf.get(lighting.0).copied().unwrap_or(0.0);
        if !patterns.is_empty() {
            let pattern = &patterns[roof_ids[v_idx] as usize];
            let facing = if flat { light.up() } else { light.facing(normal_buf[lighting.1]) };
            let p = [(t_idx % target.w) as f64 + 0.5, (t_idx / target.w) as f64 + 0.5];
            let src = pattern.roof(p, light.pattern_light(facing, 1., shadow));
            target.px[t_idx] = raster::blend_pixel(target.px[t_idx], src.map(|v| v * opacity));
            return;
        }
        let lit = match color_buf.get(lighting.1) {
            Some(&[r, g, b, 255]) => [r, g, b],
            None if !flat => paint.lit(light, normal_buf[lighting.1], shadow),
            _ => paint.lit_flat(light, shadow),
        };
        if opacity >= 1.0 {
            target.px[t_idx] = [lit[0], lit[1], lit[2], 255];
        } else {
            let src = [
                (f32::from(lit[0]) / 255.0) * opacity,
                (f32::from(lit[1]) / 255.0) * opacity,
                (f32::from(lit[2]) / 255.0) * opacity,
                opacity,
            ];
            target.px[t_idx] = raster::blend_pixel(target.px[t_idx], src);
        }
    }
}

/// Blend packed, unpremultiplied surface colors. An uncovered lane has a zero word.
/// A uniform opacity overrides the stored alpha without losing precision.
#[cfg(simd)]
#[inline(always)]
fn blend_surfaces4<S: fearless_simd::Simd>(
    simd: S,
    dest: &mut [[u8; 4]; 4],
    source: fearless_simd::u32x4<S>,
    opacity: Option<f32>,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let splat = |v| f32x4::splat(simd, v);
    let alpha = opacity.map_or_else(|| (source >> 24).to_float::<f32x4<_>>() / splat(255.), splat);
    let [r, g, b] = [0, 8, 16].map(|shift| {
        let channel = ((source >> shift) & u32x4::splat(simd, 255)).to_float::<f32x4<_>>();
        channel / splat(255.) * alpha
    });
    let keep = !source.simd_eq(u32x4::splat(simd, 0));
    super::simd::blend(simd, dest, [r, g, b, alpha], keep);
}

#[cfg(simd)]
#[inline(always)]
fn shade_flat_roof4<S: fearless_simd::Simd>(
    simd: S,
    light: &LightParams,
    paint: &RoofPaint,
    dst: &mut [[u8; 4]],
    shadows: Option<&[f32]>,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let pixels = &mut dst.as_chunks_mut::<4>().0[0];
    let mut store = |out: u32x4<S>| {
        if paint.opacity >= 1. {
            *pixels = out.to_array().map(u32::to_le_bytes);
        } else {
            blend_surfaces4(simd, pixels, out, Some(paint.opacity));
        }
    };
    let solid = |[r, g, b]: [u8; 3]| u32x4::splat(simd, u32::from_le_bytes([r, g, b, 255]));
    let splat = |x| f32x4::splat(simd, x);
    let Some(sh_slice) = shadows else {
        return store(solid(paint.sunlit));
    };
    let sh = f32x4::from_slice(simd, sh_slice);
    if sh.simd_eq(splat(0.)).all_true() {
        return store(solid(paint.sunlit));
    }
    if sh.simd_eq(splat(1.)).all_true() {
        return store(solid(paint.shaded));
    }
    let direct = splat(paint.direct0) * (splat(1.) - sh * splat(light.shadow_intensity));
    let mut out = u32x4::splat(simd, 255) << 24;
    if let Some(amb) = light.explicit_ambient {
        for c in 0..3 {
            let v = super::simd::clamp01(
                simd,
                splat(paint.base_plus[c]) * (splat(amb[c]) + direct * splat(light.color[c])),
            );
            out |= super::simd::round_bytes(simd, v * splat(255.0)) << (8 * c) as u32;
        }
    } else if light.white_light {
        let implicit_light = splat(1.0 - light.intensity) + direct;
        let one = splat(1.0);
        let f255 = splat(255.0);
        for c in 0..3 {
            let v = (splat(paint.base_plus[c]) * implicit_light).min_precise(one);
            out |= super::simd::round_bytes(simd, v * f255) << (8 * c) as u32;
        }
    } else {
        let implicit_light = splat(1.0 - light.intensity) + direct;
        for c in 0..3 {
            let minimum = splat(0.3 * (1.0 - light.color[c]));
            let v = (splat(paint.base_plus[c]) * implicit_light * splat(light.color[c]))
                .max_precise(minimum)
                .min_precise(splat(1.0));
            out |= super::simd::round_bytes(simd, v * splat(255.0)) << (8 * c) as u32;
        }
    }
    store(out);
}

/// Blend a row of sunlit flat roofs from the left of the clip of `target`. `ids` are the indices in
/// `paints` of the roofs that own the pixels, or `None` if they all have the first paint.
fn blend_roofs(target: &mut Target, y: usize, masks: &[u16], ids: Option<&[u32]>, paints: &[RoofPaint]) {
    let coverage: [f32; 10] = std::array::from_fn(|samples| samples as f32 / 9.);
    let start = y * target.w + target.clip[0];
    // The four-pixel groups leave a tail.
    let tail = if cfg!(simd) { masks.len() / 4 * 4 } else { 0 };
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{f32x4, prelude::*, u32x4};
        let channels = |ids: [u32; 4]| {
            let colors = ids.map(|id| paints[id as usize].sunlit);
            let rgb = std::array::from_fn::<_, 3, _>(|c| {
                f32x4::from_slice(simd, &colors.map(|rgb| f32::from(rgb[c]))) / f32x4::splat(simd, 255.0)
            });
            (rgb, f32x4::from_slice(simd, &ids.map(|id| paints[id as usize].opacity)))
        };
        let mut owners = [0; 4];
        let mut color = channels(owners);
        let layer = u32x4::splat(simd, u32::from(target.layer));
        for (group, mask) in masks.as_chunks::<4>().0.iter().enumerate() {
            if *mask == [0; 4] {
                continue;
            }
            let x = 4 * group;
            if let Some(ids) = ids
                && ids[x..x + 4] != owners
            {
                owners = ids.as_chunks::<4>().0[group];
                color = channels(owners);
            }
            let i = start + x;
            let depth = if target.cull { target.occ[i..i + 4].as_chunks::<4>().0[0] } else { [0; 4] };
            let keep = u32x4::from_slice(simd, &depth.map(u32::from)).simd_le(layer);
            let (rgb, opacity) = color;
            let alpha = opacity * f32x4::from_slice(simd, &mask.map(|m| coverage[m.count_ones() as usize]));
            let [r, g, b] = rgb.map(|c| c * alpha);
            super::simd::blend(simd, &mut target.px[i..i + 4].as_chunks_mut::<4>().0[0], [r, g, b, alpha], keep);
        }
    });
    for x in tail..masks.len() {
        let i = start + x;
        if masks[x] == 0 || target.cull && target.occ[i] > target.layer {
            continue;
        }
        let paint = &paints[ids.map_or(0, |ids| ids[x]) as usize];
        let alpha = paint.opacity * coverage[masks[x].count_ones() as usize];
        let [r, g, b] = paint.sunlit.map(|c| f32::from(c) / 255.0 * alpha);
        target.px[i] = raster::blend_pixel(target.px[i], [r, g, b, alpha]);
    }
}

#[cfg(simd)]
#[inline(always)]
fn shade_ground4<S: fearless_simd::Simd>(
    simd: S,
    light: &LightParams,
    dst: &mut [[u8; 4]],
    shadows: Option<&[f32]>,
    ao: Option<&[f32]>,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let splat = |x| f32x4::splat(simd, x);
    let sh = shadows.map_or(splat(0.), |v| f32x4::from_slice(simd, v));
    let ambient = ao.map_or(splat(1.), |v| f32x4::from_slice(simd, v));
    let active = sh.simd_gt(splat(0.)) | ambient.simd_lt(splat(1.));
    if !active.any_true() {
        return;
    }
    let sun = splat(1.) - super::simd::clamp01(simd, sh) * splat(light.shadow_intensity);
    let pixels = &mut dst.as_chunks_mut::<4>().0[0];
    let rgba = u32x4::from_slice(simd, &pixels.map(u32::from_le_bytes));
    let alpha = rgba >> 24;
    let mask255 = u32x4::splat(simd, 255);
    let mut out = alpha << 24;
    if light.ground_gray {
        let factor = super::simd::clamp01(
            simd,
            splat(light.ground_amb_share[0]) * ambient + splat(light.ground_dir_share[0]) * sun,
        );
        for c in 0..3 {
            let shift = (8 * c) as u32;
            let value = ((rgba >> shift) & mask255).to_float::<f32x4<S>>();
            out |= super::simd::round_bytes(simd, value * factor).min(alpha) << shift;
        }
    } else {
        for c in 0..3 {
            let shift = (8 * c) as u32;
            let factor = super::simd::clamp01(
                simd,
                splat(light.ground_amb_share[c]) * ambient + splat(light.ground_dir_share[c]) * sun,
            );
            let value = ((rgba >> shift) & mask255).to_float::<f32x4<S>>();
            out |= super::simd::round_bytes(simd, value * factor).min(alpha) << shift;
        }
    }
    *pixels = active.select(out, rgba).to_array().map(u32::to_le_bytes);
}

#[derive(Clone, Copy)]
struct RoofWindow {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl RoofWindow {
    fn width(self) -> usize {
        self.x1 - self.x0
    }

    fn index(self, x: usize, y: usize) -> usize {
        (y - self.y0) * self.width() + (x - self.x0)
    }

    // Return the paired height and material indices. The one-pixel border
    // includes every neighbor of a visible pixel inside the padded image.
    // Bit 4 (0x10) of the 3x3 coverage mask is the pixel center sample, which
    // is set iff `height_buf >= 0.0`.
    fn edge_neighbor(
        self,
        i: usize,
        v: usize,
        x: usize,
        stride: usize,
        coverage: &[u16],
        ids: &[u32],
    ) -> (usize, usize) {
        let roof = (coverage[v] & 0x10) != 0;
        let w = self.width();
        for (valid, j, u) in [
            (x > 0, i.wrapping_sub(1), v.wrapping_sub(1)),
            (x + 1 < w, i + 1, v + 1),
            (v >= w, i.wrapping_sub(stride), v.wrapping_sub(w)),
            (v + w < ids.len(), i + stride, v + w),
        ] {
            if valid && ((coverage[u] & 0x10) == 0) == roof && (roof || ids[u] == ids[v]) {
                return (j, u);
            }
        }
        (i, v)
    }
}

/// AO emitter strength map over `ao_win`: either empty, a 1-byte sorted palette (`1..=K`,
/// `K <= 255`) preserving order for exact `max`, or raw `f32` fallback for `> 255` strengths.
enum AoEmitter {
    Empty,
    Indexed { buf: Vec<u8>, palette: Vec<f32>, weak_rows: Vec<(usize, usize)> },
    F32(Vec<f32>),
}

impl AoEmitter {
    #[inline]
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    fn code_for(&mut self, strength: f32, bbox: [f64; 4], (origin_x, origin_y): (f64, f64), ao_win: RoofWindow) -> u8 {
        if strength <= 0.0 {
            return 0;
        }
        if let Self::Indexed { palette, weak_rows, .. } = self {
            let code = (palette.partition_point(|&v| v < strength) + 1) as u8;
            if code < palette.len() as u8
                && !weak_rows.is_empty()
                && ao_win.x0 < ao_win.x1
                && ao_win.y0 < ao_win.y1
                && bbox.iter().all(|v| v.is_finite())
            {
                let bx0 = ((bbox[0] - origin_x).floor() - 1.0).clamp(ao_win.x0 as f64, ao_win.x1 as f64) as usize;
                let bx1 = ((bbox[2] - origin_x).ceil() + 1.0).clamp(ao_win.x0 as f64, ao_win.x1 as f64) as usize;
                let by0 = ((bbox[1] - origin_y).floor() - 1.0).clamp(ao_win.y0 as f64, ao_win.y1 as f64) as usize;
                let by1 = ((bbox[3] - origin_y).ceil() + 1.0).clamp(ao_win.y0 as f64, ao_win.y1 as f64) as usize;
                if bx0 < bx1 && by0 < by1 {
                    let lx0 = bx0 - ao_win.x0;
                    let lx1 = bx1 - ao_win.x0;
                    for (lo, hi) in &mut weak_rows[by0 - ao_win.y0..by1 - ao_win.y0] {
                        if lx0 < *lo {
                            *lo = lx0;
                        }
                        if lx1 > *hi {
                            *hi = lx1;
                        }
                    }
                }
            }
            code
        } else {
            0
        }
    }

    #[cold]
    #[inline(never)]
    fn write_f32_run(buf: &mut [f32], start: usize, len: usize, strength: f32) {
        for e in &mut buf[start..start + len] {
            if strength > *e {
                *e = strength;
            }
        }
    }

    #[cfg(simd)]
    #[inline]
    fn write_run_simd<S: fearless_simd::Simd>(&mut self, simd: S, start: usize, len: usize, strength: f32, code: u8) {
        use fearless_simd::{prelude::*, u8x16};
        match self {
            Self::Empty => {}
            Self::Indexed { buf, .. } => {
                let slice = &mut buf[start..start + len];
                let (groups, tail) = slice.as_chunks_mut::<16>();
                if !groups.is_empty() {
                    let v = u8x16::splat(simd, code);
                    for g in groups {
                        *g = v.max(u8x16::from_slice(simd, g)).to_array();
                    }
                }
                for b in tail {
                    if code > *b {
                        *b = code;
                    }
                }
            }
            Self::F32(buf) => Self::write_f32_run(buf, start, len, strength),
        }
    }

    #[cfg(not(simd))]
    #[inline(always)]
    fn write_run_scalar(&mut self, start: usize, len: usize, strength: f32, code: u8) {
        match self {
            Self::Empty => {}
            Self::Indexed { buf, .. } => {
                for b in &mut buf[start..start + len] {
                    if code > *b {
                        *b = code;
                    }
                }
            }
            Self::F32(buf) => Self::write_f32_run(buf, start, len, strength),
        }
    }
}

#[cfg(simd)]
#[inline(always)]
fn mark_pixel_row_simd<S: fearless_simd::Simd>(simd: S, sub: [(usize, usize); 3], cov_row: &mut [u16]) {
    let mut min_a = usize::MAX;
    let mut max_b = 0usize;
    for &(sk, ek) in &sub {
        if sk < ek {
            if sk < min_a {
                min_a = sk;
            }
            if ek > max_b {
                max_b = ek;
            }
        }
    }
    if min_a >= max_b {
        return;
    }
    let lo = min_a / 3;
    let hi = max_b.div_ceil(3);
    let all_nonempty = sub[0].0 < sub[0].1 && sub[1].0 < sub[1].1 && sub[2].0 < sub[2].1;
    let full_lo = if all_nonempty { sub[0].0.max(sub[1].0).max(sub[2].0).div_ceil(3) } else { hi };
    let full_hi = if all_nonempty { sub[0].1.min(sub[1].1).min(sub[2].1) / 3 } else { lo };
    if full_lo < full_hi {
        for x in lo..full_lo {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
        cov_row[full_lo..full_hi].fill(0x1ff);
        for x in full_hi..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else if hi - lo <= 8 {
        for x in lo..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else {
        for (k, &(sk, ek)) in sub.iter().enumerate() {
            if sk < ek {
                mark_run_simd(simd, sk, ek, 3 * k, cov_row);
            }
        }
    }
}

#[cfg(not(simd))]
#[inline(always)]
fn mark_pixel_row_scalar(sub: [(usize, usize); 3], cov_row: &mut [u16]) {
    let mut min_a = usize::MAX;
    let mut max_b = 0usize;
    for &(sk, ek) in &sub {
        if sk < ek {
            if sk < min_a {
                min_a = sk;
            }
            if ek > max_b {
                max_b = ek;
            }
        }
    }
    if min_a >= max_b {
        return;
    }
    let lo = min_a / 3;
    let hi = max_b.div_ceil(3);
    let all_nonempty = sub[0].0 < sub[0].1 && sub[1].0 < sub[1].1 && sub[2].0 < sub[2].1;
    let full_lo = if all_nonempty { sub[0].0.max(sub[1].0).max(sub[2].0).div_ceil(3) } else { hi };
    let full_hi = if all_nonempty { sub[0].1.min(sub[1].1).min(sub[2].1) / 3 } else { lo };
    if full_lo < full_hi {
        for x in lo..full_lo {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
        cov_row[full_lo..full_hi].fill(0x1ff);
        for x in full_hi..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else if hi - lo <= 8 {
        for x in lo..hi {
            cov_row[x] |= pixel_submask(x, sub[0].0, sub[0].1)
                | (pixel_submask(x, sub[1].0, sub[1].1) << 3)
                | (pixel_submask(x, sub[2].0, sub[2].1) << 6);
        }
    } else {
        for (k, &(sk, ek)) in sub.iter().enumerate() {
            if sk < ek {
                mark_run(sk, ek, 3 * k, cov_row);
            }
        }
    }
}

// Each run is one of three subrows. The two ends can cover part of
// a pixel, all samples between them form a contiguous strip.
#[cfg(any(test, not(simd)))]
#[inline]
fn mark_run(start: usize, end: usize, shift: usize, masks: &mut [u16]) {
    let first = start / 3;
    let last = (end - 1) / 3;
    let left = 7u16 << (start % 3) & 7;
    let right = 7u16 >> (2 - (end - 1) % 3);
    if first == last {
        masks[first] |= (left & right) << shift;
    } else {
        masks[first] |= left << shift;
        masks[last] |= right << shift;
        let middle = &mut masks[first + 1..last];
        let bits = 7 << shift;
        #[cfg(simd)]
        let middle = {
            let (groups, tail) = middle.as_chunks_mut::<8>();
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => mark_groups(simd, groups, bits));
            tail
        };
        for m in middle {
            *m |= bits;
        }
    }
}

#[cfg(simd)]
#[inline]
fn mark_run_simd<S: fearless_simd::Simd>(simd: S, start: usize, end: usize, shift: usize, masks: &mut [u16]) {
    let first = start / 3;
    let last = (end - 1) / 3;
    let left = 7u16 << (start % 3) & 7;
    let right = 7u16 >> (2 - (end - 1) % 3);
    if first == last {
        masks[first] |= (left & right) << shift;
    } else {
        masks[first] |= left << shift;
        masks[last] |= right << shift;
        let middle = &mut masks[first + 1..last];
        let bits = 7 << shift;
        let (groups, tail) = middle.as_chunks_mut::<8>();
        mark_groups(simd, groups, bits);
        for m in tail {
            *m |= bits;
        }
    }
}

#[cfg(simd)]
#[inline(always)]
fn mark_groups<S: fearless_simd::Simd>(simd: S, groups: &mut [[u16; 8]], bits: u16) {
    use fearless_simd::{prelude::*, u16x8};
    let bits = u16x8::splat(simd, bits);
    for group in groups {
        *group = (u16x8::from_slice(simd, group) | bits).to_array();
    }
}

// A subrow that misses the center can still own the edge color. In the
// common cases four adjacent samples either all have centers already or
// all start a new silhouette. Only overlapping fringes need height lookups.
#[cfg(any(test, not(simd)))]
#[inline]
fn fringe_owners(owners: &mut [u32], heights: &[f32], masks: &[u16], shapes: &[FeatureShape], id: u32) {
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
        fringe_owners_simd(simd, owners, heights, masks, shapes, id));
    #[cfg(not(simd))]
    {
        for ((owner, &height), &mask) in owners.iter_mut().zip(heights).zip(masks) {
            if height < 0.0 && (mask == 0 || shapes[id as usize].height >= shapes[*owner as usize].height) {
                *owner = id;
            }
        }
    }
}

#[cfg(simd)]
fn fringe_owners_simd<S: fearless_simd::Simd>(
    simd: S,
    owners: &mut [u32],
    heights: &[f32],
    masks: &[u16],
    shapes: &[FeatureShape],
    id: u32,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let update = |owner: &mut u32, height: f32, mask: u16| {
        if height < 0.0 && (mask == 0 || shapes[id as usize].height >= shapes[*owner as usize].height) {
            *owner = id;
        }
    };
    let (groups, owners) = owners.as_chunks_mut::<4>();
    let (z, heights) = heights.as_chunks::<4>();
    let (coverage, masks) = masks.as_chunks::<4>();
    let new = u32x4::splat(simd, id);
    let zero = f32x4::splat(simd, 0.);
    for ((dst, h), mask) in groups.iter_mut().zip(z).zip(coverage) {
        let edge = f32x4::from_slice(simd, h).simd_lt(zero);
        if !edge.any_true() {
            continue;
        }
        if *mask == [0; 4] {
            *dst = edge.select(new, u32x4::from_slice(simd, dst)).to_array();
        } else {
            for i in 0..4 {
                update(&mut dst[i], h[i], mask[i]);
            }
        }
    }
    for ((owner, &height), &mask) in owners.iter_mut().zip(heights).zip(masks) {
        update(owner, height, mask);
    }
}

/// Flat, grounded roofs need just a height and material per center sample.
/// Equal heights keep the last material.
#[cfg(simd)]
#[inline(always)]
fn flat_centers<S: fearless_simd::Simd>(simd: S, heights: &mut [f32], owners: &mut [u32], z: f32, id: u32) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let z = f32x4::splat(simd, z);
    let id = u32x4::splat(simd, id);
    for (h, owner) in heights.as_chunks_mut::<4>().0.iter_mut().zip(owners.as_chunks_mut::<4>().0) {
        let old = f32x4::from_slice(simd, h);
        let keep = z.simd_ge(old);
        *h = keep.select(z, old).to_array();
        *owner = keep.select(id, u32x4::from_slice(simd, owner)).to_array();
    }
}

#[inline]
fn raise_span<#[cfg(simd)] S: fearless_simd::Simd>(#[cfg(simd)] simd: S, slice: &mut [f32], height: f32) {
    #[cfg(simd)]
    let slice = {
        use fearless_simd::{f32x4, prelude::*};
        let (chunks, tail) = slice.as_chunks_mut::<4>();
        let z = f32x4::splat(simd, height);
        for c in chunks {
            *c = z.max_precise(f32x4::from_slice(simd, c)).to_array();
        }
        tail
    };
    for h in slice {
        if height > *h {
            *h = height;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_roof<#[cfg(simd)] S: fearless_simd::Simd>(
    #[cfg(simd)] simd: S,
    shapes: &[FeatureShape],
    faces: &[RoofFace],
    window: RoofWindow,
    ao_win: RoofWindow,
    ao_strength: f32,
    ao_code: u8,
    m_per_px: f64,
    (origin_x, origin_y, bw, bh): (f64, f64, usize, usize),
    height_buf: &mut [f32],
    mut columns: Option<&mut ShadowColumns>,
    ao_emitter: &mut AoEmitter,
    slopes: &mut Slopes,
    roof_ids: &mut [u32],
    coverage: &mut [u16],
    id: u32,
) {
    let shape = &shapes[id as usize];
    let flat = shape.roof_shape == RoofShape::Flat || shape.height <= shape.eaves + 1e-4;
    let rise = shape.height - shape.eaves;
    let frame = shape.frame;
    let track_ao = !ao_emitter.is_empty() && ao_strength > 0.0;
    let in_window = shape.bbox[2] > origin_x + window.x0 as f64
        && shape.bbox[0] < origin_x + window.x1 as f64
        && shape.bbox[3] > origin_y + window.y0 as f64
        && shape.bbox[1] < origin_y + window.y1 as f64;

    if !in_window {
        // Padding-only caster (and perspective shadow-field strips): no coverage/material/normals
        // needed, so rasterize at 1x resolution with banded scan conversion and SIMD row fills.
        let clip = [0, 0, bw, bh];
        let project = |p: [f64; 2]| [bw as f64 - (p[0] - origin_x), p[1] - origin_y];
        let shape_height = shape.height;
        let mut run = |y: usize, left: usize, right: usize| {
            let (x0, x1) = (bw - right, bw - left);
            let row = y * bw;
            if track_ao && (ao_win.y0..ao_win.y1).contains(&y) {
                let ax0 = x0.max(ao_win.x0);
                let ax1 = x1.min(ao_win.x1);
                if ax0 < ax1 {
                    let ai = ao_win.index(ax0, y);
                    #[cfg(simd)]
                    ao_emitter.write_run_simd(simd, ai, ax1 - ax0, ao_strength, ao_code);
                    #[cfg(not(simd))]
                    ao_emitter.write_run_scalar(ai, ax1 - ax0, ao_strength, ao_code);
                }
            }
            if flat && columns.is_none() {
                raise_span(
                    #[cfg(simd)]
                    simd,
                    &mut height_buf[row + x0..row + x1],
                    shape_height,
                );
                return;
            }
            for x in x0..x1 {
                let idx = row + x;
                let z = if flat {
                    shape_height
                } else {
                    eval_pitched_roof(
                        shape.roof_shape,
                        frame,
                        shape.radial.as_ref(),
                        [x as f64 + 0.5 + origin_x, y as f64 + 0.5 + origin_y],
                        shape.eaves,
                        rise,
                        m_per_px,
                    )
                    .0
                };
                if let Some(cols) = columns.as_deref_mut() {
                    cols.caster(idx, height_buf[idx], shape, z);
                }
                if z >= height_buf[idx] {
                    height_buf[idx] = z;
                }
            }
        };
        for &face in faces {
            match face {
                RoofFace::Triangle(t) => {
                    if let Some(setup) = raster::Setup::new(clip, t.map(project)) {
                        setup.runs_banded(&mut run);
                    }
                }
                RoofFace::Quad(q) => {
                    if let Some(setup) = raster::Setup::quad(clip, q.map(project)) {
                        setup.runs_banded(&mut run);
                    }
                }
            }
        }
        return;
    }

    #[cfg(simd)]
    rasterize_roof_simd(
        simd,
        shapes,
        faces,
        window,
        ao_win,
        ao_strength,
        ao_code,
        m_per_px,
        (origin_x, origin_y, bw, bh),
        height_buf,
        columns,
        ao_emitter,
        slopes,
        roof_ids,
        coverage,
        id,
    );
    #[cfg(not(simd))]
    rasterize_roof_scalar(
        shapes,
        faces,
        window,
        ao_win,
        ao_strength,
        ao_code,
        m_per_px,
        (origin_x, origin_y, bw, bh),
        height_buf,
        columns,
        ao_emitter,
        slopes,
        roof_ids,
        coverage,
        id,
    );
}

#[inline]
fn pixel_submask(px: usize, a: usize, b: usize) -> u16 {
    let s = 3 * px;
    let lo = a.max(s);
    let hi = b.min(s + 3);
    if lo < hi { (7u16 << (lo - s)) & (7u16 >> (s + 3 - hi)) } else { 0 }
}

#[cfg(simd)]
#[allow(clippy::too_many_arguments)]
fn rasterize_roof_simd<S: fearless_simd::Simd>(
    simd: S,
    shapes: &[FeatureShape],
    faces: &[RoofFace],
    window: RoofWindow,
    ao_win: RoofWindow,
    ao_strength: f32,
    ao_code: u8,
    m_per_px: f64,
    (origin_x, origin_y, bw, bh): (f64, f64, usize, usize),
    height_buf: &mut [f32],
    mut columns: Option<&mut ShadowColumns>,
    ao_emitter: &mut AoEmitter,
    slopes: &mut Slopes,
    roof_ids: &mut [u32],
    coverage: &mut [u16],
    id: u32,
) {
    let shape = &shapes[id as usize];
    let flat = shape.roof_shape == RoofShape::Flat || shape.height <= shape.eaves + 1e-4;
    let rise = shape.height - shape.eaves;
    let frame = shape.frame;
    let track_ao = !ao_emitter.is_empty() && ao_strength > 0.0;
    let win_w = window.width();
    let wx0_3 = 3 * window.x0;
    let wx1_3 = 3 * window.x1;
    let shape_height = shape.height;

    let mut flush_row = |y: usize, sub: [(usize, usize); 3]| {
        let row = y * bw;
        let (s1, e1) = sub[1];
        let (c_lo, c_hi) = if s1 < e1 { ((s1 + 1) / 3, (e1 + 1) / 3) } else { (0, 0) };
        let visible_y = (window.y0..window.y1).contains(&y);

        // 1. Update silhouette ownership and 3x3 subpixel coverage once per pixel row.
        if visible_y {
            let mut a = [0usize; 3];
            let mut b = [0usize; 3];
            let mut min_a = usize::MAX;
            let mut max_b = 0usize;
            for k in 0..3 {
                let (sk, ek) = sub[k];
                if sk < ek {
                    let ak = sk.max(wx0_3);
                    let bk = ek.min(wx1_3);
                    if ak < bk {
                        a[k] = ak;
                        b[k] = bk;
                        if ak < min_a {
                            min_a = ak;
                        }
                        if bk > max_b {
                            max_b = bk;
                        }
                    }
                }
            }
            if min_a < max_b {
                let lo = min_a / 3;
                let hi = max_b.div_ceil(3);
                let base = window.index(window.x0, y);
                let mut fringe = |xs: std::ops::Range<usize>| {
                    let len = xs.end - xs.start;
                    let range = base + (xs.start - window.x0)..base + (xs.end - window.x0);
                    if len < 4 {
                        for ((owner, &height), &mask) in roof_ids[range.clone()]
                            .iter_mut()
                            .zip(&height_buf[row + xs.start..row + xs.end])
                            .zip(&coverage[range])
                        {
                            if height < 0.0 && (mask == 0 || shape_height >= shapes[*owner as usize].height) {
                                *owner = id;
                            }
                        }
                    } else {
                        fringe_owners_simd(
                            simd,
                            &mut roof_ids[range.clone()],
                            &height_buf[row + xs.start..row + xs.end],
                            &coverage[range],
                            shapes,
                            id,
                        );
                    }
                };
                // Pixels whose center is covered by this face have `z >= 0 > -1`, so the center
                // pass below unconditionally wins ownership over any empty-center fringe write.
                if c_lo < c_hi {
                    let cm_lo = c_lo.clamp(lo, hi);
                    let cm_hi = c_hi.clamp(lo, hi);
                    if lo < cm_lo {
                        fringe(lo..cm_lo);
                    }
                    if cm_hi < hi {
                        fringe(cm_hi..hi);
                    }
                } else {
                    fringe(lo..hi);
                }

                // Combine the 3 subrow masks in one pass: interior pixels fill 0x1ff directly.
                let all_nonempty = a[0] < b[0] && a[1] < b[1] && a[2] < b[2];
                let full_lo = if all_nonempty { a[0].max(a[1]).max(a[2]).div_ceil(3) } else { hi };
                let full_hi = if all_nonempty { b[0].min(b[1]).min(b[2]) / 3 } else { lo };
                let cov_row = &mut coverage[base..base + win_w];
                if full_lo < full_hi {
                    for x in lo..full_lo {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                    cov_row[full_lo - window.x0..full_hi - window.x0].fill(0x1ff);
                    for x in full_hi..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else if hi - lo <= 8 {
                    for x in lo..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else {
                    for k in 0..3 {
                        if a[k] < b[k] {
                            mark_run_simd(simd, a[k] - wx0_3, b[k] - wx0_3, 3 * k, cov_row);
                        }
                    }
                }
            }
        }

        // 2. Center sample height, shadow column, AO emitter, and material ownership.
        if c_lo >= c_hi {
            return;
        }
        // Update AO emitters once across the contiguous covered run in `ao_win`.
        if track_ao && (ao_win.y0..ao_win.y1).contains(&y) {
            let ax0 = c_lo.max(ao_win.x0);
            let ax1 = c_hi.min(ao_win.x1);
            if ax0 < ax1 {
                ao_emitter.write_run_simd(simd, ao_win.index(ax0, y), ax1 - ax0, ao_strength, ao_code);
            }
        }
        if flat && slopes.is_empty() && visible_y && !columns.as_ref().is_some_and(|c| c.weighted.is_some()) {
            let win_lo = c_lo.max(window.x0);
            let win_hi = c_hi.min(window.x1);
            // A lower roof can still be the highest caster of the stronger opacity.
            // Update this plane independently of the visible material, including the padding.
            if let Some(([_, high], stronger)) = columns.as_deref_mut().and_then(|c| c.stronger.as_mut())
                && shape.opacity == *high
            {
                raise_span(simd, &mut stronger[row + c_lo..row + c_hi], shape_height);
            }
            if let Some(cols) = columns.as_deref_mut().filter(|c| c.stronger.is_none()) {
                if win_lo < win_hi {
                    let count = (win_hi - win_lo) / 4 * 4;
                    let mut x = win_lo;
                    let end = win_lo + count;
                    while x < end {
                        let i = row + x;
                        let vi = window.index(x, y);
                        if shape.base == 0.0 && cols.heads[i..i + 4] == [Column::default(); 4] {
                            flat_centers(simd, &mut height_buf[i..i + 4], &mut roof_ids[vi..vi + 4], shape_height, id);
                        } else if shape.base > 0.0
                            && height_buf[i] <= 0.0
                            && height_buf[i + 1] <= 0.0
                            && height_buf[i + 2] <= 0.0
                            && height_buf[i + 3] <= 0.0
                        {
                            cols.heads[i..i + 4].fill(Column::base(shape.base));
                            height_buf[i..i + 4].fill(shape_height);
                            roof_ids[vi..vi + 4].fill(id);
                        } else {
                            for dx in 0..4 {
                                let idx = i + dx;
                                cols.insert(idx, height_buf[idx], shape.base, shape_height);
                                if shape_height >= height_buf[idx] {
                                    height_buf[idx] = shape_height;
                                    roof_ids[vi + dx] = id;
                                }
                            }
                        }
                        x += 4;
                    }
                    for xs in [c_lo..win_lo, end..c_hi] {
                        for x in xs {
                            let idx = row + x;
                            cols.insert(idx, height_buf[idx], shape.base, shape_height);
                            if shape_height >= height_buf[idx] {
                                height_buf[idx] = shape_height;
                                if (window.x0..window.x1).contains(&x) {
                                    roof_ids[window.index(x, y)] = id;
                                }
                            }
                        }
                    }
                } else {
                    for x in c_lo..c_hi {
                        let idx = row + x;
                        cols.insert(idx, height_buf[idx], shape.base, shape_height);
                        if shape_height >= height_buf[idx] {
                            height_buf[idx] = shape_height;
                        }
                    }
                }
            } else if win_lo < win_hi {
                // Fast grounded flat path: 4-wide SIMD inside `window`, tight branch-free tails.
                let count = (win_hi - win_lo) / 4 * 4;
                if count > 0 {
                    let i = row + win_lo;
                    let vi = window.index(win_lo, y);
                    flat_centers(simd, &mut height_buf[i..i + count], &mut roof_ids[vi..vi + count], shape_height, id);
                }
                let tail_start = win_lo + count;
                if tail_start < win_hi {
                    let vi_base = window.index(tail_start, y);
                    for (dx, x) in (tail_start..win_hi).enumerate() {
                        let h = &mut height_buf[row + x];
                        if shape_height >= *h {
                            *h = shape_height;
                            roof_ids[vi_base + dx] = id;
                        }
                    }
                }
                for x in c_lo..win_lo {
                    let h = &mut height_buf[row + x];
                    if shape_height >= *h {
                        *h = shape_height;
                    }
                }
                for x in win_hi..c_hi {
                    let h = &mut height_buf[row + x];
                    if shape_height >= *h {
                        *h = shape_height;
                    }
                }
            } else {
                for x in c_lo..c_hi {
                    let h = &mut height_buf[row + x];
                    if shape_height >= *h {
                        *h = shape_height;
                    }
                }
            }
            return;
        }
        for x in c_lo..c_hi {
            let idx = row + x;
            let (z, normal) = if flat {
                (shape_height, [0.0f32, 0.0, 1.0])
            } else {
                eval_pitched_roof(
                    shape.roof_shape,
                    frame,
                    shape.radial.as_ref(),
                    [x as f64 + 0.5 + origin_x, y as f64 + 0.5 + origin_y],
                    shape.eaves,
                    rise,
                    m_per_px,
                )
            };
            if let Some(cols) = columns.as_deref_mut() {
                cols.caster(idx, height_buf[idx], shape, z);
            }
            if z >= height_buf[idx] {
                height_buf[idx] = z;
                if visible_y && (window.x0..window.x1).contains(&x) {
                    let vi = window.index(x, y);
                    slopes.set(vi, normal);
                    roof_ids[vi] = id;
                }
            }
        }
    };

    for face in faces {
        face.pixel_rows((origin_x, origin_y, bw, bh), &mut flush_row);
    }
}

#[cfg(not(simd))]
#[allow(clippy::too_many_arguments)]
fn rasterize_roof_scalar(
    shapes: &[FeatureShape],
    faces: &[RoofFace],
    window: RoofWindow,
    ao_win: RoofWindow,
    ao_strength: f32,
    ao_code: u8,
    m_per_px: f64,
    (origin_x, origin_y, bw, bh): (f64, f64, usize, usize),
    height_buf: &mut [f32],
    mut columns: Option<&mut ShadowColumns>,
    ao_emitter: &mut AoEmitter,
    slopes: &mut Slopes,
    roof_ids: &mut [u32],
    coverage: &mut [u16],
    id: u32,
) {
    let shape = &shapes[id as usize];
    let flat = shape.roof_shape == RoofShape::Flat || shape.height <= shape.eaves + 1e-4;
    let rise = shape.height - shape.eaves;
    let frame = shape.frame;
    let track_ao = !ao_emitter.is_empty() && ao_strength > 0.0;
    let win_w = window.width();
    let wx0_3 = 3 * window.x0;
    let wx1_3 = 3 * window.x1;

    let mut flush_row = |y: usize, sub: [(usize, usize); 3]| {
        let row = y * bw;
        let (s1, e1) = sub[1];
        let (c_lo, c_hi) = if s1 < e1 { ((s1 + 1) / 3, (e1 + 1) / 3) } else { (0, 0) };
        let visible_y = (window.y0..window.y1).contains(&y);

        if visible_y {
            let mut a = [0usize; 3];
            let mut b = [0usize; 3];
            let mut min_a = usize::MAX;
            let mut max_b = 0usize;
            for k in 0..3 {
                let (sk, ek) = sub[k];
                if sk < ek {
                    let ak = sk.max(wx0_3);
                    let bk = ek.min(wx1_3);
                    if ak < bk {
                        a[k] = ak;
                        b[k] = bk;
                        if ak < min_a {
                            min_a = ak;
                        }
                        if bk > max_b {
                            max_b = bk;
                        }
                    }
                }
            }
            if min_a < max_b {
                let lo = min_a / 3;
                let hi = max_b.div_ceil(3);
                let base = window.index(window.x0, y);
                let mut fringe = |xs: std::ops::Range<usize>| {
                    let range = base + (xs.start - window.x0)..base + (xs.end - window.x0);
                    fringe_owners(
                        &mut roof_ids[range.clone()],
                        &height_buf[row + xs.start..row + xs.end],
                        &coverage[range],
                        shapes,
                        id,
                    );
                };
                if c_lo < c_hi {
                    let cm_lo = c_lo.clamp(lo, hi);
                    let cm_hi = c_hi.clamp(lo, hi);
                    if lo < cm_lo {
                        fringe(lo..cm_lo);
                    }
                    if cm_hi < hi {
                        fringe(cm_hi..hi);
                    }
                } else {
                    fringe(lo..hi);
                }
                let all_nonempty = a[0] < b[0] && a[1] < b[1] && a[2] < b[2];
                let full_lo = if all_nonempty { a[0].max(a[1]).max(a[2]).div_ceil(3) } else { hi };
                let full_hi = if all_nonempty { b[0].min(b[1]).min(b[2]) / 3 } else { lo };
                let cov_row = &mut coverage[base..base + win_w];
                if full_lo < full_hi {
                    for x in lo..full_lo {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                    cov_row[full_lo - window.x0..full_hi - window.x0].fill(0x1ff);
                    for x in full_hi..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else if hi - lo <= 8 {
                    for x in lo..hi {
                        cov_row[x - window.x0] |= pixel_submask(x, a[0], b[0])
                            | (pixel_submask(x, a[1], b[1]) << 3)
                            | (pixel_submask(x, a[2], b[2]) << 6);
                    }
                } else {
                    for k in 0..3 {
                        if a[k] < b[k] {
                            mark_run(a[k] - wx0_3, b[k] - wx0_3, 3 * k, cov_row);
                        }
                    }
                }
            }
        }

        if c_lo >= c_hi {
            return;
        }
        if track_ao && (ao_win.y0..ao_win.y1).contains(&y) {
            let ax0 = c_lo.max(ao_win.x0);
            let ax1 = c_hi.min(ao_win.x1);
            if ax0 < ax1 {
                ao_emitter.write_run_scalar(ao_win.index(ax0, y), ax1 - ax0, ao_strength, ao_code);
            }
        }
        for x in c_lo..c_hi {
            let idx = row + x;
            let (z, normal) = if flat {
                (shape.height, [0.0f32, 0.0, 1.0])
            } else {
                eval_pitched_roof(
                    shape.roof_shape,
                    frame,
                    shape.radial.as_ref(),
                    [x as f64 + 0.5 + origin_x, y as f64 + 0.5 + origin_y],
                    shape.eaves,
                    rise,
                    m_per_px,
                )
            };
            if let Some(cols) = columns.as_deref_mut() {
                cols.caster(idx, height_buf[idx], shape, z);
            }
            if z >= height_buf[idx] {
                height_buf[idx] = z;
                if visible_y && (window.x0..window.x1).contains(&x) {
                    let vi = window.index(x, y);
                    slopes.set(vi, normal);
                    roof_ids[vi] = id;
                }
            }
        }
    };

    for face in faces {
        face.pixel_rows((origin_x, origin_y, bw, bh), &mut flush_row);
    }
}

fn eval_pitched_roof(
    shape: RoofShape,
    frame: RoofFrame,
    radial: Option<&RadialFootprint>,
    p: [f64; 2],
    eaves: f32,
    rise: f32,
    m_per_px: f64,
) -> (f32, [f32; 3]) {
    let rx = p[0] - frame.center[0];
    let ry = p[1] - frame.center[1];
    let du = rx * frame.u[0] + ry * frame.u[1];
    let dv = rx * frame.v[0] + ry * frame.v[1];

    // The height at `t` from the ridge to the eaves, and how much steeper it is than a single pitch.
    let pitched = |t: f64, two: bool| {
        let (h, steeper) = if two { RoofShape::two_pitches(t) } else { (1.0 - f64::from(t as f32), 1.0) };
        (eaves + rise * h as f32, steeper as f32)
    };

    match shape {
        RoofShape::Skillion => {
            // Linearly descends along +u from -half_u (height) to +half_u (eaves).
            let t = ((du + frame.half_u) / (2.0 * frame.half_u)).clamp(0.0, 1.0) as f32;
            let z = eaves + rise * (1.0 - t);
            let slope = rise / (2.0 * frame.half_u * m_per_px) as f32;
            let n = normalize3([frame.u[0] as f32 * slope, frame.u[1] as f32 * slope, 1.0]);
            (z, n)
        }
        RoofShape::Gabled | RoofShape::Gambrel => {
            // Ridge runs along `v` at `du = 0`; descends symmetrically along `+/- u`.
            let (z, steeper) = pitched((du.abs() / frame.half_u).clamp(0.0, 1.0), shape == RoofShape::Gambrel);
            let sign = if du >= 0.0 { 1.0f32 } else { -1.0 };
            let slope = steeper * rise / (frame.half_u * m_per_px) as f32;
            let n = normalize3([frame.u[0] as f32 * sign * slope, frame.u[1] as f32 * sign * slope, 1.0]);
            (z, n)
        }
        RoofShape::Saltbox => {
            let ridge_u = RoofShape::SALTBOX_RIDGE * frame.half_u;
            let (span, sign) =
                if du >= ridge_u { (frame.half_u - ridge_u, 1.0f32) } else { (frame.half_u + ridge_u, -1.0) };
            let t = ((du - ridge_u).abs() / span.max(1e-3)).clamp(0.0, 1.0) as f32;
            let z = eaves + rise * (1.0 - t);
            let slope = rise / (span.max(1e-3) * m_per_px) as f32;
            let n = normalize3([frame.u[0] as f32 * sign * slope, frame.u[1] as f32 * sign * slope, 1.0]);
            (z, n)
        }
        RoofShape::Round => {
            // Barrel vault arched across `u`, running along ridge `v`.
            let nu = (du / frame.half_u).clamp(-1.0, 1.0);
            let h_frac = (1.0 - nu * nu).max(0.0).sqrt() as f32;
            let z = eaves + rise * h_frac;
            let dz_du_m = -(nu as f32 * rise) / ((frame.half_u * m_per_px) as f32 * h_frac.max(0.18));
            let n = normalize3([-frame.u[0] as f32 * dz_du_m, -frame.u[1] as f32 * dz_du_m, 1.0]);
            (z, n)
        }
        RoofShape::Hipped | RoofShape::HalfHipped | RoofShape::Mansard => {
            // Ridge along longer axis; slopes down on all 4 sides at equal pitch.
            let (long_d, long_h, short_d, short_h, long_axis, short_axis) = if frame.half_v >= frame.half_u {
                (dv, frame.half_v, du, frame.half_u, frame.v, frame.u)
            } else {
                (du, frame.half_u, dv, frame.half_v, frame.u, frame.v)
            };
            let ridge_half = (long_h - short_h).max(0.0);
            // The hips of a half-hipped roof start lower, so its end walls reach above the eaves.
            let lower = if shape == RoofShape::HalfHipped { RoofShape::HALF_HIP * short_h } else { 0.0 };
            let end_dist = (long_d.abs() - ridge_half - lower).max(0.0);
            let side_dist = short_d.abs();
            let d = end_dist.max(side_dist);
            let (z, steeper) = pitched((d / short_h).clamp(0.0, 1.0), shape == RoofShape::Mansard);
            let slope = steeper * rise / (short_h * m_per_px) as f32;
            let (axis, sign) = if end_dist > side_dist {
                (long_axis, if long_d >= 0.0 { 1.0f32 } else { -1.0 })
            } else {
                (short_axis, if short_d >= 0.0 { 1.0f32 } else { -1.0 })
            };
            let n = normalize3([axis[0] as f32 * sign * slope, axis[1] as f32 * sign * slope, 1.0]);
            (z, n)
        }
        RoofShape::Pyramidal => {
            if let Some((t, grad_t)) = radial.and_then(|r| r.eval(p)) {
                // z(t) = eaves + rise * (1 - t) -> -grad(z) = (rise / m_per_px) * grad_t
                let z = eaves + rise * (1.0 - t as f32);
                let scale = (f64::from(rise) / m_per_px) as f32;
                let n = normalize3([grad_t[0] as f32 * scale, grad_t[1] as f32 * scale, 1.0]);
                return (z, n);
            }
            let nu = (du.abs() / frame.half_u).clamp(0.0, 1.0);
            let nv = (dv.abs() / frame.half_v).clamp(0.0, 1.0);
            let t = nu.max(nv) as f32;
            let z = eaves + rise * (1.0 - t);
            let (axis, sign, half) = if nu >= nv {
                (frame.u, if du >= 0.0 { 1.0f32 } else { -1.0 }, frame.half_u)
            } else {
                (frame.v, if dv >= 0.0 { 1.0f32 } else { -1.0 }, frame.half_v)
            };
            let slope = rise / (half * m_per_px) as f32;
            (z, normalize3([axis[0] as f32 * sign * slope, axis[1] as f32 * sign * slope, 1.0]))
        }
        RoofShape::Dome => {
            // MapLibre Style Spec: "A dome profile extruded radially over the footprint."
            // Using exact radial fraction `t` in [0, 1] from centroid to the polygon boundary:
            //   z(t) = eaves + rise * sqrt(1 - t^2)
            //   -grad(z) = (rise * t / (sqrt(1 - t^2) * m_per_px)) * grad_t
            // On circular/octagonal footprints this yields a smooth hemispherical dome; on
            // rectangular footprints every outer edge smoothly meets `eaves` (radial cloister dome)
            // with exact outward surface normals and zero dead flat corners.
            let (t, grad_t) = if let Some(pair) = radial.and_then(|r| r.eval(p)) {
                pair
            } else {
                let nu = du.abs() / frame.half_u;
                let nv = dv.abs() / frame.half_v;
                if nu >= nv {
                    let s = if du >= 0.0 { 1.0 } else { -1.0 };
                    (nu.clamp(0.0, 1.0), [frame.u[0] * s / frame.half_u, frame.u[1] * s / frame.half_u])
                } else {
                    let s = if dv >= 0.0 { 1.0 } else { -1.0 };
                    (nv.clamp(0.0, 1.0), [frame.v[0] * s / frame.half_v, frame.v[1] * s / frame.half_v])
                }
            };
            let tf = t as f32;
            let h_frac = (1.0 - tf * tf).max(0.0).sqrt();
            let z = eaves + rise * h_frac;
            let slope_factor = (rise * tf) / (h_frac.max(0.22) * m_per_px as f32);
            let n = normalize3([grad_t[0] as f32 * slope_factor, grad_t[1] as f32 * slope_factor, 1.0]);
            (z, n)
        }
        RoofShape::Flat => (eaves + rise, [0.0, 0.0, 1.0]),
    }
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
    [v[0] / len, v[1] / len, v[2] / len]
}

// A vertical distance above the radius cannot contribute. One byte per
// pixel suffices for the entire short-radius path, including the reverse scan.
fn distances_above_u8(emitters: &[u8], w: usize, limit: u8, target: u8, uniform: bool) -> Vec<u8> {
    let mut distance = vec![0u8; emitters.len()];
    let mut prev = vec![limit; w];
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{prelude::*, u8x16};
        let zero = u8x16::splat(simd, 0);
        let one = u8x16::splat(simd, 1);
        let lim = u8x16::splat(simd, limit);
        let tgt = u8x16::splat(simd, target);
        for (row, src) in distance.chunks_exact_mut(w).zip(emitters.chunks_exact(w)) {
            let (dst_c, dst_t) = row.as_chunks_mut::<16>();
            let (prev_c, prev_t) = prev.as_chunks_mut::<16>();
            let (src_c, src_t) = src.as_chunks::<16>();
            if uniform {
                for ((d, p), s) in dst_c.iter_mut().zip(prev_c).zip(src_c) {
                    let sv = u8x16::from_slice(simd, s);
                    let pv = u8x16::from_slice(simd, p);
                    let next = pv.saturating_add(one).min(lim);
                    let out = sv.simd_eq(zero).select(next, zero).to_array();
                    *p = out;
                    *d = out;
                }
                for ((dst, d), &s) in dst_t.iter_mut().zip(prev_t).zip(src_t) {
                    *d = if s != 0 { 0 } else { (*d + 1).min(limit) };
                    *dst = *d;
                }
            } else {
                for ((d, p), s) in dst_c.iter_mut().zip(prev_c).zip(src_c) {
                    let sv = u8x16::from_slice(simd, s);
                    let pv = u8x16::from_slice(simd, p);
                    let next = pv.saturating_add(one).min(lim);
                    let out = sv.simd_eq(tgt).select(zero, next).to_array();
                    *p = out;
                    *d = out;
                }
                for ((dst, d), &s) in dst_t.iter_mut().zip(prev_t).zip(src_t) {
                    *d = if s == target { 0 } else { (*d + 1).min(limit) };
                    *dst = *d;
                }
            }
        }
    });
    #[cfg(not(simd))]
    for (row, src) in distance.chunks_exact_mut(w).zip(emitters.chunks_exact(w)) {
        for ((dst, d), &s) in row.iter_mut().zip(&mut prev).zip(src) {
            *d = if (uniform && s != 0) || s == target { 0 } else { (*d + 1).min(limit) };
            *dst = *d;
        }
    }
    distance
}

fn short_ao(distance: &[u8], w: usize, radius: f32, strength: f32, out: &mut [f32], window: RoofWindow) {
    debug_assert!(radius > 1.0 && radius <= 24.0);
    let limit = radius.ceil() as u16;
    let r = limit as usize - 1;
    let inv = 1.0 / radius;
    let far = limit * limit;
    let light: Vec<_> = (0..=far)
        .map(|d2| {
            let d2 = f32::from(d2);
            if d2 >= radius * radius {
                return 1.0;
            }
            let a = (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0);
            1.0 - strength * a * a.sqrt()
        })
        .collect();
    // The center candidate is at most limit². For limit <= 15 this
    // fits in a byte, so saturating any larger sum cannot change the minimum.
    #[cfg(simd)]
    if limit <= 15 && window.width() >= 16 {
        return ao_rows_u8_simd(distance, w, r, &light, out, window);
    }
    ao_rows(distance, w, r, &light, out, window, nearest8);
}

#[cfg(simd)]
fn ao_rows_u8_simd(distance: &[u8], w: usize, r: usize, light: &[f32], out: &mut [f32], window: RoofWindow) {
    use crate::render::v128::{u8x16 as v_u8x16, u8x16_swizzle, v128_load, v128_store};
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{prelude::*, u8x16};
        let limit = (r + 1) as u8;
        let limit_sq = limit * limit;
        let mut prev = vec![limit; w];
        let mut squared = vec![limit_sq; w + 2 * r];
        let one = u8x16::splat(simd, 1);
        let zero = u8x16::splat(simd, 0);
        let far_v = u8x16::splat(simd, limit_sq);
        let sq_lut = v_u8x16(0, 1, 4, 9, 16, 25, 36, 49, 64, 81, 100, 121, 144, 169, 196, 225);
        let light0 = [light[0]; 16];
        let ones16 = [1.0f32; 16];
        let dx2_lut: [u8x16<_>; 16] = std::array::from_fn(|dx| u8x16::splat(simd, (dx * dx) as u8));

        for (y, row) in distance.chunks_exact(w).enumerate().skip(window.y0).rev() {
            let (prev_c, prev_t) = prev.as_chunks_mut::<16>();
            let (row_c, row_t) = row.as_chunks::<16>();
            let (sq_c, sq_t) = squared[r..r + w].as_chunks_mut::<16>();
            for ((p, above), sq) in prev_c.iter_mut().zip(row_c).zip(sq_c) {
                let d = u8x16::from_slice(simd, above).min(u8x16::from_slice(simd, p).saturating_add(one));
                let d_arr = d.to_array();
                *p = d_arr;
                // SAFETY: `d_arr` and `sq` are `[u8; 16]` (16 bytes).
                unsafe {
                    let dv = v128_load(d_arr.as_ptr() as *const _);
                    v128_store(sq.as_mut_ptr() as *mut _, u8x16_swizzle(sq_lut, dv));
                }
            }
            for ((d, &above), v) in prev_t.iter_mut().zip(row_t).zip(sq_t) {
                *d = above.min(*d + 1);
                *v = *d * *d;
            }
            if y >= window.y1 {
                continue;
            }
            let offset = (y - window.y0) * window.width();
            let dst = &mut out[offset..offset + window.width()];
            let sq_win = &squared[window.x0..window.x1 + 2 * r];
            let scan = |x: usize| -> [f32; 16] {
                let load = |j: usize| u8x16::from_slice(simd, &sq_win[j..j + 16]);
                let mut best = load(x);
                if best.simd_eq(zero).all_true() {
                    return light0;
                }
                // `r <= 14 < 16`, so `[x - r .. x - r + 16]`, `[x .. x + 16]`, and `[x + r .. x + r + 16]`
                // cover the full `[x - r .. x + 16 + r)` neighborhood. If its minimum equals `limit_sq`,
                // no wall lies within radius `r` horizontally or vertically.
                if best.min(load(x - r)).min(load(x + r)).simd_eq(far_v).all_true() {
                    return ones16;
                }
                for dx in 1..=r {
                    let dx2 = dx2_lut[dx];
                    if best.simd_le(dx2).all_true() {
                        break;
                    }
                    let dy2 = load(x - dx).min(load(x + dx));
                    best = best.min(dy2.saturating_add(dx2));
                }
                if best.simd_eq(far_v).all_true() {
                    return ones16;
                }
                best.to_array().map(|d2| light[d2 as usize])
            };
            let (groups, tail) = dst.as_chunks_mut::<16>();
            for (i, group) in groups.iter_mut().enumerate() {
                *group = scan(i * 16 + r);
            }
            let mut done = groups.len() * 16;
            if done != 0 && tail.len() >= 4 {
                let last = dst.len() - 16;
                dst[last..].copy_from_slice(&scan(last + r));
                done = dst.len();
            }
            for (i, v) in dst.iter_mut().enumerate().skip(done) {
                let mut best = u16::from(sq_win[i + r]);
                for dx in 1..=r {
                    if best <= (dx * dx) as u16 {
                        break;
                    }
                    let dy2 = u16::from(sq_win[i + r - dx]).min(u16::from(sq_win[i + r + dx]));
                    best = best.min(dy2 + (dx * dx) as u16);
                }
                *v = light[best as usize];
            }
        }
    });
}

fn ao_rows<D>(
    distance: &[u8],
    w: usize,
    r: usize,
    light: &[f32],
    out: &mut [f32],
    window: RoofWindow,
    scan: impl Fn(&[D], usize, &[f32], &mut [f32]) -> usize,
) where
    D: Copy + From<u8> + Into<u16> + std::ops::Mul<Output = D>,
{
    let square = |d| D::from(d) * D::from(d);
    let limit = (r + 1) as u8;
    let mut prev = vec![limit; w];
    let mut squared = vec![square(limit); w + 2 * r];
    // Rows below the window still contribute vertical distances.
    for (y, row) in distance.chunks_exact(w).enumerate().skip(window.y0).rev() {
        for ((d, &above), v) in prev.iter_mut().zip(row).zip(&mut squared[r..r + w]) {
            *d = above.min(*d + 1);
            *v = square(*d);
        }
        if y >= window.y1 {
            continue;
        }
        let offset = (y - window.y0) * window.width();
        let dst = &mut out[offset..offset + window.width()];
        let squared = &squared[window.x0..window.x1 + 2 * r];
        let done = scan(squared, r, light, dst);
        for (i, v) in dst.iter_mut().enumerate().skip(done) {
            let mut best: u16 = squared[i + r].into();
            for dx in 1..=r {
                if best <= (dx * dx) as u16 {
                    break;
                }
                let dy2 = squared[i + r - dx].into().min(squared[i + r + dx].into());
                best = best.min(dy2 + (dx * dx) as u16);
            }
            *v = light[best as usize];
        }
    }
}

// Return the number of pixels written. Each lane starts with the
// nearest wall in its own column, then checks columns on either side.
#[cfg(simd)]
macro_rules! nearest_columns {
    ($name:ident, $word:ty, $vector:ident, $lanes:literal) => {
        #[inline]
        fn $name(squared: &[$word], r: usize, light: &[f32], dst: &mut [f32]) -> usize {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                use fearless_simd::{prelude::*, $vector};
                let scan = |x: usize| {
                    let load = |j: usize| $vector::from_slice(simd, &squared[j..j + $lanes]);
                    let mut best = load(x);
                    for dx in 1..=r {
                        let dx2 = $vector::splat(simd, (dx * dx) as $word);
                        if best.simd_le(dx2).all_true() { break; }
                        let dy2 = load(x - dx).min(load(x + dx));
                        best = best.min(dy2.saturating_add(dx2));
                    }
                    best.to_array().map(|d2| light[d2 as usize])
                };
                let (groups, tail) = dst.as_chunks_mut::<$lanes>();
                for (i, group) in groups.iter_mut().enumerate() {
                    *group = scan(i * $lanes + r);
                }
                let done = groups.len() * $lanes;
                // Only squared is read, so overlapping the last complete
                // vector rewrites identical values without reading past the row.
                // One to three leftover pixels are cheaper to finish directly.
                if done != 0 && tail.len() >= 4 {
                    let last = dst.len() - $lanes;
                    dst[last..].copy_from_slice(&scan(last + r));
                    dst.len()
                } else {
                    done
                }
            })
        }
    };
}

#[cfg(simd)]
nearest_columns!(nearest8, u16, u16x8, 8);
#[cfg(not(simd))]
fn nearest8(_: &[u16], _: usize, _: &[f32], _: &mut [f32]) -> usize {
    0
}

#[cfg(simd)]
#[inline(always)]
fn skip_handled_u8(row: &[u8], handled: u8) -> usize {
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{prelude::*, u8x16};
        let zero = u8x16::splat(simd, 0);
        let done = u8x16::splat(simd, handled);
        let mut n = 0;
        for group in row.as_chunks::<16>().0 {
            let s = u8x16::from_slice(simd, group);
            if !(s.simd_eq(zero) | s.simd_eq(done)).all_true() {
                break;
            }
            n += 16;
        }
        n
    })
}

fn compute_ground_ao_emitter(
    emitter: AoEmitter,
    w: usize,
    h: usize,
    radius: f32,
    window: RoofWindow,
    strengths: AoStrengths,
) -> Vec<f32> {
    match emitter {
        AoEmitter::Empty => vec![1.0; window.width() * (window.y1 - window.y0)],
        AoEmitter::F32(emitters) => compute_ground_ao_window(emitters, w, h, radius, window, strengths),
        AoEmitter::Indexed { buf, palette, weak_rows } => {
            compute_ground_ao_indexed(buf, &palette, &weak_rows, w, h, radius, window, strengths)
        }
    }
}

struct AoKernel {
    inv: f32,
    r2: f32,
    r: usize,
    side: usize,
    kernel: Vec<(f32, f32)>,
    max_dx_for_dy: Vec<Option<usize>>,
}

impl AoKernel {
    fn new(radius: f32, w: usize, h: usize) -> Self {
        let inv = 1.0 / radius;
        let r2 = radius * radius;
        let r = (radius.ceil() as usize).saturating_sub(1).min(w.max(h));
        let falloff = |dx: usize, dy: usize| {
            let d2 = (dx as f32) * (dx as f32) + (dy as f32) * (dy as f32);
            let a = if d2 < r2 { (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0) } else { 0.0 };
            // Keep both factors so strength * a * sqrt(a) rounds as before.
            (a, a.sqrt())
        };
        let side = (r + 1).min(MAX_PAD_PX + 1);
        let mut kernel = Vec::with_capacity(side * side);
        for dy in 0..side {
            kernel.extend((0..side).map(|dx| falloff(dx, dy)));
        }
        let mut max_dx_for_dy = Vec::with_capacity(r + 1);
        for dy in 0..=r {
            let dy2 = (dy as f32) * (dy as f32);
            if dy2 >= r2 {
                max_dx_for_dy.push(None);
            } else {
                let mut mdx = ((r2 - dy2).sqrt().ceil() as usize).saturating_sub(1).min(w);
                while mdx > 0 && (mdx as f32) * (mdx as f32) + dy2 >= r2 {
                    mdx -= 1;
                }
                max_dx_for_dy.push(Some(mdx));
            }
        }
        Self { inv, r2, r, side, kernel, max_dx_for_dy }
    }

    #[inline]
    fn splat_run(&self, y: usize, start: usize, end: usize, s: f32, window: RoofWindow, out: &mut [f32]) {
        let win_w = window.width();
        let ny_lo = y.saturating_sub(self.r).max(window.y0);
        let ny_hi = y.saturating_add(self.r).min(window.y1 - 1);
        for ny in ny_lo..=ny_hi {
            let dy = y.abs_diff(ny);
            let Some(max_dx) = self.max_dx_for_dy[dy] else {
                continue;
            };
            let light = |dx: usize| {
                let (a, root) = if dx < self.side && dy < self.side {
                    self.kernel[dy * self.side + dx]
                } else {
                    let d2 = (dx as f32) * (dx as f32) + (dy as f32) * (dy as f32);
                    let a = if d2 < self.r2 { (1.0 - d2.sqrt() * self.inv).clamp(0.0, 1.0) } else { 0.0 };
                    (a, a.sqrt())
                };
                1.0 - s * a * root
            };
            let dst = &mut out[(ny - window.y0) * win_w..(ny - window.y0 + 1) * win_w];
            let center = light(0);
            let mid_lo = start.max(window.x0);
            let mid_hi = end.min(window.x1);
            if mid_lo < mid_hi {
                for v in &mut dst[mid_lo - window.x0..mid_hi - window.x0] {
                    *v = v.min(center);
                }
            }
            if max_dx > 0 {
                let left_lo = start.saturating_sub(max_dx).max(window.x0);
                let left_hi = start.min(window.x1);
                for nx in left_lo..left_hi {
                    let v = &mut dst[nx - window.x0];
                    *v = v.min(light(start - nx));
                }
                let right_lo = end.max(window.x0);
                let right_hi = end.saturating_add(max_dx).min(window.x1);
                for nx in right_lo..right_hi {
                    let v = &mut dst[nx - window.x0];
                    *v = v.min(light(nx - end + 1));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_ground_ao_indexed(
    emitters: Vec<u8>,
    palette: &[f32],
    weak_rows: &[(usize, usize)],
    w: usize,
    h: usize,
    radius: f32,
    window: RoofWindow,
    strengths: AoStrengths,
) -> Vec<f32> {
    let win_w = window.width();
    let len = win_w * (window.y1 - window.y0);
    let Some(&first_code) = emitters.iter().find(|&&c| c != 0) else {
        return vec![1.0; len];
    };
    let first = palette[first_code as usize - 1];
    let uniform = !strengths.mixed
        || palette.iter().all(|&s| (s - first).abs() <= 1e-4)
        || emitters.iter().all(|&c| c == 0 || (palette[c as usize - 1] - first).abs() <= 1e-4);
    if uniform && radius > 24.0 {
        let f32_buf: Vec<f32> = emitters.into_iter().map(|c| if c != 0 { first } else { 0.0 }).collect();
        return uniform_ao(f32_buf, w, radius, first, window);
    }
    let mut out = Vec::new();
    let mut handled_code = 0u8;
    if radius <= 24.0 && radius > 1.0 {
        let strong_code =
            if uniform || first == strengths.peak { first_code } else { emitters.iter().copied().max().unwrap_or(0) };
        let strong = palette[strong_code as usize - 1];
        let mut count = 0usize;
        let dense = emitters.chunks(2048).any(|chunk| {
            count += if uniform {
                chunk.iter().filter(|&&c| c != 0).count()
            } else {
                chunk.iter().filter(|&&c| c == strong_code).count()
            };
            count > emitters.len() / 16
        });
        if dense {
            let distance = distances_above_u8(&emitters, w, radius.ceil() as u8, strong_code, uniform);
            out = vec![0.0; len];
            short_ao(&distance, w, radius, strong, &mut out, window);
            if uniform {
                return out;
            }
            handled_code = strong_code;
        }
    }
    if out.is_empty() {
        out = vec![1.0; len];
    }
    let ak = AoKernel::new(radius, w, h);
    let y_lo = window.y0.saturating_sub(ak.r);
    let y_hi = window.y1.saturating_add(ak.r).min(h);
    let x_lo = window.x0.saturating_sub(ak.r);
    let x_hi = window.x1.saturating_add(ak.r).min(w);
    let use_weak_bounds = handled_code == palette.len() as u8 && weak_rows.len() == h;
    for y in y_lo..y_hi {
        let (rx_lo, rx_hi) = if use_weak_bounds {
            let (wx0, wx1) = weak_rows[y];
            if wx0 >= wx1 {
                continue;
            }
            (x_lo.max(wx0), x_hi.min(wx1))
        } else {
            (x_lo, x_hi)
        };
        if rx_lo >= rx_hi {
            continue;
        }
        let row = &emitters[y * w..(y + 1) * w];
        let mut x = rx_lo;
        while x < rx_hi {
            let code = row[x];
            if code == 0 || code == handled_code {
                x += 1;
                #[cfg(simd)]
                if x + 16 <= rx_hi {
                    x += skip_handled_u8(&row[x..rx_hi], handled_code);
                }
                continue;
            }
            let start = x;
            x += 1;
            while x < rx_hi && row[x] == code {
                x += 1;
            }
            let s = if uniform { first } else { palette[code as usize - 1] };
            ak.splat_run(y, start, x, s, window, &mut out);
        }
    }
    out
}

// Bounds on positive emitter strengths across shapes. Rasterization only
// selects a maximum, so each nonzero pixel inherits one of these strengths.
// The bounds may include offscreen or occluded walls.
#[derive(Default)]
struct AoStrengths {
    peak: f32,
    mixed: bool,
}

impl AoStrengths {
    fn include(&mut self, s: f32) {
        if s > 0. {
            self.mixed |= self.peak > 0. && self.peak != s;
            self.peak = self.peak.max(s);
        }
    }
}

#[cfg(test)]
#[cfg(test)]
fn compute_ground_ao(emitters: Vec<f32>, w: usize, h: usize, radius: f32, strengths: AoStrengths) -> Vec<f32> {
    compute_ground_ao_window(emitters, w, h, radius, RoofWindow { x0: 0, y0: 0, x1: w, y1: h }, strengths)
}

/// Equal-strength emitters on a scanline form a segment. The nearest point
/// on it determines the strongest occlusion: directly above or below the
/// segment, or at one of its endpoints. Overlapping segments take the minimum
/// remaining light, including where walls have different strengths.
#[cold]
#[inline(never)]
fn compute_ground_ao_window(
    mut emitters: Vec<f32>,
    w: usize,
    h: usize,
    radius: f32,
    window: RoofWindow,
    strengths: AoStrengths,
) -> Vec<f32> {
    let win_w = window.width();
    let len = win_w * (window.y1 - window.y0);
    let Some(&first) = emitters.iter().find(|&&s| s > 0.0) else {
        emitters.truncate(len);
        emitters.fill(1.0);
        return emitters;
    };
    let uniform = !strengths.mixed || emitters.iter().all(|&s| s <= 0.0 || (s - first).abs() <= 1e-4);
    if uniform && radius > 24.0 {
        return uniform_ao(emitters, w, radius, first, window);
    }
    if uniform && radius > 1.0 {
        let limit = radius.ceil() as u8;
        let mut distance = vec![0u8; emitters.len()];
        let mut prev = vec![limit; w];
        for (row, src) in distance.chunks_exact_mut(w).zip(emitters.chunks_exact(w)) {
            for ((dst, d), &s) in row.iter_mut().zip(&mut prev).zip(src) {
                *d = if s > 0.0 { 0 } else { (*d + 1).min(limit) };
                *dst = *d;
            }
        }
        emitters.truncate(len);
        short_ao(&distance, w, radius, first, &mut emitters, window);
        return emitters;
    }
    let mut out = vec![1.0; len];
    let ak = AoKernel::new(radius, w, h);
    let y_lo = window.y0.saturating_sub(ak.r);
    let y_hi = window.y1.saturating_add(ak.r).min(h);
    let x_lo = window.x0.saturating_sub(ak.r);
    let x_hi = window.x1.saturating_add(ak.r).min(w);
    for y in y_lo..y_hi {
        let row = &emitters[y * w..(y + 1) * w];
        let mut x = x_lo;
        while x < x_hi {
            let strength = row[x];
            if strength <= 0.0 {
                x += 1;
                continue;
            }
            let start = x;
            x += 1;
            while x < x_hi && row[x] == strength {
                x += 1;
            }
            let s = if uniform { first } else { strength };
            ak.splat_run(y, start, x, s, window, &mut out);
        }
    }
    out
}

/// For binary input two vertical scans give exact distances. Reuse that
/// buffer for squared distances and then for the horizontal EDT output.
fn uniform_ao(mut distance: Vec<f32>, w: usize, radius: f32, strength: f32, window: RoofWindow) -> Vec<f32> {
    let mut prev = vec![1e6f32; w];
    for row in distance.chunks_exact_mut(w) {
        for (v, d) in row.iter_mut().zip(&mut prev) {
            *d = if *v > 0.0 { 0.0 } else { *d + 1.0 };
            *v = *d;
        }
    }
    prev.fill(1e6);
    let mut sites = vec![0; w];
    let mut breaks = vec![0.0; w + 1];
    let mut squared = vec![0.0; w];
    let inv = 1.0 / radius;
    for (y, row) in distance.chunks_exact_mut(w).enumerate().skip(window.y0).rev() {
        for (v, d) in row.iter_mut().zip(&mut prev) {
            *d = v.min(*d + 1.0);
            *v = *d * *d;
        }
        if y >= window.y1 {
            continue;
        }
        edt_1d(row, &mut squared, &mut sites, &mut breaks);
        for (v, &d2) in row[window.x0..window.x1].iter_mut().zip(&squared[window.x0..window.x1]) {
            let a = (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0);
            *v = if d2 < radius * radius { 1.0 - strength * a * a.sqrt() } else { 1.0 };
        }
    }
    // Compact in increasing row order so unread values are never overwritten.
    let width = window.width();
    for (i, y) in (window.y0..window.y1).enumerate() {
        let start = y * w + window.x0;
        distance.copy_within(start..start + width, i * width);
    }
    distance.truncate(width * (window.y1 - window.y0));
    distance
}

/// 1D squared Euclidean distance transform in O(n) via lower envelope of parabolas.
fn edt_1d(f: &[f32], out: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    for q in 1..n {
        let fq = f[q];
        if fq >= 1e11 {
            continue;
        }
        let qf = q as f32;
        loop {
            let vk = v[k];
            let vkf = vk as f32;
            let s = ((fq + qf * qf) - (f[vk] + vkf * vkf)) / (2.0 * (qf - vkf));
            if s <= z[k] {
                if k == 0 {
                    v[0] = q;
                    z[0] = f32::NEG_INFINITY;
                    z[1] = f32::INFINITY;
                    break;
                }
                k -= 1;
            } else {
                k += 1;
                v[k] = q;
                z[k] = s;
                z[k + 1] = f32::INFINITY;
                break;
            }
        }
    }
    let mut k = 0usize;
    for (q, dst) in out.iter_mut().enumerate().take(n) {
        let qf = q as f32;
        while z[k + 1] < qf {
            k += 1;
        }
        let d = qf - v[k] as f32;
        *dst = d * d + f[v[k]];
    }
}

/// Inline storage for a ray's active shadow intervals; spills to a Vec only beyond 4 disjoint spans.
#[derive(Default)]
struct SmallSpans {
    buf: [[f32; 2]; 4],
    len: usize,
    extra: Vec<[f32; 2]>,
}

impl SmallSpans {
    #[inline]
    fn clear(&mut self) {
        self.len = 0;
        self.extra.clear();
    }

    #[inline]
    fn as_slice(&self) -> &[[f32; 2]] {
        if self.extra.is_empty() { &self.buf[..self.len] } else { &self.extra }
    }

    #[inline]
    fn push(&mut self, lo: f32, hi: f32) {
        if self.extra.is_empty() {
            for span in &mut self.buf[..self.len] {
                if lo <= span[1] + 0.05 && hi >= span[0] - 0.05 {
                    span[0] = span[0].min(lo);
                    span[1] = span[1].max(hi);
                    return;
                }
            }
            if self.len < 4 {
                self.buf[self.len] = [lo, hi];
                self.len += 1;
            } else {
                self.extra.extend_from_slice(&self.buf);
                self.extra.push([lo, hi]);
            }
        } else {
            for span in &mut self.extra {
                if lo <= span[1] + 0.05 && hi >= span[0] - 0.05 {
                    span[0] = span[0].min(lo);
                    span[1] = span[1].max(hi);
                    return;
                }
            }
            self.extra.push([lo, hi]);
        }
    }

    #[inline]
    fn retain_above(&mut self, cutoff: f32) {
        if self.extra.is_empty() {
            let mut dst = 0;
            for src in 0..self.len {
                if self.buf[src][1] > cutoff {
                    self.buf[dst] = self.buf[src];
                    dst += 1;
                }
            }
            self.len = dst;
        } else {
            self.extra.retain(|&[_, hi]| hi > cutoff);
            if self.extra.len() <= 4 {
                self.len = self.extra.len();
                self.buf[..self.len].copy_from_slice(&self.extra);
                self.extra.clear();
            }
        }
    }
}

/// March parallel rays one row at a time. The horizon lives in ray coordinates.
/// Only two rows of heights are needed even for horizontal light.
struct ShadowSweep {
    width: usize,
    rows: usize,
    across: bool,
    forward: bool,
    slope: f64,
    dh_step: f32,
    inv_k: f32,
    k: f32,
}

impl ShadowSweep {
    fn new(bw: usize, bh: usize, [sx, sy]: [f64; 2], k: f32) -> Self {
        let across = sx.abs() >= sy.abs();
        let (width, rows, major, minor) = if across { (bh, bw, sx, sy) } else { (bw, bh, sy, sx) };
        let mut slope = minor / major.abs();
        // Cardinal and exact 45-degree angles can land 1 ULP off 0 or ±1 after trig/bearing
        // subtraction; snap them so `shared_steps()` stays on the batched SIMD wavefront.
        if slope.abs() <= 1e-12 {
            slope = 0.0;
        } else if (slope.abs() - 1.0).abs() <= 1e-12 {
            slope = slope.signum();
        }
        Self {
            width,
            rows,
            across,
            forward: major >= 0.,
            slope,
            dh_step: (1. + slope * slope).sqrt() as f32 * k,
            k,
            inv_k: 1. / k.max(1e-4),
        }
    }

    // Ray zero starts at the first pixel. Leave enough room on either
    // side for a one-pixel shift per step and the DDA's endpoint padding.
    fn origin(&self) -> usize {
        self.rows + 2
    }

    fn ray_count(&self) -> usize {
        self.width + 2 * self.origin() + 1
    }

    fn shared_steps(&self) -> bool {
        // Adding a ray's integer origin can change round() at a half pixel,
        // or flip which side of a corner is visited first. Keep those directions
        // on the original per-ray DDA. Axis and diagonal steps are exact.
        if self.slope == 0. || self.slope.abs() == 1. {
            return true;
        }
        // The ray clipper treats nearly axial angles as exactly axial.
        if self.slope.abs() < 1e-9 {
            return false;
        }
        let eps = (self.width + self.rows) as f64 * f64::EPSILON * 8.;
        (1..self.rows).all(|step| {
            let d = self.slope * step as f64;
            let f = (d - d.round()).abs();
            let prev = self.slope * (step - 1) as f64;
            let corner = prev.round() != d.round() && ((prev + d) - (prev.round() + d.round())).abs() <= eps;
            !corner && (f == 0. || f > eps) && f < 0.5 - eps
        })
    }

    fn row(&self, step: usize) -> usize {
        if self.forward { step } else { self.rows - 1 - step }
    }

    // Advance a full row of rays at once. Entries in the two height rows
    // include a halo for the two splat taps and the DDA corner sample.
    fn run(&self, heights: &[f32], mask: Option<&[bool]>) -> Vec<f32> {
        #[cfg(simd)]
        return fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => self.run_simd(simd, [heights], [1.], mask));
        #[cfg(not(simd))]
        self.run_scalar(heights, mask)
    }

    #[cfg(simd)]
    fn run_simd<S: fearless_simd::Simd, const N: usize>(
        &self,
        simd: S,
        heights: [&[f32]; N],
        alpha: [f32; N],
        mask: Option<&[bool]>,
    ) -> Vec<f32> {
        use fearless_simd::{f32x4, prelude::*};
        let w = self.width;
        let transposed_h = heights.map(|h| self.across.then(|| transpose_f32_simd(simd, h, w, self.rows)));
        let src_h: [&[f32]; N] = std::array::from_fn(|k| transposed_h[k].as_deref().unwrap_or(heights[k]));
        let mut dst_sh = vec![0.0f32; w * self.rows];

        let mut horizons = alpha.map(|_| vec![f32::NEG_INFINITY; self.ray_count()]);
        let mut previous = alpha.map(|_| vec![f32::NEG_INFINITY; w + 6]);
        let mut current = previous.clone();
        let mut levels = alpha.map(|_| vec![0.; w + 1]);
        let mut last = 0.0f64;
        let splat = |v| f32x4::splat(simd, v);
        let zero_v = splat(0.0);
        let one_v = splat(1.0);
        let neg_inf_v = splat(f32::NEG_INFINITY);
        let bias_v = splat(0.05);
        let inv_k_v = splat(self.inv_k);

        for step in 0..self.rows {
            let row = self.row(step);
            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1. - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0., 1.) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            // Include one ray to the left: it splats into pixel zero.
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let d_v = splat(d);
            for level in 0..N {
                let prev = &previous[level];
                let curr = &mut current[level];
                let incoming = &mut levels[level];
                let h_row = &src_h[level][row * w..(row + 1) * w];
                let (src_c, _) = h_row.as_chunks::<4>();
                let (dst_c, _) = curr[3..3 + w].as_chunks_mut::<4>();
                for (s, d) in src_c.iter().zip(dst_c.iter_mut()) {
                    let v = f32x4::from_slice(simd, s);
                    *d = v.simd_gt(zero_v).select(v, neg_inf_v).to_array();
                }
                let tail = src_c.len() * 4;
                for (h, &z) in curr[3 + tail..3 + w].iter_mut().zip(&h_row[tail..]) {
                    *h = if z > 0. { z } else { f32::NEG_INFINITY };
                }
                let rays = &mut horizons[level][start..start + w + 1];
                // The first ray starts one pixel before the visible row, at
                // index 2 in the three-pixel halo. Align both nearest samples
                // with that ray, including a possible intermediate corner.
                let old = (2. + before - low) as usize;
                let cur = (2. + near - low) as usize;
                let mid = if t < 0.5 { &prev[cur..] } else { &curr[old..] };
                let prior = &prev[old..old + w + 1];
                let next = &curr[cur..cur + w + 1];
                let middle = &mid[..w + 1];

                let d_prev_v = splat(d_prev);
                let first_v = splat(first);
                let second_v = splat(second);
                let d_prev_first = splat(d_prev + first);
                let d_prev_second = splat(d_prev + second);
                let mut i = 0;
                if N > 1 || mask.is_some() {
                    while i + 4 <= rays.len() {
                        let load = |v: &[f32]| f32x4::from_slice(simd, &v[i..i + 4]);
                        let mut h = load(rays).max_precise(load(prior) + d_prev_first);
                        if before != near {
                            h = h.max_precise(load(middle) + d_prev_second);
                        }
                        incoming[i..i + 4].copy_from_slice(&h.to_array());
                        let top = h.max_precise(load(next) + d_v);
                        rays[i..i + 4].copy_from_slice(&top.to_array());
                        i += 4;
                    }
                } else if before != near {
                    while i + 4 <= rays.len() {
                        let load = |v: &[f32]| f32x4::from_slice(simd, &v[i..i + 4]);
                        let h = load(rays)
                            .max_precise(load(prior) + d_prev_v + first_v)
                            .max_precise(load(middle) + d_prev_v + second_v);
                        incoming[i..i + 4].copy_from_slice(&h.to_array());
                        let top = h.max_precise(load(next) + d_v);
                        rays[i..i + 4].copy_from_slice(&top.to_array());
                        i += 4;
                    }
                } else {
                    while i + 4 <= rays.len() {
                        let load = |v: &[f32]| f32x4::from_slice(simd, &v[i..i + 4]);
                        let h = load(rays).max_precise(load(prior) + d_prev_v + first_v);
                        incoming[i..i + 4].copy_from_slice(&h.to_array());
                        let top = h.max_precise(load(next) + d_v);
                        rays[i..i + 4].copy_from_slice(&top.to_array());
                        i += 4;
                    }
                }
                for i in i..=w {
                    let mut h = rays[i];
                    // Match the order of additions in the two scalar paths:
                    // interval rays compute the exit distance before adding height.
                    if N > 1 || mask.is_some() {
                        h = h.max(prior[i] + (d_prev + first));
                        if before != near {
                            h = h.max(middle[i] + (d_prev + second));
                        }
                    } else {
                        h = h.max(prior[i] + d_prev + first);
                        if before != near {
                            h = h.max(middle[i] + d_prev + second);
                        }
                    }
                    incoming[i] = h;
                    rays[i] = h.max(next[i] + d);
                }
                // Only the outgoing edge can still receive a splat after a ray ends.
                let edge = if self.slope > 0. { w } else { 0 };
                let ray = edge as isize - 1 - low as isize;
                if step >= ray_step_bounds(ray, self.slope, self.rows, w as isize).1 {
                    incoming[edge] = f32::NEG_INFINITY;
                }
                if let Some(mask) = mask {
                    for (v, &skip) in incoming.iter_mut().zip(&mask[start..]) {
                        if skip {
                            *v = f32::NEG_INFINITY;
                        }
                    }
                }
            }
            let curr = &current[0];
            let incoming = &levels[0];
            // Gather the contributions from adjacent rays in splat order.
            let sh_row = &mut dst_sh[row * w..(row + 1) * w];
            let d_bias_v = splat(d + 0.05);
            let frac_v = splat(frac);
            let left_v = splat(left);
            let mut i = 0;
            while i + 4 <= w {
                let inc0 = f32x4::from_slice(simd, &incoming[i..i + 4]);
                let inc1 = f32x4::from_slice(simd, &incoming[i + 1..i + 5]);
                if !inc0.max_precise(inc1).simd_gt(d_bias_v).any_true() {
                    i += 4;
                    continue;
                }
                let z = f32x4::from_slice(simd, &curr[3 + i..7 + i]).max_precise(zero_v) + d_v;
                // Take the strongest contribution on each ray before filtering
                // between rays. The receiver height always comes from all roofs.
                let coverage = |v| super::simd::clamp01(simd, (v - z - bias_v) * inv_k_v);
                let mut cov0 = coverage(inc0) * splat(alpha[0]);
                let mut cov1 = coverage(inc1) * splat(alpha[0]);
                for level in 1..N {
                    let load = |j| f32x4::from_slice(simd, &levels[level][j..j + 4]);
                    let weight = splat(alpha[level]);
                    cov0 = cov0.max_precise(coverage(load(i)) * weight);
                    cov1 = cov1.max_precise(coverage(load(i + 1)) * weight);
                }
                let value = (cov0 * frac_v + cov1 * left_v).min_precise(one_v);
                sh_row[i..i + 4].copy_from_slice(&value.to_array());
                i += 4;
            }
            for i in i..w {
                let z = curr[3 + i].max(0.) + d;
                let coverage = |j: usize| {
                    (0..N)
                        .map(|level| ((levels[level][j] - z - 0.05) * self.inv_k).clamp(0., 1.) * alpha[level])
                        .fold(0., f32::max)
                };
                sh_row[i] = (coverage(i) * frac + coverage(i + 1) * left).min(1.);
            }
            std::mem::swap(&mut previous, &mut current);
            last = x;
        }
        // Release the transposed height buffer before allocating the final shadow buffer.
        drop(transposed_h);
        if self.across { transpose_f32_simd(simd, &dst_sh, self.rows, w) } else { dst_sh }
    }

    #[cfg(not(simd))]
    fn run_scalar(&self, heights: &[f32], mask: Option<&[bool]>) -> Vec<f32> {
        let mut shadow = vec![0.; heights.len()];
        let w = self.width;
        let mut horizon = vec![f32::NEG_INFINITY; self.ray_count()];
        let mut prev = vec![f32::NEG_INFINITY; w + 6];
        let mut curr = prev.clone();
        let mut incoming = vec![0.; w + 1];
        let mut result = vec![0.; w];
        let mut last = 0.0f64;
        for step in 0..self.rows {
            let row = self.row(step);
            for (i, h) in curr[3..3 + w].iter_mut().enumerate() {
                let z = if self.across { heights[i * self.rows + row] } else { heights[row * w + i] };
                *h = if z > 0. { z } else { f32::NEG_INFINITY };
            }
            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1. - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0., 1.) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let rays = &mut horizon[start..start + w + 1];
            let old = (2. + before - low) as usize;
            let cur = (2. + near - low) as usize;
            let mid = if t < 0.5 { &prev[cur..] } else { &curr[old..] };
            let prior = &prev[old..old + w + 1];
            let next = &curr[cur..cur + w + 1];
            let middle = &mid[..w + 1];
            for i in 0..=w {
                let mut h = rays[i];
                if mask.is_some() {
                    h = h.max(prior[i] + (d_prev + first));
                    if before != near {
                        h = h.max(middle[i] + (d_prev + second));
                    }
                } else {
                    h = h.max(prior[i] + d_prev + first);
                    if before != near {
                        h = h.max(middle[i] + d_prev + second);
                    }
                }
                incoming[i] = h;
                rays[i] = h.max(next[i] + d);
            }
            let edge = if self.slope > 0. { w } else { 0 };
            let ray = edge as isize - 1 - low as isize;
            if step >= ray_step_bounds(ray, self.slope, self.rows, w as isize).1 {
                incoming[edge] = f32::NEG_INFINITY;
            }
            if let Some(mask) = mask {
                for (v, &skip) in incoming.iter_mut().zip(&mask[start..]) {
                    if skip {
                        *v = f32::NEG_INFINITY;
                    }
                }
            }
            for i in 0..w {
                let z = curr[3 + i].max(0.) + d;
                let coverage = |v: f32| ((v - z - 0.05) * self.inv_k).clamp(0., 1.);
                result[i] = (coverage(incoming[i]) * frac + coverage(incoming[i + 1]) * left).min(1.);
            }
            if self.across {
                for (i, &v) in result.iter().enumerate() {
                    shadow[i * self.rows + row] = v;
                }
            } else {
                shadow[row * w..(row + 1) * w].copy_from_slice(&result);
            }
            std::mem::swap(&mut prev, &mut curr);
            last = x;
        }
        shadow
    }

    /// Row-major hybrid SIMD wavefront for scenes with elevated structures.
    /// Rays without active elevated spans stay on the 4-wide SIMD grounded horizon path;
    /// only rays carrying floating spans use compact inline interval lists, with sequential
    /// memory access to `heights`, `columns`, and `shadow`.
    fn run_intervals(&self, heights: &[f32], columns: &ShadowColumns) -> Vec<f32> {
        #[cfg(simd)]
        return fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
            self.run_intervals_simd(simd, heights, columns));
        #[cfg(not(simd))]
        self.run_intervals_scalar(heights, columns)
    }

    #[cfg(simd)]
    fn run_intervals_simd<S: fearless_simd::Simd>(
        &self,
        simd: S,
        heights: &[f32],
        columns: &ShadowColumns,
    ) -> Vec<f32> {
        use fearless_simd::{f32x4, prelude::*};
        const BIAS: f32 = 0.05;
        let w = self.width;
        let k = self.k;
        let inv_k = self.inv_k;
        let transposed_h = self.across.then(|| transpose_f32_simd(simd, heights, w, self.rows));
        let src_h = transposed_h.as_deref().unwrap_or(heights);
        let mut dst_sh = vec![0.0f32; w * self.rows];

        let n_rays = self.ray_count();
        let mut horizon = vec![f32::NEG_INFINITY; n_rays];
        let mut elev_idx = vec![0u32; n_rays];
        let mut pool: Vec<SmallSpans> = Vec::new();
        let mut free_pool: Vec<u32> = Vec::new();

        let mut prev_h = vec![f32::NEG_INFINITY; w + 6];
        let mut curr_h = prev_h.clone();
        let mut prev_c = vec![Column::default(); w + 6];
        let mut curr_c = prev_c.clone();
        let mut last = 0.0f64;

        let splat = |v| f32x4::splat(simd, v);
        let zero_v = splat(0.0);
        let one_v = splat(1.0);
        let neg_inf_v = splat(f32::NEG_INFINITY);
        let bias_v = splat(BIAS);
        let inv_k_v = splat(inv_k);

        let cast_into = |r: usize,
                         top: f32,
                         col: Column,
                         dist: f32,
                         horizon: &mut [f32],
                         elev_idx: &mut [u32],
                         pool: &mut Vec<SmallSpans>,
                         free_pool: &mut Vec<u32>| {
            if top <= 0.0 {
                return;
            }
            let e = elev_idx[r];
            if e == 0 && col.0 == 0 {
                let hi = top + dist;
                if hi > horizon[r] {
                    horizon[r] = hi;
                }
                return;
            }
            let slot = if e != 0 {
                (e - 1) as usize
            } else {
                let s = if let Some(idx) = free_pool.pop() {
                    pool[idx as usize].clear();
                    idx as usize
                } else {
                    let idx = pool.len();
                    pool.push(SmallSpans::default());
                    idx
                };
                if horizon[r] > f32::NEG_INFINITY {
                    pool[s].push(0.0, horizon[r]);
                }
                elev_idx[r] = (s + 1) as u32;
                s
            };
            columns.for_each(col, top, |lo, hi| pool[slot].push(lo + dist, hi + dist));
        };

        for step in 0..self.rows {
            let row = self.row(step);
            let h_row = &src_h[row * w..(row + 1) * w];
            let (src_ch, _) = h_row.as_chunks::<4>();
            let (dst_ch, _) = curr_h[3..3 + w].as_chunks_mut::<4>();
            for (s, d) in src_ch.iter().zip(dst_ch.iter_mut()) {
                let v = f32x4::from_slice(simd, s);
                *d = v.simd_gt(zero_v).select(v, neg_inf_v).to_array();
            }
            let tail = src_ch.len() * 4;
            for (h, &z) in curr_h[3 + tail..3 + w].iter_mut().zip(&h_row[tail..]) {
                *h = if z > 0.0 { z } else { f32::NEG_INFINITY };
            }
            if self.across {
                for (i, dst_c) in curr_c[3..3 + w].iter_mut().enumerate() {
                    *dst_c = columns.heads[i * self.rows + row];
                }
            } else {
                curr_c[3..3 + w].copy_from_slice(&columns.heads[row * w..(row + 1) * w]);
            }

            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1.0 - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0.0, 1.0) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            let d_first = d_prev + first;
            let d_second = d_prev + second;
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let old = (2.0 + before - low) as usize;
            let cur = (2.0 + near - low) as usize;
            let corner = before != near;
            let (mid_h, mid_c) =
                if t < 0.5 { (&prev_h[cur..], &prev_c[cur..]) } else { (&curr_h[old..], &curr_c[old..]) };
            let prior_h = &prev_h[old..old + w + 1];
            let prior_c = &prev_c[old..old + w + 1];
            let next_h = &curr_h[cur..cur + w + 1];
            let next_c = &curr_c[cur..cur + w + 1];
            let middle_h = &mid_h[..w + 1];
            let middle_c = &mid_c[..w + 1];
            let cutoff = d - k + BIAS;

            // Phase 2: advance rays through the subpixel transition and prune expired intervals.
            let d_first_v = splat(d_first);
            let d_second_v = splat(d_second);
            let mut i = 0usize;
            while i <= w {
                if i + 4 <= w + 1
                    && elev_idx[start + i..start + i + 4] == [0; 4]
                    && prior_c[i..i + 4] == [Column::default(); 4]
                    && (!corner || middle_c[i..i + 4] == [Column::default(); 4])
                {
                    let mut h = f32x4::from_slice(simd, &horizon[start + i..start + i + 4])
                        .max_precise(f32x4::from_slice(simd, &prior_h[i..i + 4]) + d_first_v);
                    if corner {
                        h = h.max_precise(f32x4::from_slice(simd, &middle_h[i..i + 4]) + d_second_v);
                    }
                    horizon[start + i..start + i + 4].copy_from_slice(&h.to_array());
                    i += 4;
                    continue;
                }
                let r = start + i;
                cast_into(r, prior_h[i], prior_c[i], d_first, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
                if corner {
                    cast_into(
                        r,
                        middle_h[i],
                        middle_c[i],
                        d_second,
                        &mut horizon,
                        &mut elev_idx,
                        &mut pool,
                        &mut free_pool,
                    );
                }
                let e = elev_idx[r];
                if e != 0 {
                    let slot = (e - 1) as usize;
                    pool[slot].retain_above(cutoff);
                    match pool[slot].as_slice() {
                        [] => {
                            horizon[r] = f32::NEG_INFINITY;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        &[[lo, hi]] if lo <= d => {
                            horizon[r] = hi;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        _ => {}
                    }
                }
                i += 1;
            }

            // Phase 3: evaluate coverage on pixels `0..w` before casting the current row.
            let edge = if self.slope > 0.0 { w } else { 0 };
            let edge_ray = edge as isize - 1 - low as isize;
            let skip_edge = step >= ray_step_bounds(edge_ray, self.slope, self.rows, w as isize).1;
            let saved_edge = if skip_edge {
                let r = start + edge;
                let prev = (horizon[r], elev_idx[r]);
                horizon[r] = f32::NEG_INFINITY;
                elev_idx[r] = 0;
                Some((r, prev))
            } else {
                None
            };

            let sh_row = &mut dst_sh[row * w..(row + 1) * w];
            let d_v = splat(d);
            let d_bias_v = splat(d + BIAS);
            let frac_v = splat(frac);
            let left_v = splat(left);
            let mut p = 0usize;
            while p < w {
                if p + 4 <= w && elev_idx[start + p..start + p + 5] == [0; 5] {
                    let inc0 = f32x4::from_slice(simd, &horizon[start + p..start + p + 4]);
                    let inc1 = f32x4::from_slice(simd, &horizon[start + p + 1..start + p + 5]);
                    if inc0.max_precise(inc1).simd_gt(d_bias_v).any_true() {
                        let z = f32x4::from_slice(simd, &curr_h[3 + p..7 + p]).max_precise(zero_v) + d_v;
                        let cov0 = super::simd::clamp01(simd, (inc0 - z - bias_v) * inv_k_v);
                        let cov1 = super::simd::clamp01(simd, (inc1 - z - bias_v) * inv_k_v);
                        let val = (cov0 * frac_v + cov1 * left_v).min_precise(one_v);
                        sh_row[p..p + 4].copy_from_slice(&val.to_array());
                    }
                    p += 4;
                    continue;
                }
                let z = curr_h[3 + p].max(0.0) + d;
                let ray_cov = |r: usize| -> f32 {
                    let e = elev_idx[r];
                    if e == 0 {
                        ((horizon[r] - z - BIAS) * inv_k).clamp(0.0, 1.0)
                    } else {
                        self.interval_coverage(pool[(e - 1) as usize].as_slice(), z)
                    }
                };
                sh_row[p] = (ray_cov(start + p) * frac + ray_cov(start + p + 1) * left).min(1.0);
                p += 1;
            }

            if let Some((r, (h_old, e_old))) = saved_edge {
                horizon[r] = h_old;
                elev_idx[r] = e_old;
            }

            // Phase 4: cast the current row's solid intervals at distance `d`.
            let mut i = 0usize;
            while i <= w {
                if i + 4 <= w + 1
                    && elev_idx[start + i..start + i + 4] == [0; 4]
                    && next_c[i..i + 4] == [Column::default(); 4]
                {
                    let cur_v = f32x4::from_slice(simd, &horizon[start + i..start + i + 4]);
                    let cast_v = f32x4::from_slice(simd, &next_h[i..i + 4]) + d_v;
                    horizon[start + i..start + i + 4].copy_from_slice(&cur_v.max_precise(cast_v).to_array());
                    i += 4;
                    continue;
                }
                cast_into(start + i, next_h[i], next_c[i], d, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
                i += 1;
            }

            std::mem::swap(&mut prev_h, &mut curr_h);
            std::mem::swap(&mut prev_c, &mut curr_c);
            last = x;
        }
        // Release the transposed height buffer before allocating the final shadow buffer.
        drop(transposed_h);
        if self.across { transpose_f32_simd(simd, &dst_sh, self.rows, w) } else { dst_sh }
    }

    #[cfg(not(simd))]
    fn run_intervals_scalar(&self, heights: &[f32], columns: &ShadowColumns) -> Vec<f32> {
        const BIAS: f32 = 0.05;
        let mut shadow = vec![0.0f32; heights.len()];
        let w = self.width;
        let k = self.k;
        let inv_k = self.inv_k;
        let n_rays = self.ray_count();
        let mut horizon = vec![f32::NEG_INFINITY; n_rays];
        let mut elev_idx = vec![0u32; n_rays];
        let mut pool: Vec<SmallSpans> = Vec::new();
        let mut free_pool: Vec<u32> = Vec::new();

        let mut prev_h = vec![f32::NEG_INFINITY; w + 6];
        let mut curr_h = prev_h.clone();
        let mut prev_c = vec![Column::default(); w + 6];
        let mut curr_c = prev_c.clone();
        let mut result = vec![0.0f32; w];
        let mut last = 0.0f64;

        let cast_into = |r: usize,
                         top: f32,
                         col: Column,
                         dist: f32,
                         horizon: &mut [f32],
                         elev_idx: &mut [u32],
                         pool: &mut Vec<SmallSpans>,
                         free_pool: &mut Vec<u32>| {
            if top <= 0.0 {
                return;
            }
            let e = elev_idx[r];
            if e == 0 && col.0 == 0 {
                let hi = top + dist;
                if hi > horizon[r] {
                    horizon[r] = hi;
                }
                return;
            }
            let slot = if e != 0 {
                (e - 1) as usize
            } else {
                let s = if let Some(idx) = free_pool.pop() {
                    pool[idx as usize].clear();
                    idx as usize
                } else {
                    let idx = pool.len();
                    pool.push(SmallSpans::default());
                    idx
                };
                if horizon[r] > f32::NEG_INFINITY {
                    pool[s].push(0.0, horizon[r]);
                }
                elev_idx[r] = (s + 1) as u32;
                s
            };
            columns.for_each(col, top, |lo, hi| pool[slot].push(lo + dist, hi + dist));
        };

        for step in 0..self.rows {
            let row = self.row(step);
            for i in 0..w {
                let idx = if self.across { i * self.rows + row } else { row * w + i };
                let z = heights[idx];
                curr_h[3 + i] = if z > 0.0 { z } else { f32::NEG_INFINITY };
                curr_c[3 + i] = columns.heads[idx];
            }

            let x = step as f64 * self.slope;
            let low = x.floor();
            let frac = (x - low) as f32;
            let left = 1.0 - frac;
            let d = step as f32 * self.dh_step;
            let d_prev = d - self.dh_step;
            let near = x.round();
            let before = last.round();
            let t = if near == before { 0.5 } else { ((0.5 * (before + near) - last) / (x - last)).clamp(0.0, 1.0) };
            let first = t.min(0.5) as f32 * self.dh_step;
            let second = t.max(0.5) as f32 * self.dh_step;
            let d_first = d_prev + first;
            let d_second = d_prev + second;
            let start = (self.origin() as isize - 1 - low as isize) as usize;
            let old = (2.0 + before - low) as usize;
            let cur = (2.0 + near - low) as usize;
            let corner = before != near;
            let (mid_h, mid_c) =
                if t < 0.5 { (&prev_h[cur..], &prev_c[cur..]) } else { (&curr_h[old..], &curr_c[old..]) };
            let prior_h = &prev_h[old..old + w + 1];
            let prior_c = &prev_c[old..old + w + 1];
            let next_h = &curr_h[cur..cur + w + 1];
            let next_c = &curr_c[cur..cur + w + 1];
            let middle_h = &mid_h[..w + 1];
            let middle_c = &mid_c[..w + 1];
            let cutoff = d - k + BIAS;

            for i in 0..=w {
                let r = start + i;
                cast_into(r, prior_h[i], prior_c[i], d_first, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
                if corner {
                    cast_into(
                        r,
                        middle_h[i],
                        middle_c[i],
                        d_second,
                        &mut horizon,
                        &mut elev_idx,
                        &mut pool,
                        &mut free_pool,
                    );
                }
                let e = elev_idx[r];
                if e != 0 {
                    let slot = (e - 1) as usize;
                    pool[slot].retain_above(cutoff);
                    match pool[slot].as_slice() {
                        [] => {
                            horizon[r] = f32::NEG_INFINITY;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        &[[lo, hi]] if lo <= d => {
                            horizon[r] = hi;
                            elev_idx[r] = 0;
                            free_pool.push(slot as u32);
                        }
                        _ => {}
                    }
                }
            }

            let edge = if self.slope > 0.0 { w } else { 0 };
            let edge_ray = edge as isize - 1 - low as isize;
            let skip_edge = step >= ray_step_bounds(edge_ray, self.slope, self.rows, w as isize).1;
            let saved_edge = if skip_edge {
                let r = start + edge;
                let prev = (horizon[r], elev_idx[r]);
                horizon[r] = f32::NEG_INFINITY;
                elev_idx[r] = 0;
                Some((r, prev))
            } else {
                None
            };

            for p in 0..w {
                let z = curr_h[3 + p].max(0.0) + d;
                let ray_cov = |r: usize| -> f32 {
                    let e = elev_idx[r];
                    if e == 0 {
                        ((horizon[r] - z - BIAS) * inv_k).clamp(0.0, 1.0)
                    } else {
                        self.interval_coverage(pool[(e - 1) as usize].as_slice(), z)
                    }
                };
                result[p] = (ray_cov(start + p) * frac + ray_cov(start + p + 1) * left).min(1.0);
            }

            if let Some((r, (h_old, e_old))) = saved_edge {
                horizon[r] = h_old;
                elev_idx[r] = e_old;
            }

            if self.across {
                for (i, &v) in result.iter().enumerate() {
                    shadow[i * self.rows + row] = v;
                }
            } else {
                shadow[row * w..(row + 1) * w].copy_from_slice(&result);
            }

            for i in 0..=w {
                cast_into(start + i, next_h[i], next_c[i], d, &mut horizon, &mut elev_idx, &mut pool, &mut free_pool);
            }

            std::mem::swap(&mut prev_h, &mut curr_h);
            std::mem::swap(&mut prev_c, &mut curr_c);
            last = x;
        }
        shadow
    }

    #[cfg(test)]
    fn elevated_rays(&self, columns: &ShadowColumns) -> Vec<bool> {
        let mut mask = vec![false; self.ray_count()];
        // Project just the endpoints. Each run of nonzero column
        // heads projects onto a continuous range of rays, since the minor
        // coordinate moves by at most one pixel per step.
        let stride = if self.across { self.rows } else { self.width };
        for (y, row) in columns.heads.chunks_exact(stride).enumerate() {
            let ray = |x: usize| {
                let (major, minor) = if self.across { (x, y) } else { (y, x) };
                let shift = (self.row(major) as f64 * self.slope).round() as isize;
                ((minor + self.origin()) as isize - shift) as usize
            };
            let mut x = 0;
            while x < stride {
                if x + 4 <= stride && row[x..x + 4] == [Column::default(); 4] {
                    x += 4;
                    continue;
                }
                if row[x].0 == 0 {
                    x += 1;
                    continue;
                }
                let start = ray(x);
                x += 1;
                while x < stride && row[x].0 != 0 {
                    x += 1;
                }
                let end = ray(x - 1);
                // Corner crossings may also sample the adjacent rays.
                mask[start.min(end) - 1..=start.max(end) + 1].fill(true);
            }
        }
        mask
    }

    fn columns(&self, _shapes: &[FeatureShape], elevated: bool, mixed: bool) -> Option<ShadowColumns> {
        let n = self.width * self.rows;
        // With two weights and no air gaps we need only one additional
        // height per sample. The ordinary horizon includes both classes.
        #[cfg(simd)]
        if mixed && !elevated && self.shared_steps() && self.k >= 1e-4 && _shapes.iter().all(|s| s.base == 0.) {
            let first = _shapes[0].opacity;
            if let Some(second) = _shapes.iter().map(|s| s.opacity).find(|&a| a != first)
                && _shapes.iter().all(|s| s.opacity == first || s.opacity == second)
            {
                let weights = [first.min(second), first.max(second)];
                let mut columns = ShadowColumns::new(0);
                columns.stronger = Some((weights, vec![0.; n]));
                return Some(columns);
            }
        }
        ShadowColumns::for_shadows(n, true, elevated, mixed)
    }

    fn shadows(&self, heights: &[f32], columns: Option<&ShadowColumns>) -> Vec<f32> {
        if let Some(columns) = columns {
            #[cfg(simd)]
            if let Some((alpha, stronger)) = &columns.stronger {
                return fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                    self.run_simd(simd, [heights, stronger], *alpha, None));
            }
            if columns.weighted.is_none() && self.shared_steps() && self.k >= 1e-4 {
                self.run_intervals(heights, columns)
            } else {
                let mut shadow = vec![0.; heights.len()];
                self.interval_rays(heights, columns, &mut shadow, None);
                shadow
            }
        } else if self.shared_steps() {
            self.run(heights, None)
        } else {
            let mut shadow = vec![0.; heights.len()];
            self.horizon_rays(heights, &mut shadow);
            shadow
        }
    }

    /// Per-ray DDA for grounded geometry at ambiguous crossings.
    ///
    /// Each parallel ray tracks its exact continuous minor coordinate (`minor_ex`) and checks the exact
    /// intermediate corner pixel whenever it crosses both a column and row boundary (`t_x = 0.5` vs
    /// `t_minor`), recording the exact subpixel exit distance `d_exit` along the ray. Shadow coverage is
    /// then linearly splatted across the two straddling pixels `(y_floor, y_floor + 1)` so horizontal,
    /// vertical, and arbitrary-angle shadow edges stay smooth with zero periodic sawtooth ripples.
    fn horizon_rays(&self, height_buf: &[f32], shadow: &mut [f32]) {
        let Self { across: x_major, forward: pos_dir, rows: maj_len, width: min_len, slope, dh_step, inv_k, .. } =
            *self;
        let bias = 0.05f32;
        let bw = if x_major { maj_len } else { min_len };
        let min_i = min_len as isize;
        let shift_max = (maj_len as f64 * slope.abs()).ceil() as isize + 2;
        let read_h = |maj: usize, min: isize| -> f32 {
            if min < 0 || min >= min_i {
                return 0.0;
            }
            let idx = if x_major { (min as usize) * bw + maj } else { maj * bw + (min as usize) };
            height_buf[idx].max(0.0)
        };

        for m0 in -shift_max..=(min_i + shift_max) {
            let (s_start, s_end) = ray_step_bounds(m0, slope, maj_len, min_i);
            if s_start >= s_end {
                continue;
            }
            let mut max_k = f32::NEG_INFINITY;
            let mut prev_maj = 0usize;
            let mut prev_min = 0isize;
            let mut prev_ex = 0.0f64;
            let mut prev_h = 0.0f32;
            let mut has_prev = false;

            for step in s_start..s_end {
                let maj = if pos_dir { step } else { maj_len - 1 - step };
                let min_ex = m0 as f64 + step as f64 * slope;
                let min_near = min_ex.round() as isize;
                let d = step as f32 * dh_step;

                // True 2D DDA transition from previous pixel to current pixel: check exact horizontal/
                // vertical face crossing so walls at arbitrary slopes exit at exact subpixel `d_exit`.
                if has_prev {
                    let d_prev = d - dh_step;
                    if min_near != prev_min {
                        let edge = 0.5 * (prev_min + min_near) as f64;
                        let t_min = ((edge - prev_ex) / (min_ex - prev_ex)).clamp(0.0, 1.0);
                        let (t_first, t_second, mid_h) = if t_min < 0.5 {
                            (t_min as f32, 0.5f32, read_h(prev_maj, min_near))
                        } else {
                            (0.5f32, t_min as f32, read_h(maj, prev_min))
                        };
                        if prev_h > 0.0 {
                            max_k = max_k.max(prev_h + d_prev + t_first * dh_step);
                        }
                        if mid_h > 0.0 {
                            max_k = max_k.max(mid_h + d_prev + t_second * dh_step);
                        }
                    } else if prev_h > 0.0 {
                        max_k = max_k.max(prev_h + d_prev + 0.5 * dh_step);
                    }
                }

                // No receiver is below ground. Even the lowest one cannot
                // be shadowed once the horizon has dropped to its height.
                if max_k - d > bias {
                    // Linearly splat shadow coverage across the two pixels straddling `min_ex` so
                    // consecutive rays blend smoothly without a periodic sawtooth jump.
                    let m_lo = min_ex.floor() as isize;
                    let frac = (min_ex - m_lo as f64) as f32;
                    let w_lo = 1.0 - frac;
                    let w_hi = frac;

                    for &(m_pix, weight) in &[(m_lo, w_lo), (m_lo + 1, w_hi)] {
                        if weight <= 0.0 || m_pix < 0 || m_pix >= min_i {
                            continue;
                        }
                        let h = read_h(maj, m_pix);
                        let cur_k = h + d;
                        let excess = max_k - cur_k;
                        if excess > bias {
                            let cov = ((excess - bias) * inv_k).min(1.0);
                            let idx = if x_major { (m_pix as usize) * bw + maj } else { maj * bw + (m_pix as usize) };
                            shadow[idx] += cov * weight;
                        }
                    }
                }
                let cur_h = read_h(maj, min_near);
                if cur_h > 0.0 {
                    max_k = max_k.max(cur_h + d);
                }
                prev_maj = maj;
                prev_min = min_near;
                prev_ex = min_ex;
                prev_h = cur_h;
                has_prev = true;
            }
        }
        for s in shadow {
            if *s > 1.0 {
                *s = 1.0;
            }
        }
    }

    #[inline]
    fn interval_coverage(&self, spans: &[[f32; 2]], z: f32) -> f32 {
        // The minimum and maximum commute with the nonnegative scale.
        // Most rays meet only one building or one building and a deck.
        let depth = |&[lo, hi]: &[f32; 2]| (hi - z - 0.05).min(z - lo + self.k);
        let best = match spans {
            [] => return 0.,
            [one] => depth(one),
            [one, two] => depth(one).max(depth(two)),
            _ => spans.iter().map(depth).fold(0., f32::max),
        };
        (best * self.inv_k).clamp(0., 1.)
    }

    #[inline]
    fn weighted_coverage(&self, spans: &[ShadowSpan], z: f32) -> f32 {
        spans.iter().map(|span| span.coverage(z, self.k, self.inv_k)).fold(0., f32::max)
    }

    #[inline]
    fn interval_pair(&self, spans: &[ShadowSpan], a: f32, b: f32) -> [f32; 2] {
        if a == b {
            return [self.weighted_coverage(spans, a); 2];
        }
        // Two receivers times two intervals fill one vector. The two
        // intervals can be separated by air, so evaluate them independently.
        #[cfg(simd)]
        if let &[first, second] = spans {
            return fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                use fearless_simd::{f32x4, prelude::*};
                let pairs = |x, y| f32x4::from_slice(simd, &[x, x, y, y]);
                let z = f32x4::from_slice(simd, &[a, b, a, b]);
                let top = pairs(first.hi, second.hi) - z - f32x4::splat(simd, 0.05);
                let bottom = z - pairs(first.lo, second.lo) + f32x4::splat(simd, self.k);
                let c = top.min_precise(bottom) * f32x4::splat(simd, self.inv_k);
                let [l0, r0, l1, r1] = (super::simd::clamp01(simd, c) * pairs(first.alpha, second.alpha)).to_array();
                [l0.max(l1), r0.max(r1)]
            });
        }
        [self.weighted_coverage(spans, a), self.weighted_coverage(spans, b)]
    }

    /// Sweep disjoint intervals for floating structures that let light through underneath.
    fn interval_rays(&self, height_buf: &[f32], columns: &ShadowColumns, shadow: &mut [f32], mask: Option<&[bool]>) {
        let k = self.k;
        let Self { across: x_major, forward: pos_dir, rows: maj_len, width: min_len, slope, dh_step, .. } = *self;
        let bias = 0.05f32;
        let bw = if x_major { maj_len } else { min_len };
        let min_i = min_len as isize;
        let shift_max = (maj_len as f64 * slope.abs()).ceil() as isize + 2;
        let mut spans: Vec<ShadowSpan> = Vec::with_capacity(8);

        // Keep the sampled column for both the center and exit of each pixel.
        let pixel = |maj: usize, min: isize| {
            if min < 0 || min >= min_i {
                return (0.0, Column::default());
            }
            let idx = if x_major { (min as usize) * bw + maj } else { maj * bw + (min as usize) };
            (height_buf[idx], columns.heads[idx])
        };

        let cast = |spans: &mut Vec<ShadowSpan>, (top, column): (f32, Column), d: f32| {
            if top <= 0. {
                return;
            }
            let mut add = |mut span: ShadowSpan| {
                span.lo += d;
                span.hi += d;
                // Only merge equal weights. Otherwise a short dark building
                // could cast its shadow as far as a taller pale one.
                for old in spans.iter_mut() {
                    if span.alpha == old.alpha && span.lo <= old.hi + 0.05 && span.hi >= old.lo - 0.05 {
                        old.lo = old.lo.min(span.lo);
                        old.hi = old.hi.max(span.hi);
                        return;
                    }
                }
                spans.push(span);
            };
            if let Some(casters) = &columns.weighted {
                casters.visit(column, add);
            } else {
                columns.for_each(column, top, |lo, hi| add(ShadowSpan { lo, hi, alpha: 1. }));
            }
        };

        for m0 in -shift_max..=(min_i + shift_max) {
            if mask.is_some_and(|m| !m[(m0 + self.origin() as isize) as usize]) {
                continue;
            }
            let (s_start, s_end) = ray_step_bounds(m0, slope, maj_len, min_i);
            if s_start >= s_end {
                continue;
            }
            spans.clear();
            let mut prev_maj = 0usize;
            let mut prev_min = 0isize;
            let mut prev_ex = 0.0f64;
            let mut prev_pixel = (0.0, Column::default());
            let mut has_prev = false;

            for step in s_start..s_end {
                let maj = if pos_dir { step } else { maj_len - 1 - step };
                let min_ex = m0 as f64 + step as f64 * slope;
                let min_near = min_ex.round() as isize;
                let d = step as f32 * dh_step;

                // 2D DDA transition: record exact subpixel exit span of `prev` and intermediate corner pixel.
                if has_prev {
                    let d_prev = d - dh_step;
                    if min_near != prev_min {
                        let edge = 0.5 * (prev_min + min_near) as f64;
                        let t_min = ((edge - prev_ex) / (min_ex - prev_ex)).clamp(0.0, 1.0);
                        let (t_first, t_second, mid_pixel) = if t_min < 0.5 {
                            (t_min as f32, 0.5f32, pixel(prev_maj, min_near))
                        } else {
                            (0.5f32, t_min as f32, pixel(maj, prev_min))
                        };
                        cast(&mut spans, prev_pixel, d_prev + t_first * dh_step);
                        cast(&mut spans, mid_pixel, d_prev + t_second * dh_step);
                    } else {
                        cast(&mut spans, prev_pixel, d_prev + 0.5 * dh_step);
                    }
                }

                if !spans.is_empty() {
                    // Preserve insertion order when removing expired intervals.
                    spans.retain(|span| span.hi > d - k + bias);

                    let m_lo = min_ex.floor() as isize;
                    let frac = (min_ex - m_lo as f64) as f32;
                    let index = |minor: isize| {
                        if x_major { minor as usize * bw + maj } else { maj * bw + minor as usize }
                    };
                    if m_lo >= 0 && m_lo + 1 < min_i && frac > 0. && frac < 1. {
                        let i = index(m_lo);
                        let j = index(m_lo + 1);
                        let a = height_buf[i].max(0.) + d;
                        let b = height_buf[j].max(0.) + d;
                        let [left, right] = self.interval_pair(&spans, a, b);
                        shadow[i] += left * (1. - frac);
                        shadow[j] += right * frac;
                    } else {
                        for (m, weight) in [(m_lo, 1. - frac), (m_lo + 1, frac)] {
                            if weight > 0. && m >= 0 && m < min_i {
                                let i = index(m);
                                shadow[i] += self.weighted_coverage(&spans, height_buf[i].max(0.) + d) * weight;
                            }
                        }
                    }
                }

                prev_pixel = pixel(maj, min_near);
                cast(&mut spans, prev_pixel, d);
                prev_maj = maj;
                prev_min = min_near;
                prev_ex = min_ex;
                has_prev = true;
            }
        }
        for s in shadow {
            if *s > 1.0 {
                *s = 1.0;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ShadowSpan {
    lo: f32,
    hi: f32,
    alpha: f32,
}

impl ShadowSpan {
    fn coverage(self, z: f32, drop: f32, scale: f32) -> f32 {
        let depth = (self.hi - z - 0.05).min(z - self.lo + drop);
        (depth * scale).clamp(0., 1.) * self.alpha
    }
}

/// Mixed-opacity columns use one-based links in place of the opaque gap encoding.
/// A cell may contain both a building and an elevated deck.
#[derive(Default)]
struct Casters(Vec<(ShadowSpan, Column)>);

impl Casters {
    fn visit(&self, mut head: Column, mut f: impl FnMut(ShadowSpan)) {
        while head.0 != 0 {
            let (span, next) = self.0[head.0 as usize - 1];
            f(span);
            head = next;
        }
    }
}

/// The top of each column is the visible roof. Store the other end in one word:
/// a nonnegative f32 base, or an index into the gap pool tagged with the sign bit.
/// Each air gap costs 12 bytes. Single solids need no pool entry.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Column(u32);

impl Column {
    const GAP: u32 = 1 << 31;

    fn base(z: f32) -> Self {
        Self(z.abs().to_bits())
    }

    fn gap(self) -> Option<usize> {
        (self.0 & Self::GAP != 0).then_some((self.0 & !Self::GAP) as usize)
    }
}

#[derive(Clone, Copy)]
struct Gap {
    upper_base: f32,
    lower_top: f32,
    below: Column,
}

struct ShadowColumns {
    #[cfg(simd)]
    stronger: Option<([f32; 2], Vec<f32>)>,
    weighted: Option<Casters>,
    heads: Vec<Column>,
    gaps: Vec<Gap>,
    free: Column,
}

impl ShadowColumns {
    fn new(n: usize) -> Self {
        Self {
            #[cfg(simd)]
            stronger: None,
            weighted: None,
            heads: vec![Column::default(); n],
            gaps: Vec::new(),
            free: Column::default(),
        }
    }

    fn for_shadows(n: usize, casts: bool, elevated: bool, mixed: bool) -> Option<Self> {
        if !casts || (!elevated && !mixed) {
            return None;
        }
        let mut columns = Self::new(n);
        if mixed {
            columns.weighted = Some(Casters::default());
        }
        Some(columns)
    }

    fn caster(&mut self, idx: usize, top: f32, shape: &FeatureShape, hi: f32) {
        #[cfg(simd)]
        if let Some(([_, high], heights)) = &mut self.stronger {
            if shape.opacity == *high {
                heights[idx] = heights[idx].max(hi);
            }
            return;
        }
        if let Some(casters) = &mut self.weighted {
            if hi > 0. {
                let span = ShadowSpan { lo: shape.base, hi, alpha: shape.opacity };
                casters.0.push((span, self.heads[idx]));
                self.heads[idx] = Column(casters.0.len() as u32);
            }
        } else {
            self.insert(idx, top, shape.base, hi);
        }
    }

    fn gap(&mut self, upper_base: f32, lower_top: f32, below: Column) -> Column {
        let gap = Gap { upper_base, lower_top, below };
        let idx = if let Some(idx) = self.free.gap() {
            self.free = self.gaps[idx].below;
            self.gaps[idx] = gap;
            idx
        } else {
            let idx = self.gaps.len();
            assert!(idx < Column::GAP as usize);
            self.gaps.push(gap);
            idx
        };
        Column(Column::GAP | idx as u32)
    }

    /// Union [lo, hi] with the occupied heights by subtracting it from the air gaps.
    fn insert(&mut self, idx: usize, top: f32, lo: f32, hi: f32) {
        if top <= 0.0 {
            self.heads[idx] = Column::base(lo);
            return;
        }
        if hi <= 0.0 {
            return;
        }
        let mut column = self.heads[idx];
        if lo > top {
            self.heads[idx] = self.gap(lo, top, column);
            return;
        }

        let mut parent: Option<usize> = None;
        let replacement = loop {
            let Some(i) = column.gap() else {
                let base = f32::from_bits(column.0);
                break if hi < base { self.gap(base, hi, Column::base(lo)) } else { Column::base(base.min(lo)) };
            };
            let gap = self.gaps[i];
            if lo >= gap.upper_base {
                break column;
            }
            if hi < gap.upper_base {
                if lo > gap.lower_top {
                    // A new deck entirely inside the gap leaves air on both sides.
                    self.gaps[i].upper_base = lo;
                    break self.gap(gap.upper_base, hi, column);
                }
                self.gaps[i].lower_top = gap.lower_top.max(hi);
                parent = Some(i);
            } else if lo > gap.lower_top {
                self.gaps[i].upper_base = lo;
                break column;
            } else {
                // The solid fills this gap completely. Reuse the slot on the next split.
                self.gaps[i].below = self.free;
                self.free = column;
            }
            column = gap.below;
        };
        if let Some(prev) = parent {
            self.gaps[prev].below = replacement;
        } else {
            self.heads[idx] = replacement;
        }
    }

    #[inline]
    fn for_each(&self, mut column: Column, mut top: f32, mut visit: impl FnMut(f32, f32)) {
        while let Some(i) = column.gap() {
            let gap = self.gaps[i];
            visit(gap.upper_base, top);
            top = gap.lower_top;
            column = gap.below;
        }
        visit(f32::from_bits(column.0), top);
    }
}

#[cfg(simd)]
#[inline(never)]
fn transpose_f32_simd_into<S: fearless_simd::Simd>(simd: S, src: &[f32], rows: usize, cols: usize, dst: &mut [f32]) {
    use fearless_simd::{f32x4, prelude::*, u64x2};
    let mut y = 0;
    while y + 4 <= rows {
        let mut x = 0;
        while x + 4 <= cols {
            let r0 = f32x4::from_slice(simd, &src[y * cols + x..y * cols + x + 4]);
            let r1 = f32x4::from_slice(simd, &src[(y + 1) * cols + x..(y + 1) * cols + x + 4]);
            let r2 = f32x4::from_slice(simd, &src[(y + 2) * cols + x..(y + 2) * cols + x + 4]);
            let r3 = f32x4::from_slice(simd, &src[(y + 3) * cols + x..(y + 3) * cols + x + 4]);
            let p0 = u64x2::from_bytes(r0.zip_low(r1).to_bytes());
            let p1 = u64x2::from_bytes(r0.zip_high(r1).to_bytes());
            let p2 = u64x2::from_bytes(r2.zip_low(r3).to_bytes());
            let p3 = u64x2::from_bytes(r2.zip_high(r3).to_bytes());
            dst[x * rows + y..x * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p0.zip_low(p2).to_bytes()).to_array());
            dst[(x + 1) * rows + y..(x + 1) * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p0.zip_high(p2).to_bytes()).to_array());
            dst[(x + 2) * rows + y..(x + 2) * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p1.zip_low(p3).to_bytes()).to_array());
            dst[(x + 3) * rows + y..(x + 3) * rows + y + 4]
                .copy_from_slice(&f32x4::from_bytes(p1.zip_high(p3).to_bytes()).to_array());
            x += 4;
        }
        for yy in y..y + 4 {
            for xx in x..cols {
                dst[xx * rows + yy] = src[yy * cols + xx];
            }
        }
        y += 4;
    }
    for yy in y..rows {
        for xx in 0..cols {
            dst[xx * rows + yy] = src[yy * cols + xx];
        }
    }
}

#[cfg(simd)]
fn transpose_f32_simd<S: fearless_simd::Simd>(simd: S, src: &[f32], rows: usize, cols: usize) -> Vec<f32> {
    let mut dst = vec![0.0f32; rows * cols];
    transpose_f32_simd_into(simd, src, rows, cols, &mut dst);
    dst
}

#[inline]
fn ray_step_bounds(start: isize, slope: f64, steps: usize, limit: isize) -> (usize, usize) {
    if slope.abs() < 1e-9 {
        return if start >= 0 && start < limit { (0, steps) } else { (0, 0) };
    }
    let a = (-0.5 - start as f64) / slope;
    let b = (limit as f64 - 0.5 - start as f64) / slope;
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let s0 = (lo.floor() - 1.0).clamp(0.0, steps as f64) as usize;
    let s1 = (hi.ceil() + 2.0).clamp(0.0, steps as f64) as usize;
    (s0, s1)
}

/// A depth-aware 3x3 tent. A ground pixel never borrows a roof's shadow,
/// and roofs only share shadows within a two metre height difference.
fn smooth_shadows_depth_aware(
    mut raw: Vec<f32>,
    height_buf: &[f32],
    bw: usize,
    bh: usize,
    bounds: [usize; 4],
) -> Vec<f32> {
    if bw < 3 || bh < 3 {
        return raw;
    }
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
        smooth_rows(simd, &mut raw, height_buf, bw, bh, bounds));
    #[cfg(not(simd))]
    smooth_rows_scalar(&mut raw, height_buf, bw, bh, bounds);
    raw
}

#[cfg(simd)]
fn smooth_rows<S: fearless_simd::Simd>(
    simd: S,
    raw: &mut [f32],
    height_buf: &[f32],
    bw: usize,
    bh: usize,
    [x0, y0, x1, y1]: [usize; 4],
) {
    // Delay writeback by one row so all nine taps see unfiltered shadows.
    let mut pending = vec![0.0; x1 - x0];
    let mut next = vec![0.0; x1 - x0];
    for y in y0..y1 {
        let row = y * bw;
        let mut x = x0;
        while x < x1 {
            if x > 0 && y > 0 && y + 1 < bh && x + 4 <= x1.min(bw - 1) {
                let count = (x1.min(bw - 1) - x) / 4 * 4;
                let start = row - bw + x - 1;
                let dst = &mut next[x - x0..x - x0 + count];
                smooth4(simd, &raw[start..], &height_buf[start..], bw, dst);
                x += count;
                continue;
            }
            next[x - x0] = smooth_scalar_pixel(raw, height_buf, bw, bh, x, y);
            x += 1;
        }
        if y > y0 {
            raw[row - bw + x0..row - bw + x1].copy_from_slice(&pending);
        }
        std::mem::swap(&mut pending, &mut next);
    }
    let last = (y1 - 1) * bw;
    raw[last + x0..last + x1].copy_from_slice(&pending);
}

#[cfg(not(simd))]
fn smooth_rows_scalar(raw: &mut [f32], height_buf: &[f32], bw: usize, bh: usize, [x0, y0, x1, y1]: [usize; 4]) {
    let mut pending = vec![0.0; x1 - x0];
    let mut next = vec![0.0; x1 - x0];
    for y in y0..y1 {
        let row = y * bw;
        for x in x0..x1 {
            next[x - x0] = smooth_scalar_pixel(raw, height_buf, bw, bh, x, y);
        }
        if y > y0 {
            raw[row - bw + x0..row - bw + x1].copy_from_slice(&pending);
        }
        std::mem::swap(&mut pending, &mut next);
    }
    let last = (y1 - 1) * bw;
    raw[last + x0..last + x1].copy_from_slice(&pending);
}

#[inline]
fn smooth_scalar_pixel(raw: &[f32], height_buf: &[f32], bw: usize, bh: usize, x: usize, y: usize) -> f32 {
    let i = y * bw + x;
    let h = height_buf[i];
    let mut sum = 0.0;
    let mut acc = 0.0;
    let mut weights = 0.0;
    for ny in y.saturating_sub(1)..=(y + 1).min(bh - 1) {
        for nx in x.saturating_sub(1)..=(x + 1).min(bw - 1) {
            let j = ny * bw + nx;
            sum += raw[j];
            let other = height_buf[j];
            if (h < 0.0) == (other < 0.0) && (h - other).abs() <= 2.0 {
                let weight = if nx == x { 2.0 } else { 1.0 } * if ny == y { 2.0 } else { 1.0 };
                acc += raw[j] * weight;
                weights += weight;
            }
        }
    }
    if sum == 9.0 { 1.0 } else { acc / weights }
}

#[cfg(simd)]
#[inline(always)]
fn smooth4<S: fearless_simd::Simd>(simd: S, raw: &[f32], height: &[f32], w: usize, out: &mut [f32]) {
    use fearless_simd::{f32x4, prelude::*};
    let splat = |v| f32x4::splat(simd, v);
    let zero = splat(0.0);
    for (i, dst) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = i * 4;
        let taps = |src: &[f32]| {
            let row = |pos| {
                let r = &src[pos..pos + 6];
                [0, 1, 2].map(|j| f32x4::from_slice(simd, &r[j..j + 4]))
            };
            [row(x), row(x + w), row(x + 2 * w)]
        };
        // Preserve scalar addition order, including the fully shadowed shortcut.
        let [[a, b, c], [d, e, f], [g, h, i]] = taps(raw);
        let total = a + b + c + d + e + f + g + h + i;
        if total.simd_eq(zero).all_true() {
            *dst = [0.; 4];
            continue;
        }
        let full = total.simd_eq(splat(9.0));
        if full.all_true() {
            *dst = [1.; 4];
            continue;
        }
        let [[aa, bb, cc], [dd, center, ff], [gg, hh, ii]] = taps(height);
        let ground = center.simd_lt(zero);
        let same = |h: f32x4<S>, w| {
            let keep = !(ground ^ h.simd_lt(zero)) & (h - center).abs().simd_le(splat(2.0));
            keep.select(splat(w), zero)
        };
        let (wa, wb, wc, wd) = (same(aa, 1.), same(bb, 2.), same(cc, 1.), same(dd, 2.));
        let (wf, wg, wh, wi) = (same(ff, 2.), same(gg, 1.), same(hh, 2.), same(ii, 1.));
        let weights = wa + wb + wc + wd + splat(4.) + wf + wg + wh + wi;
        let acc = a * wa + b * wb + c * wc + d * wd + e * splat(4.) + f * wf + g * wg + h * wh + i * wi;
        *dst = full.select(splat(1.0), acc / weights).to_array();
    }
}

#[cfg(test)]
mod tests {
    use super::{RadialFootprint, RoofFrame, RoofShape, perspective, uses_radial_wedges};
    use crate::{Renderer, View};
    use crate::{projection::test_crs, reproject::ProjectedView};
    use serde_json::json;

    #[test]
    fn projected_elevated_runs_match_per_column_masks() {
        use super::{ShadowColumns, ShadowSweep};
        for (w, h) in [(1, 9), (4, 7), (19, 13), (32, 17)] {
            let mut columns = ShadowColumns::new(w * h);
            for i in 0..w * h {
                if (i + 3 * (i / w)) % 17 < 9 || i % w == w - 1 {
                    columns.insert(i, -1., 4., 9.);
                    if i % 3 == 0 {
                        columns.insert(i, 9., 12., 15.);
                    }
                }
            }
            for slope in [0., 0.173, -0.5, 0.87, -1.] {
                for dir in [[1., slope], [-1., slope], [slope, 1.], [slope, -1.]] {
                    let sweep = ShadowSweep::new(w, h, dir, 1.25);
                    let mut expected = vec![false; sweep.ray_count()];
                    for (i, col) in columns.heads.iter().enumerate() {
                        if col.0 != 0 {
                            let (x, y) = (i % w, i / w);
                            let (a, b) = if sweep.across { (x, y) } else { (y, x) };
                            let offset = (sweep.row(a) as f64 * sweep.slope).round() as isize;
                            let j = ((b + sweep.origin()) as isize - offset) as usize;
                            expected[j - 1..=j + 1].fill(true);
                        }
                    }
                    assert_eq!(sweep.elevated_rays(&columns), expected, "{w}x{h} {dir:?}");
                }
            }
        }
    }

    #[test]
    fn interval_pairs_match_individual_receivers_including_air_gaps() {
        let spans = [[0., 3.], [6., 9.], [10., 11.]];
        for k in [1e-5, 0.25, 1., 1.37, 4.] {
            let sweep = super::ShadowSweep::new(23, 41, [0.7, 1.], k);
            for n in 0..=spans.len() {
                let weighted =
                    spans.map(|[lo, hi]| super::ShadowSpan { lo, hi, alpha: if lo == 0. { 0.3 } else { 0.8 } });
                let active = &spans[..n];
                let reference = |z: f32| {
                    let mut cov = 0.0f32;
                    for &[lo, hi] in active {
                        let from_top = (hi - z - 0.05) * sweep.inv_k;
                        let from_bottom = (z - lo + k) * sweep.inv_k;
                        cov = cov.max(from_top.min(from_bottom).clamp(0., 1.) * if lo == 0. { 0.3 } else { 0.8 });
                    }
                    cov
                };
                let samples = [0., 2.8, 2.95, 3., 4., 6. - k, 6. - 0.3 * k, 6., 8.95, 9., 10., 12.];
                for a in samples {
                    for b in samples {
                        let expected = [reference(a), reference(b)];
                        assert_eq!(sweep.interval_pair(&weighted[..n], a, b), expected, "n={n}, k={k}, a={a}, b={b}");
                    }
                }
            }
        }
    }

    #[cfg(simd)]
    #[test]
    fn two_grounded_opacities_match_weighted_rays_in_both_axes() {
        use super::{FeatureShape, RoofFrame, ShadowColumns, ShadowSweep};
        let (w, h) = (41, 29);
        let shapes = [0.8, 0.25].map(|opacity| FeatureShape {
            faces: 0..0,
            bbox: [0.; 4],
            height: 20.,
            base: 0.,
            opacity,
            color: [0; 3],
            eaves: 20.,
            roof_shape: RoofShape::Flat,
            frame: RoofFrame::default(),
            radial: None,
        });
        for slope in [0., 0.039, -0.121, 0.73, -0.93, 1.] {
            for dir in [[1., slope], [-1., slope], [slope, 1.], [slope, -1.]] {
                let sweep = ShadowSweep::new(w, h, dir, 1.25);
                let mut fast = sweep.columns(&shapes, false, true).unwrap();
                assert!(fast.stronger.is_some());
                let mut reference = ShadowColumns::for_shadows(w * h, true, false, true).unwrap();
                let mut heights = vec![-1f32; w * h];
                for (i, z) in heights.iter_mut().enumerate() {
                    for (j, shape) in shapes.iter().enumerate() {
                        let hi = ((17 * i + i / w + 7 * j) % 31) as f32 - 12.;
                        if hi > 0. {
                            fast.caster(i, *z, shape, hi);
                            reference.caster(i, *z, shape, hi);
                            *z = z.max(hi);
                        }
                    }
                }
                let actual = sweep.shadows(&heights, Some(&fast));
                let expected = sweep.shadows(&heights, Some(&reference));
                for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
                    assert!((a - b).abs() < 1e-5, "{dir:?} pixel {i}: {a} vs {b}");
                }
            }
        }
    }

    #[test]
    fn batched_shadows_match_individual_rays_in_both_axes_and_at_edges() {
        use super::{ShadowColumns, ShadowSweep};
        let (w, h) = (41, 29);
        let mut heights: Vec<_> = (0..w * h)
            .map(|i| match (i * 17 + i / w) % 13 {
                0..=4 => -1.,
                5..=8 => 2.5,
                _ => 17.,
            })
            .collect();
        let mut columns = ShadowColumns::new(w * h);
        let bridge = 13 * w + 19;
        columns.insert(bridge, 0., 4., 12.);
        columns.insert(bridge, 12., 17., 20.);
        heights[bridge] = 20.;
        for slope in [0., 1e-11, 0.039, -0.121, 0.2, -0.5, 0.73, -0.93, 1.] {
            for dir in [[1., slope], [-1., slope], [slope, 1.], [slope, -1.]] {
                let sweep = ShadowSweep::new(w, h, dir, 1.25);
                assert_eq!(sweep.shared_steps(), slope != 1e-11 && slope != 0.2 && slope != -0.5);
                let mut expected = vec![0.; w * h];
                sweep.horizon_rays(&heights, &mut expected);
                assert_eq!(sweep.shadows(&heights, None), expected, "ground {dir:?}");
                expected.fill(0.);
                sweep.interval_rays(&heights, &columns, &mut expected, None);
                assert_eq!(sweep.shadows(&heights, Some(&columns)), expected, "bridge {dir:?}");
            }
        }
    }

    #[cfg(simd)]
    #[test]
    fn ground_groups_match_scalar_lighting_with_optional_buffers() {
        let light = super::LightParams {
            dir: [0., 0., 1.],
            shadow_xy: [1., 0.],
            azimuth_deg: 0.0,
            tan_polar: 1.,
            color: [1.; 3],
            intensity: 1.,
            shadow_intensity: 0.75,
            explicit_ambient: None,
            ground_amb_share: [0., 0.5, 0.8],
            ground_dir_share: [1., 0.5, 0.2],
            #[cfg(simd)]
            ground_gray: false,
            #[cfg(simd)]
            white_light: true,
        };
        for shadows in [None, Some([0., 0.5, 1., 0.3])] {
            for ao in [None, Some([1., 0.25, 0., 0.8])] {
                let mut pixels = [[41, 13, 21, 64], [255, 222, 5, 255], [0; 4], [17, 60, 125, 125]];
                let expected: [[u8; 4]; 4] = std::array::from_fn(|i| {
                    let mut pixel = pixels[i];
                    let factor = light.ground_factor(shadows.map_or(0., |s| s[i]), ao.map_or(1., |a| a[i]));
                    for c in 0..3 {
                        pixel[c] = ((f32::from(pixel[c]) * factor[c]).round() as u8).min(pixel[3]);
                    }
                    pixel
                });
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                    super::shade_ground4(simd, &light, &mut pixels, shadows.as_ref().map(|v| &v[..]), ao.as_ref().map(|v| &v[..])));
                assert_eq!(pixels, expected);
            }
        }
    }

    #[test]
    fn ao_reuses_uniform_storage_and_saturates_far_candidates() {
        // Two overlapping 16-pixel groups. Beyond the wall, a candidate
        // with dy² + dx² > 255 must never wrap to a nearby wall.
        let (w, h) = (31, 32);
        for radius in [15., 15.01, 25.] {
            let mut emitters = vec![0.; w * h];
            emitters[..w * 3].fill(0.75);
            let storage = emitters.as_ptr();
            let mut strengths = super::AoStrengths::default();
            strengths.include(0.75);
            let light = super::compute_ground_ao(emitters, w, h, radius, strengths);
            assert_eq!(light.as_ptr(), storage);
            for (y, row) in light.chunks_exact(w).enumerate() {
                let dy = y.saturating_sub(2) as f32;
                let a = (1. - dy * (1. / radius)).clamp(0., 1.);
                let expected = 1. - 0.75 * a * a.sqrt();
                assert!(row.iter().all(|&v| v == expected), "radius={radius}, y={y}");
            }
        }
    }

    #[test]
    fn offscreen_ao_emitters_leave_visible_strengths_unchanged() {
        let (w, h) = (137, 31);
        for weaker in [0.7, 0.69995, 0.25] {
            let mut emitters = vec![0.; w * h];
            emitters[..300].fill(0.7);
            emitters[2_048..2_350].fill(weaker);
            for radius in [1., 6., 15.5, 25.] {
                let draw = |extra| {
                    let mut bounds = super::AoStrengths::default();
                    for s in [0., extra, weaker, 0.7, 0.] {
                        bounds.include(s);
                    }
                    super::compute_ground_ao(emitters.clone(), w, h, radius, bounds)
                };
                assert!(draw(0.) == draw(0.95), "weaker={weaker} radius={radius}");
            }
        }
    }

    #[test]
    fn sparse_walls_survive_skips_over_ground_and_strong_emitters() {
        // The last wall can be in any SIMD lane, or the scalar tail. With
        // no strong walls the same scan handles sparse input by itself.
        for strong in [0., 0.75] {
            for x in 17..35 {
                let mut emitters = vec![0.; 35];
                for i in (0..12).step_by(2) {
                    emitters[i] = strong;
                }
                emitters[x] = 0.25;
                let mut bounds = super::AoStrengths::default();
                bounds.include(strong);
                bounds.include(0.25);
                let light = super::compute_ground_ao(emitters, 35, 1, 3., bounds);
                assert_eq!(light[x], 0.75);
                assert!(light[x - 1] < 1.);
                assert_eq!(light[x - 3], 1.);
            }
        }
    }

    #[test]
    fn ao_segments_and_wide_distance_transform_match_point_emitters() {
        for (w, h) in [(1, 7), (13, 9), (19, 5), (20, 5), (29, 4), (264, 2)] {
            for mixed in [false, true] {
                let mut strengths = vec![0.0; w * h];
                for (i, s) in strengths.iter_mut().enumerate() {
                    *s = match (i * 17 + i / w) % 23 {
                        0..=4 if mixed => 0.24,
                        5..=15 => 0.77,
                        _ => 0.0,
                    };
                }
                for r in [0.5f32, 1., 1.5, 2., 5., 7.05, 8.25, 14.99, 15., 15.01, 23.99, 24., 24.01, 260.] {
                    let mut bounds = super::AoStrengths::default();
                    for &s in &strengths {
                        bounds.include(s);
                    }
                    let actual = super::compute_ground_ao(strengths.clone(), w, h, r, bounds);
                    let inv = 1.0 / r;
                    for (p, &value) in actual.iter().enumerate() {
                        let mut expected = 1.0f32;
                        for (q, &s) in strengths.iter().enumerate() {
                            let dx = (p % w).abs_diff(q % w);
                            let dy = (p / w).abs_diff(q / w);
                            let d2 = (dx * dx + dy * dy) as f32;
                            if d2 < r * r {
                                let a = (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0);
                                expected = expected.min(1.0 - s * a * a.sqrt());
                            }
                        }
                        assert_eq!(value, expected, "{w}x{h} r={r} mixed={mixed} pixel={p}");
                    }
                }
            }
        }
    }

    #[test]
    fn shadow_filter_matches_unmodified_neighbors_across_clips_and_lane_tails() {
        for w in 3..24 {
            let h = 9;
            let n = w * h;
            let heights: Vec<_> = (0..n).map(|i| [-1., -1., 0., 1., 3., 8., -1.][i % 7]).collect();
            let raw: Vec<_> = (0..n)
                .map(|i| match i / w {
                    0..=2 => 1.0,
                    6.. => 0.0,
                    _ => ((i * 13) % 17) as f32 / 17.,
                })
                .collect();
            for [x0, y0, x1, y1] in [[0, 0, w, h], [1, 1, w - 1, h - 1], [w / 3, 0, w, 5]] {
                let result = super::smooth_shadows_depth_aware(raw.clone(), &heights, w, h, [x0, y0, x1, y1]);
                for (p, &actual) in result.iter().enumerate() {
                    let (x, y) = (p % w, p / w);
                    if !(x0..x1).contains(&x) || !(y0..y1).contains(&y) {
                        assert_eq!(actual, raw[p]);
                        continue;
                    }
                    let mut weight = 0.;
                    let mut sum = 0.;
                    for (q, &v) in raw.iter().enumerate() {
                        let (dx, dy) = (x.abs_diff(q % w), y.abs_diff(q / w));
                        let (a, b): (f32, f32) = (heights[p], heights[q]);
                        if dx <= 1 && dy <= 1 && ((a < 0. && b < 0.) || (a >= 0. && b >= 0. && (a - b).abs() <= 2.)) {
                            let k = ((2 - dx) * (2 - dy)) as f32;
                            weight += k;
                            sum += k * v;
                        }
                    }
                    assert_eq!(actual, sum / weight, "width={w} x={x} y={y}");
                }
            }
        }
    }

    #[test]
    fn joined_roofs_match_triangles_across_clips_and_elevated_columns() {
        use super::{FeatureShape, RoofFace, RoofFrame, RoofShape, RoofWindow, ShadowColumns};
        let shapes = [12., 8.].map(|height| FeatureShape {
            opacity: 1.,
            faces: 0..1,
            bbox: [-2., -1., 18., 7.],
            height,
            base: 0.,
            eaves: height,
            color: [0; 3],
            roof_shape: RoofShape::Flat,
            frame: RoofFrame::default(),
            radial: None,
        });
        let draw = |faces: &[RoofFace]| {
            let mut heights = [-1.; 19 * 7];
            let mut ids = [0; 19 * 7];
            let mut coverage = [0; 19 * 7];
            let mut ao = super::AoEmitter::F32(vec![0.; 19 * 7]);
            // One scanline crosses a bridge. Other scanlines are grounded.
            let bridge = 3 * 19 + 8;
            let mut columns = ShadowColumns::new(heights.len());
            columns.insert(bridge, -1., 15., 20.);
            heights[bridge] = 20.;
            #[cfg(simd)]
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                super::rasterize_roof(
                    simd,
                    &shapes,
                    faces,
                    RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
                    RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
                    0.6,
                    0,
                    1.,
                    (0., 0., 19, 7),
                    &mut heights,
                    Some(&mut columns),
                    &mut ao,
                    &mut super::Slopes::Normals(&mut []),
                    &mut ids,
                    &mut coverage,
                    1,
                );
            });
            #[cfg(not(simd))]
            super::rasterize_roof(
                &shapes,
                faces,
                RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
                RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
                0.6,
                0,
                1.,
                (0., 0., 19, 7),
                &mut heights,
                Some(&mut columns),
                &mut ao,
                &mut super::Slopes::Normals(&mut []),
                &mut ids,
                &mut coverage,
                1,
            );
            let mut intervals = Vec::new();
            columns.for_each(columns.heads[bridge], heights[bridge], |lo, hi| intervals.push((lo, hi)));
            assert_eq!(intervals, [(15., 20.), (0., 8.)]);
            let super::AoEmitter::F32(ao) = ao else { unreachable!() };
            (heights, ids, coverage, ao)
        };
        let indices = [[0, 1, 2], [2, 3, 0]];
        for offset in [0., 1. / 6., 0.5, 0.75] {
            let points = [[-2., offset], [17. + offset, -1.], [16., 5. + offset], [2., 7.]];
            let mut faces = Vec::new();
            super::append_faces(&mut faces, &points, &indices);
            assert!(matches!(faces.as_slice(), [RoofFace::Quad(_)]));
            let triangles = indices.map(|t| RoofFace::Triangle(t.map(|i| points[i as usize])));
            assert_eq!(draw(&faces), draw(&triangles));
        }
        let mut concave = Vec::new();
        super::append_faces(&mut concave, &[[0., 0.], [4., 0.], [1., 1.], [0., 4.]], &indices);
        assert!(matches!(concave.as_slice(), [RoofFace::Triangle(_), RoofFace::Triangle(_)]));
    }

    #[test]
    fn overlapping_fringes_keep_the_highest_owner_and_center_hits() {
        let shapes = [2., 11., 7.].map(|height| super::FeatureShape {
            opacity: 1.,
            faces: 0..0,
            bbox: [0., 0., 11., 1.],
            height,
            base: 0.,
            eaves: height,
            color: [0; 3],
            roof_shape: super::RoofShape::Flat,
            frame: super::RoofFrame::default(),
            radial: None,
        });
        let mut ids = [0, 0, 0, 0, 0, 1, 0, 1, 1, 0, 0];
        let heights = [-1., 2., -1., -1., -1., -1., 2., 11., -1., -1., 2.];
        let coverage = [0, 0, 0, 0, 1, 1, 0x1ff, 0x1ff, 1, 0, 1];
        super::fringe_owners(&mut ids, &heights, &coverage, &shapes, 2);
        assert_eq!(ids, [2, 0, 2, 2, 2, 1, 0, 1, 1, 2, 0]);
    }

    #[test]
    fn fractional_roof_edges_and_no_cracks_or_double_blending() {
        // Two triangles forming a square, displaced one third of a pixel.
        let pts = [
            [1.0 / 3.0, 1.0 / 3.0],
            [2.0 + 1.0 / 3.0, 1.0 / 3.0],
            [2.0 + 1.0 / 3.0, 2.0 + 1.0 / 3.0],
            [1.0 / 3.0, 2.0 + 1.0 / 3.0],
        ];
        let mut heights = [-1.0; 9];
        let mut ids = [0; 9];
        let mut masks = [0; 9];
        let faces = [[0, 1, 2], [0, 2, 3]].map(|corners| super::RoofFace::Triangle(corners.map(|k| pts[k])));
        let shapes = [0, 1].map(|i| super::FeatureShape {
            opacity: 1.,
            faces: i..i + 1,
            bbox: [0., 0., 3., 3.],
            height: 2.,
            base: 0.,
            eaves: 2.,
            color: [0; 3],
            roof_shape: super::RoofShape::Flat,
            frame: super::RoofFrame::default(),
            radial: None,
        });
        let mut no_ao = super::AoEmitter::Empty;
        for i in 0..shapes.len() {
            #[cfg(simd)]
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                super::rasterize_roof(
                    simd,
                    &shapes,
                    &faces[shapes[i].faces.clone()],
                    super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
                    super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
                    0.,
                    0,
                    1.,
                    (0., 0., 3, 3),
                    &mut heights,
                    None,
                    &mut no_ao,
                    &mut super::Slopes::Normals(&mut []),
                    &mut ids,
                    &mut masks,
                    i as u32,
                );
            });
            #[cfg(not(simd))]
            super::rasterize_roof(
                &shapes,
                &faces[shapes[i].faces.clone()],
                super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
                super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
                0.,
                0,
                1.,
                (0., 0., 3, 3),
                &mut heights,
                None,
                &mut no_ao,
                &mut super::Slopes::Normals(&mut []),
                &mut ids,
                &mut masks,
                i as u32,
            );
        }
        assert_eq!(masks.map(u16::count_ones), [4, 6, 2, 6, 9, 3, 2, 3, 1]);
        assert_eq!(heights, [2., 2., -1., 2., 2., -1., -1., -1., -1.]);
        assert_eq!(ids[7], 1);
    }

    #[test]
    fn flat_roof_spans_match_the_general_path_with_ties_and_partial_groups() {
        let triangles =
            [[[0., 0.], [19., 0.], [19., 4.]], [[0., 0.], [19., 4.], [0., 4.]]].map(super::RoofFace::Triangle);
        let make_shape = |height| super::FeatureShape {
            opacity: 1.,
            faces: 0..2,
            bbox: [0., 0., 19., 4.],
            height,
            base: 0.,
            eaves: height,
            color: [0; 3],
            roof_shape: super::RoofShape::Flat,
            frame: super::RoofFrame::default(),
            radial: None,
        };
        let shapes = [make_shape(10.), make_shape(10.)];
        let draw = |normals: &mut [[f32; 3]], ao, window: super::RoofWindow| {
            let mut heights = std::array::from_fn::<_, 76, _>(|i| [5., 10., 15.][i % 3]);
            let mut emitters = if ao {
                let mut v = vec![0.0; 76];
                for e in v.iter_mut().step_by(3) {
                    *e = 0.8;
                }
                super::AoEmitter::F32(v)
            } else {
                super::AoEmitter::Empty
            };
            let len = window.width() * (window.y1 - window.y0);
            let mut ids = vec![0; len];
            let mut masks = vec![0; len];
            #[cfg(simd)]
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                super::rasterize_roof(
                    simd,
                    &shapes,
                    &triangles,
                    window,
                    super::RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 },
                    0.4,
                    0,
                    1.,
                    (0., 0., 19, 4),
                    &mut heights,
                    None,
                    &mut emitters,
                    &mut super::Slopes::Normals(normals),
                    &mut ids,
                    &mut masks,
                    1,
                );
            });
            #[cfg(not(simd))]
            super::rasterize_roof(
                &shapes,
                &triangles,
                window,
                super::RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 },
                0.4,
                0,
                1.,
                (0., 0., 19, 4),
                &mut heights,
                None,
                &mut emitters,
                &mut super::Slopes::Normals(normals),
                &mut ids,
                &mut masks,
                1,
            );
            let emitters = match emitters {
                super::AoEmitter::F32(v) => v,
                super::AoEmitter::Empty => Vec::new(),
                super::AoEmitter::Indexed { .. } => unreachable!(),
            };
            (heights, ids, masks, emitters)
        };
        let full = super::RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 };
        let crop = super::RoofWindow { x0: 3, y0: 1, x1: 15, y1: 3 };
        for ao in [false, true] {
            let actual = draw(&mut [], ao, full);
            assert_eq!(actual, draw(&mut [[0.; 3]; 76], ao, full));
            assert_eq!(actual.1[..3], [1, 1, 0]);
            // Casters outside the material window still affect shadows and AO.
            let (heights, ids, masks, emitters) = draw(&mut [], ao, crop);
            assert_eq!(heights, actual.0);
            assert_eq!(emitters, actual.3);
            for y in crop.y0..crop.y1 {
                for x in crop.x0..crop.x1 {
                    assert_eq!(ids[crop.index(x, y)], actual.1[full.index(x, y)]);
                    assert_eq!(masks[crop.index(x, y)], actual.2[full.index(x, y)]);
                }
            }
        }
    }

    #[cfg(simd)]
    #[test]
    fn two_opacity_flat_roofs_keep_hidden_casters_across_the_clip() {
        use super::{AoEmitter, FeatureShape, RoofFace, RoofFrame, RoofWindow, ShadowSweep};
        let shapes = [(20., 0.2), (12., 0.8), (8., 0.8)].map(|(height, opacity)| FeatureShape {
            faces: 0..1,
            bbox: [0., 0., 19., 4.],
            height,
            base: 0.,
            opacity,
            color: [0; 3],
            eaves: height,
            roof_shape: RoofShape::Flat,
            frame: RoofFrame::default(),
            radial: None,
        });
        let faces = [RoofFace::Quad([[0., 0.], [19., 0.], [19., 4.], [0., 4.]])];
        // Two full groups, three tail pixels and padding on both sides.
        let window = RoofWindow { x0: 3, y0: 1, x1: 14, y1: 3 };
        let draw = |normals: &mut [[f32; 3]]| {
            let sweep = ShadowSweep::new(19, 4, [0., 1.], 1.);
            let mut columns = sweep.columns(&shapes, false, true).unwrap();
            let mut heights = [-1.; 76];
            let mut emitters = AoEmitter::F32(vec![0.; 76]);
            let mut ids = [u32::MAX; 22];
            let mut masks = [0; 22];
            for (id, shape) in shapes.iter().enumerate() {
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => super::rasterize_roof(
                    simd,
                    &shapes,
                    &faces,
                    window,
                    RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 },
                    shape.opacity,
                    0,
                    1.,
                    (0., 0., 19, 4),
                    &mut heights,
                    Some(&mut columns),
                    &mut emitters,
                    &mut super::Slopes::Normals(normals),
                    &mut ids,
                    &mut masks,
                    id as u32,
                ));
            }
            let AoEmitter::F32(emitters) = emitters else { unreachable!() };
            (heights, ids, emitters, columns.stronger.unwrap().1)
        };
        let actual = draw(&mut []);
        // Requesting normals forces the per-pixel path.
        assert_eq!(actual, draw(&mut [[0.; 3]; 22]));
        assert_eq!(actual.0, [20.; 76]);
        assert_eq!(actual.1, [0; 22]);
        assert_eq!(actual.2, [0.8; 76]);
        assert_eq!(actual.3, [12.; 76]);
    }

    #[test]
    fn subrows_match_individual_samples() {
        for start in 0..30 {
            for end in start + 1..=30 {
                for shift in [0, 3, 6] {
                    let mut expected = [0u16; 10];
                    for x in start..end {
                        expected[x / 3] |= 1 << (shift + x % 3);
                    }
                    let mut masks = [0u16; 10];
                    super::mark_run(start, end, shift, &mut masks);
                    assert_eq!(masks, expected);
                }
            }
        }
    }

    fn ortho_view(center: [f64; 2], zoom: f64, width: u32, height: u32) -> View {
        View { center, zoom, bearing: 0.0, width, height, pixel_ratio: 1.0, margin: 0, tiled: true }
    }

    fn render_geojson(style: serde_json::Value, view: View) -> Vec<u8> {
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap()
    }

    fn rect_feature(x0: f64, y0: f64, x1: f64, y1: f64, props: serde_json::Value) -> serde_json::Value {
        json!({
            "type": "Feature",
            "properties": props,
            "geometry": {
                "type": "Polygon",
                "coordinates": [[[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]]
            }
        })
    }

    #[test]
    fn flat_roof_groups_match_narrow_views_at_material_and_shadow_edges() {
        let dx = 360. / (512. * 65536.);
        let features = [
            rect_feature(-19. * dx, -9. * dx, 6. * dx, 9. * dx, json!({"h": 8, "color": "#e08060"})),
            rect_feature(6. * dx, -9. * dx, 19. * dx, 9. * dx, json!({"h": 8, "color": "#224466"})),
            rect_feature(-13. * dx, -6. * dx, -9. * dx, 6. * dx, json!({"h": 20, "color": "#99bbcc"})),
        ];
        for intensity in [0., 0.8] {
            let style = json!({
                "version": 8,
                "light": {"position": [1.5, 270, 45], "shadow-intensity": intensity},
                "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
                "layers": [{"id": "b", "source": "b", "type": "fill-extrusion", "paint": {
                    "fill-extrusion-height": ["get", "h"], "fill-extrusion-color": ["get", "color"]
                }}]
            });
            let full = render_geojson(style.clone(), ortho_view([0., 0.], 16., 39, 5));
            assert!(full.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
            // Three-pixel strips cannot enter the four-pixel path.
            for i in 0..13 {
                let x = (3. * i as f64 - 18.) * dx;
                let strip = render_geojson(style.clone(), ortho_view([x, 0.], 16., 3, 5));
                for y in 0..5 {
                    let j = (y * 39 + i * 3) * 4;
                    assert_eq!(strip[y * 12..y * 12 + 12], full[j..j + 12], "strip {i} row {y} intensity {intensity}");
                }
            }
        }
    }

    #[test]
    fn unlit_flat_roofs_match_the_path_with_shadows() {
        let dx = 360. / (512. * 65536.);
        let mut features = Vec::new();
        for i in 0..14 {
            let (x, y) = (f64::from(i % 5) * 9.3 - 24.7, f64::from(i / 5) * 8.7 - 15.2);
            // Neighbors overlap by a fraction of a pixel, at several heights.
            let size = 5.1 + f64::from(i % 4) * 1.6;
            features.push(rect_feature(
                x * dx,
                y * dx,
                (x + size) * dx,
                (y + size) * dx,
                json!({"h": 5 + i * 7 % 11, "id": i}),
            ));
        }
        let draw = |color: &serde_json::Value, opacity: f64, shadow: f64, bearing: f64| {
            let style = json!({
                "version": 8,
                "light": {"shadow-intensity": shadow},
                "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#7a9b6c"}},
                    {"id": "e", "type": "fill-extrusion", "source": "s", "paint": {
                        "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-color": color,
                        "fill-extrusion-opacity": opacity,
                    }},
                    // Occludes some roofs.
                    {"id": "top", "type": "fill", "source": "s", "filter": ["==", ["get", "id"], 6],
                        "paint": {"fill-color": "#123456"}},
                ]
            });
            render_geojson(style, View { bearing, ..ortho_view([0., 0.], 16., 47, 31) })
        };
        for color in
            [json!("#e08060"), json!(["match", ["%", ["get", "id"], 3], 0, "#e08060", 1, "#224466", "#99bbcc"])]
        {
            for opacity in [0.8, 1.] {
                for bearing in [0., 23.] {
                    // Too weak to change a color, but it takes the general path.
                    assert_eq!(draw(&color, opacity, 0., bearing), draw(&color, opacity, 1e-9, bearing));
                }
            }
        }
    }

    #[test]
    fn ground_ao_window_handles_radius_beyond_addressable_pixels() {
        let style = json!({
            "version": 8,
            "sources": {"b": {"type": "geojson", "data":
                rect_feature(-0.00005, -0.00005, 0.00005, 0.00005, json!({}))
            }},
            "layers": [{"id": "b", "source": "b", "type": "fill-extrusion", "paint": {
                "fill-extrusion-height": 10,
                "fill-extrusion-ambient-occlusion-ground-intensity": 0.5,
                "fill-extrusion-ambient-occlusion-ground-radius": 1e25
            }}]
        });
        let img = render_geojson(style, ortho_view([0., 0.], 16., 17, 17));
        assert_eq!(img[(8 * 17 + 8) * 4 + 3], 255);
    }

    #[test]
    fn ortho_extrusion_casts_directional_shadow_and_ground_ao() {
        let style = json!({
            "version": 8,
            "light": {
                "anchor": "viewport",
                "position": [1.5, 225, 45],
                "color": "#fff5e6",
                "intensity": 0.8,
                "shadow-intensity": 0.55,
                "ambient-color": "#7094df",
                "ambient-intensity": 0.35
            },
            "sources": {
                "b": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            rect_feature(-0.00025, -0.00025, 0.00025, 0.00025, json!({"h": 60, "base": 0}))
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#f0f0f0"}},
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "source": "b",
                    "paint": {
                        "fill-extrusion-color": "#d8cfc4",
                        "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-base": ["get", "base"],
                        "fill-extrusion-ambient-occlusion-ground-intensity": 0.5,
                        "fill-extrusion-ambient-occlusion-ground-radius": 8
                    }
                }
            ]
        });
        let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
        let px = |x: usize, y: usize| {
            let i = (y * 256 + x) * 4;
            [img[i], img[i + 1], img[i + 2]]
        };
        let far_ground = px(10, 10);
        assert_eq!(far_ground, [240, 240, 240]);

        let ne_shadow = px(160, 96);
        assert!(ne_shadow[0] < far_ground[0] - 40, "expected shadow NE, got {ne_shadow:?}");
        assert!(ne_shadow[2] > ne_shadow[0] + 5, "expected cool ambient shadow tint, got {ne_shadow:?}");

        let sw_far = px(80, 176);
        assert_eq!(sw_far, far_ground);
        // Find SW edge of building along diagonal: ambient-only Ground AO (`nearness^1.5`)
        // gently darkens sunlit ground next to grounded wall without attenuating direct sunlight.
        let mut found_ao = false;
        for d in 1..60 {
            let p = px(128 - d, 128 + d);
            if p[0] < far_ground[0] && p[0] > 180 {
                found_ao = true;
                break;
            }
        }
        assert!(found_ao, "expected ambient-only ground AO darkening next to sunlit SW wall");
    }

    #[test]
    fn taller_building_casts_shadow_onto_lower_roof_and_opacity_does_not_double_blend() {
        let style = json!({
            "version": 8,
            "light": {
                "anchor": "viewport",
                "position": [1.5, 270, 45],
                "color": "#ffffff",
                "intensity": 0.7,
                "shadow-intensity": 0.7,
                "ambient-color": "#ffffff",
                "ambient-intensity": 0.3
            },
            "sources": {
                "b": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            rect_feature(-0.0005, -0.0003, 0.0008, 0.0003, json!({"h": 20, "c": "#cc8866"})),
                            rect_feature(-0.0005, -0.0002, -0.0001, 0.0002, json!({"h": 45, "c": "#cc8866"}))
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "source": "b",
                    "paint": {
                        "fill-extrusion-color": ["get", "c"],
                        "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-opacity": 0.8
                    }
                }
            ]
        });
        let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
        let px = |x: usize, y: usize| {
            let i = (y * 256 + x) * 4;
            [img[i], img[i + 1], img[i + 2]]
        };
        let tower_roof = px(100, 128);
        let podium_shadowed = px(128, 128);
        let podium_sunlit = px(175, 128);
        assert_eq!(tower_roof, podium_sunlit, "translucent overlapping roofs must not double-blend");
        assert!(
            podium_shadowed[0] + 25 < podium_sunlit[0],
            "expected tower shadow on podium roof: shadowed={podium_shadowed:?}, sunlit={podium_sunlit:?}"
        );
    }

    #[test]
    fn elevated_skybridge_casts_detached_shadow_with_sunlit_gap_and_no_ground_ao() {
        // Narrow skybridge at x ≈ 123..133 (~11m wide) with base=30m (~25px clearance), height=45m,
        // sun from West (270°, polar 45°). Sunlight passes under the bridge onto x ≈ 136..146,
        // and the detached shadow lands further east at x ≈ 152..168.
        let style = json!({
            "version": 8,
            "light": {
                "anchor": "viewport",
                "position": [1.5, 270, 45],
                "color": "#ffffff",
                "intensity": 0.7,
                "shadow-intensity": 0.6
            },
            "sources": {
                "b": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            rect_feature(-0.00005, -0.0002, 0.00005, 0.0002, json!({"h": 45, "base": 30}))
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#f0f0f0"}},
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "source": "b",
                    "paint": {
                        "fill-extrusion-color": "#d0c8be",
                        "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-base": ["get", "base"],
                        "fill-extrusion-ambient-occlusion-ground-intensity": 0.6,
                        "fill-extrusion-ambient-occlusion-ground-radius": 10
                    }
                }
            ]
        });
        let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
        let px = |x: usize, y: usize| {
            let i = (y * 256 + x) * 4;
            [img[i], img[i + 1], img[i + 2]]
        };
        // West of floating bridge: no ground AO (base > 0), stays pure background!
        assert_eq!(px(118, 128), [240, 240, 240], "elevated bridge must not cast ground AO");
        // Immediately east of floating bridge: sunlight passes underneath -> sunlit gap!
        let far_ground_expected = 240u8;
        assert_eq!(px(140, 128), [far_ground_expected; 3], "expected sunlit gap under elevated bridge");
        // Further east: detached shadow lands on the ground!
        let detached = px(158, 128);
        assert!(detached[0] < far_ground_expected - 30, "expected detached shadow at x=158, got {detached:?}");
    }

    #[test]
    fn multipolygon_roofs_keep_the_courtyard_and_the_next_building() {
        let ring = |x: f64, r: f64| [[x - r, -r], [x + r, -r], [x + r, r], [x - r, r], [x - r, -r]];
        let mut courtyard = ring(-0.0004, 0.0001);
        courtyard.reverse();
        let style = json!({
            "version": 8,
            "sources": {"b": {"type": "geojson", "data": {
                "type": "Feature", "properties": {}, "geometry": {
                    "type": "MultiPolygon",
                    "coordinates": [[ring(-0.0004, 0.0003), courtyard], [ring(0.0004, 0.0002)]]
                }
            }}},
            "layers": [{"id": "roofs", "type": "fill-extrusion", "source": "b",
                "paint": {"fill-extrusion-height": 12}}]
        });
        let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
        let alpha = |x: usize| img[(128 * 256 + x) * 4 + 3];
        assert_eq!([alpha(72), alpha(91), alpha(128), alpha(165)], [255, 0, 0, 255]);
    }

    #[test]
    fn shadow_columns_merge_touching_solids_and_reuse_filled_gaps() {
        let mut columns = super::ShadowColumns::new(2);
        let mut top = -1.0;
        let mut add = |columns: &mut super::ShadowColumns, lo, hi| {
            columns.insert(0, top, lo, hi);
            top = top.max(hi);
            let mut spans = Vec::new();
            columns.for_each(columns.heads[0], top, |a, b| spans.push((a, b)));
            spans
        };
        add(&mut columns, 40.0, 50.0);
        add(&mut columns, 0.0, 5.0);
        add(&mut columns, 20.0, 25.0);
        assert_eq!(add(&mut columns, 10.0, 15.0), [(40.0, 50.0), (20.0, 25.0), (10.0, 15.0), (0.0, 5.0)]);
        assert_eq!(add(&mut columns, 12.0, 32.0), [(40.0, 50.0), (10.0, 32.0), (0.0, 5.0)]);
        assert_eq!(add(&mut columns, 5.0, 40.0), [(0.0, 50.0)]);
        let allocated = columns.gaps.len();
        columns.insert(1, -1.0, 0.0, 5.0);
        columns.insert(1, 5.0, 8.0, 10.0);
        assert_eq!(columns.gaps.len(), allocated);
        assert_eq!(add(&mut columns, 60.0, 65.0), [(60.0, 65.0), (0.0, 50.0)]);
    }

    #[test]
    fn overlapping_decks_and_building_cast_separate_shadows_in_any_order() {
        // At z16 the footprint spans x ≈ 123.7..132.3, missing the centers of the edge pixels.
        // A 45° sun from the west offsets each shadow by about 0.84 px per metre, exposing both gaps on the ground.
        let mut features = [(0, 10), (35, 42), (70, 80)]
            .map(|(base, h)| rect_feature(-0.000046, -0.0002, 0.000046, 0.0002, json!({"h": h, "base": base})));
        let render = |features: &[_]| {
            let style = json!({
                "version": 8,
                "light": {"anchor": "viewport", "position": [1.5, 270, 45], "intensity": 0.7, "shadow-intensity": 0.6},
                "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
                "layers": [
                    {"id": "bg", "type": "background", "paint": {"background-color": "#f0f0f0"}},
                    {"id": "decks", "type": "fill-extrusion", "source": "b", "paint": {
                        "fill-extrusion-color": ["case", [">", ["get", "h"], 60], "#3060ef", "#d04010"],
                        "fill-extrusion-base": ["get", "base"], "fill-extrusion-height": ["get", "h"]
                    }}
                ]
            });
            render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256))
        };
        let img = render(&features);
        let edge = &img[(128 * 256 + 132) * 4..][..3];
        assert!(edge[2] > edge[0] && edge[0] > img[(128 * 256 + 128) * 4], "expected a blue fringe: {edge:?}");
        let red = |x: usize| img[(128 * 256 + x) * 4];
        for x in [137, 160, 190] {
            assert!(red(x) < 210, "missing shadow at x={x}, red={}", red(x));
        }
        for x in [147, 175, 206] {
            assert_eq!(red(x), 240, "unexpected shadow at x={x}");
        }
        features.reverse();
        assert!(img == render(&features), "roof or shadow changed with feature order");
    }

    #[test]
    fn flat_roofs_match_gl_js_light_at_several_radii() {
        // GL JS: (color + 0.03) * (1 - intensity + intensity * min(radius * cos(polar), 1)).
        for (position, factor) in [(None, 0.99796), (Some(1.0), 0.93301), (Some(0.5), 0.71651), (Some(3.0), 1.0)] {
            let mut style = json!({
                "version": 8,
                "sources": {"b": {"type": "geojson", "data": {
                    "type": "FeatureCollection",
                    "features": [rect_feature(-0.0004, -0.0005, 0.0004, 0.0005, json!({}))]
                }}},
                "layers": [{
                    "id": "buildings", "type": "fill-extrusion", "source": "b",
                    "paint": {"fill-extrusion-color": "#808080", "fill-extrusion-height": 40}
                }]
            });
            if let Some(radius) = position {
                style["light"] = json!({"position": [radius, 210, 30]});
            }
            let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 64, 64));
            let expected = ((128.0 / 255.0 + 0.03) * factor * 255.0_f64).round() as u8;
            let i = (32 * 64 + 32) * 4;
            assert_eq!(img[i..i + 4], [expected, expected, expected, 255], "{position:?}");
        }
    }

    #[test]
    fn pitched_roofs_shade_two_slopes_differently_and_radial_dome_has_no_dark_corners() {
        let style = json!({
            "version": 8,
            "light": {
                "anchor": "viewport",
                "position": [1.5, 270, 50],
                "color": "#ffffff",
                "intensity": 0.8,
                "shadow-intensity": 0.6,
                "ambient-color": "#88aadd",
                "ambient-intensity": 0.3
            },
            "sources": {
                "b": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            rect_feature(-0.0004, -0.0005, 0.0004, 0.0005, json!({"h": 40, "rh": 15}))
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#e8e8e8"}},
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "source": "b",
                    "layout": {
                        "fill-extrusion-roof-shape": "gabled",
                        "fill-extrusion-roof-direction": 90
                    },
                    "paint": {
                        "fill-extrusion-color": "#d0c8be",
                        "fill-extrusion-roof-color": "#c86048",
                        "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-roof-height": ["get", "rh"]
                    }
                }
            ]
        });
        let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
        let px = |x: usize, y: usize| {
            let i = (y * 256 + x) * 4;
            [img[i], img[i + 1], img[i + 2]]
        };
        let west_slope = px(110, 128);
        let east_slope = px(146, 128);
        assert!(
            west_slope[0] > east_slope[0] + 20,
            "expected sunlit west slope brighter than east slope: west={west_slope:?}, east={east_slope:?}"
        );

        // Square dome: sunlit SW corner must remain smoothly lit (no dead dark flat corner!).
        let dome_style = json!({
            "version": 8,
            "light": {
                "anchor": "viewport",
                "position": [1.5, 215, 45],
                "color": "#ffffff",
                "intensity": 0.75,
                "shadow-intensity": 0.5,
                "ambient-color": "#88aadd",
                "ambient-intensity": 0.35
            },
            "sources": {
                "b": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            rect_feature(-0.0004, -0.0004, 0.0004, 0.0004, json!({"h": 40, "rh": 16}))
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#e8e8e8"}},
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "source": "b",
                    "layout": { "fill-extrusion-roof-shape": "dome" },
                    "paint": {
                        "fill-extrusion-roof-color": "#6a9a8b",
                        "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-roof-height": ["get", "rh"]
                    }
                }
            ]
        });
        let dome_img = render_geojson(dome_style, ortho_view([0.0, 0.0], 16.0, 256, 256));
        let dpx = |x: usize, y: usize| {
            let i = (y * 256 + x) * 4;
            [dome_img[i], dome_img[i + 1], dome_img[i + 2]]
        };
        let sw_corner = dpx(96, 160);
        assert!(sw_corner[1] > 100, "expected sunlit SW corner of square dome to stay bright, got {sw_corner:?}");
    }

    #[test]
    fn tile_mode_matches_combined_view_across_tile_seam() {
        let style = json!({
            "version": 8,
            "light": {
                "anchor": "map",
                "position": [1.5, 212, 42],
                "color": "#fff4e0",
                "intensity": 0.75,
                "shadow-intensity": 0.5,
                "ambient-color": "#80a0d8",
                "ambient-intensity": 0.35
            },
            "sources": {
                "b": {
                    "type": "geojson",
                    "buffer": 128,
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            rect_feature(-0.0008, -0.0004, 0.0006, 0.0004, json!({"h": 35}))
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#eeeeee"}},
                {
                    "id": "buildings",
                    "type": "fill-extrusion",
                    "source": "b",
                    "paint": {
                        "fill-extrusion-color": "#d8d0c4",
                        "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-ambient-occlusion-ground-intensity": 0.45,
                        "fill-extrusion-ambient-occlusion-ground-radius": 6
                    }
                }
            ]
        });
        let left = render_geojson(style.clone(), View::tile(16, 32767, 32767, 256));
        let right = render_geojson(style, View::tile(16, 32768, 32767, 256));
        let mut max_diff = 0i32;
        for y in 0..256 {
            let li = (y * 256 + 255) * 4;
            let ri = (y * 256) * 4;
            for c in 0..3 {
                max_diff = max_diff.max((i32::from(left[li + c]) - i32::from(right[ri + c])).abs());
            }
        }
        assert!(max_diff <= 4, "expected seamless shadow/AO across tile seam, max_diff={max_diff}");
    }

    fn ngon_feature(cx: f64, cy: f64, r: f64, sides: usize, props: serde_json::Value) -> serde_json::Value {
        let mut ring = Vec::with_capacity(sides + 1);
        for i in 0..=sides {
            let a = (i % sides) as f64 * std::f64::consts::TAU / sides as f64;
            ring.push(json!([cx + r * a.cos(), cy + r * a.sin()]));
        }
        json!({
            "type": "Feature",
            "properties": props,
            "geometry": { "type": "Polygon", "coordinates": [ring] }
        })
    }

    fn town(taller: f64) -> serde_json::Value {
        let shapes = ["flat", "gabled", "hipped", "dome", "skillion", "round", "saltbox", "pyramidal"];
        let colors = ["#d8cfc4", "#c86d51", "#6c7f91"];
        let mut features = Vec::new();
        for i in 0..64usize {
            let [x, y] = [(i % 8) as f64, (i / 8) as f64].map(|v| -0.004 + v * 0.001);
            let h = 8.0 + (i * 37 % 90) as f64 + if i == 27 { taller } else { 0.0 };
            let base = if i % 7 == 0 { h * 0.4 } else { 0.0 };
            let props = json!({"h": h, "base": base, "shape": shapes[i % 8], "c": colors[i % 3]});
            let mut f = if i % 5 == 0 {
                ngon_feature(x + 0.0004, y + 0.0004, 0.0004, 7, props)
            } else {
                rect_feature(x, y, x + 0.0007, y + 0.0008, props)
            };
            if i % 5 == 1 {
                let [a, b, c, d] = [x + 0.0002, y + 0.0002, x + 0.0005, y + 0.0006];
                f["geometry"]["coordinates"].as_array_mut().unwrap().push(json!([
                    [a, b],
                    [a, d],
                    [c, d],
                    [c, b],
                    [a, b]
                ]));
            }
            f["id"] = json!(i);
            features.push(f);
        }
        json!({"version": 8,
            "light": {"anchor": "map", "position": [1.5, 225, 50], "intensity": 0.7, "shadow-intensity": 0.5},
            "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [{"id": "bg", "type": "background", "paint": {"background-color": "#eee"}},
                {"id": "b", "type": "fill-extrusion", "source": "b",
                    "layout": {"fill-extrusion-roof-shape": ["get", "shape"]},
                    "paint": {"fill-extrusion-color": ["get", "c"], "fill-extrusion-height": ["get", "h"],
                        "fill-extrusion-base": ["get", "base"], "fill-extrusion-opacity": 0.9,
                        "fill-extrusion-translate": [3, -5],
                        "fill-extrusion-ambient-occlusion-ground-intensity": 0.4,
                        "fill-extrusion-ambient-occlusion-ground-radius": 6}}]})
    }

    #[test]
    fn edited_and_moved_buildings_match_a_new_renderer() {
        let view = |x: f64, bearing: f64| View { bearing, ..ortho_view([x, 0.0], 15.3, 256, 256) };
        let mut r = Renderer::new(&town(0.0).to_string(), view(0.0, 0.0)).unwrap();
        assert!(r.needs().is_empty());
        let first = r.render().unwrap();
        let changed = town(60.0)["sources"]["b"]["data"]["features"][27].clone();
        r.update_geojson("b", &[changed], &[]).unwrap();
        for v in [view(0.0, 0.0), view(0.0003, 0.0), view(0.0003, 25.0)] {
            r.set_view(v);
            assert!(r.needs().is_empty());
            let kept = r.render().unwrap();
            assert_eq!(kept, render_geojson(town(60.0), v));
            assert_ne!(kept, first);
        }
    }

    #[cfg(simd)]
    #[test]
    fn flat_roof_groups_and_simd_transpose_match_scalar() {
        for dir_z in [0.866, 1.3] {
            for explicit_ambient in [None, Some([0.28, 0.36, 0.52])] {
                let light = super::LightParams {
                    dir: [0.3, -0.4, dir_z],
                    shadow_xy: [0.6, 0.8],
                    azimuth_deg: 0.0,
                    tan_polar: 1.0,
                    color: [1.0, 0.94, 0.85],
                    intensity: 0.72,
                    shadow_intensity: 0.58,
                    explicit_ambient,
                    ground_amb_share: [0.3; 3],
                    ground_dir_share: [0.7; 3],
                    #[cfg(simd)]
                    ground_gray: true,
                    #[cfg(simd)]
                    white_light: false,
                };
                for opacity in [1., 0.5, 0.17] {
                    let paint = super::RoofPaint::new(&light, [216, 192, 168], opacity);
                    for shadows in
                        [None, Some([0.0, 0.0, 0.0, 0.0]), Some([1.0, 1.0, 1.0, 1.0]), Some([0.0, 0.25, 0.75, 1.0])]
                    {
                        let background = [[0; 4], [42, 20, 50, 120], [255; 4], [40, 60, 70, 255]];
                        let mut pixels = background;
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                            super::shade_flat_roof4(simd, &light, &paint, &mut pixels, shadows.as_ref().map(|s| &s[..])));
                        for i in 0..4 {
                            let s = shadows.map_or(0.0, |v| v[i]);
                            let expected = light.shade_roof(paint.color, [0.0, 0.0, 1.0], s);
                            let [r, g, b] = expected.map(|c| f32::from(c) / 255. * opacity);
                            assert_eq!(pixels[i], super::raster::blend_pixel(background[i], [r, g, b, opacity]));
                        }
                    }
                }
            }
        }
        for &(rows, cols) in &[(1, 1), (3, 5), (4, 4), (7, 11), (13, 9)] {
            let src: Vec<f32> = (0..rows * cols).map(|i| i as f32 * 0.5 + 1.0).collect();
            let t = fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                super::transpose_f32_simd(simd, &src, rows, cols));
            for y in 0..rows {
                for x in 0..cols {
                    assert_eq!(t[x * rows + y], src[y * cols + x]);
                }
            }
        }
    }

    #[test]
    fn diagonal_and_cardinal_trig_angles_stay_on_shared_steps() {
        use super::ShadowSweep;
        let (w, h) = (37, 29);
        let heights: Vec<_> = (0..w * h).map(|i| if (i * 11 + i / w) % 7 == 0 { 16.0 } else { -1.0 }).collect();
        for deg in [0.0f64, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0] {
            let (sa, ca) = deg.to_radians().sin_cos();
            let sweep = ShadowSweep::new(w, h, [-sa, ca], 1.1);
            assert!(sweep.shared_steps(), "deg={deg} should stay on shared_steps");
            let mut expected = vec![0.0; w * h];
            sweep.horizon_rays(&heights, &mut expected);
            assert_eq!(sweep.shadows(&heights, None), expected, "deg={deg}");
        }
    }

    #[test]
    fn wavefront_intervals_and_windowed_ao_match_full_paths() {
        use super::{RoofWindow, ShadowColumns, ShadowSweep, compute_ground_ao, compute_ground_ao_window};
        let (w, h) = (43, 35);
        let mut heights = vec![-1.0f32; w * h];
        let mut columns = ShadowColumns::new(w * h);
        // Stack 6 disjoint elevated decks along multiple rays to exercise SmallSpans spill and demotion.
        for deck in 0..6 {
            let lo = 4.0 + deck as f32 * 7.0;
            let hi = lo + 3.0;
            let y0 = 3 + deck * 4;
            for y in y0..y0 + 3 {
                for x in 4..w - 4 {
                    let i = y * w + x;
                    columns.insert(i, heights[i], lo, hi);
                    heights[i] = heights[i].max(hi);
                }
            }
        }
        for dir in [[1.0, 0.37], [-1.0, -0.37], [0.41, 1.0], [-0.41, -1.0], [1.0, 1.0]] {
            let sweep = ShadowSweep::new(w, h, dir, 1.2);
            assert!(sweep.shared_steps());
            let mut expected = vec![0.0; w * h];
            sweep.interval_rays(&heights, &columns, &mut expected, None);
            assert_eq!(sweep.shadows(&heights, Some(&columns)), expected, "dir={dir:?}");
        }

        // Windowed AO must match the full-buffer AO across short, mixed, and wide (>24 px) radii.
        let win = RoofWindow { x0: 7, y0: 5, x1: w - 6, y1: h - 4 };
        for (radius, mixed) in
            [(4.5f32, false), (12.0, false), (12.0, true), (28.0, false), (1e25, false), (1e25, true)]
        {
            let mut emitters = vec![0.0f32; w * h];
            for y in 2..h - 2 {
                for x in 2..w - 2 {
                    if (x + y * 3) % 13 == 0 {
                        emitters[y * w + x] = if mixed && (x % 2 == 0) { 0.35 } else { 0.6 };
                    }
                }
            }
            let bounds = || {
                let mut strengths = super::AoStrengths::default();
                for &s in &emitters {
                    strengths.include(s);
                }
                strengths
            };
            let full = compute_ground_ao(emitters.clone(), w, h, radius, bounds());
            let hint = bounds();
            let cropped = compute_ground_ao_window(emitters.clone(), w, h, radius, win, hint);
            let mut palette = Vec::new();
            for &s in &emitters {
                if s > 0.0 && !palette.contains(&s) {
                    palette.push(s);
                }
            }
            palette.sort_by(f32::total_cmp);
            let peak_code = palette.len() as u8;
            let mut codes = vec![0u8; w * h];
            let mut weak_rows = vec![(w, 0usize); h];
            for y in 0..h {
                for x in 0..w {
                    let s = emitters[y * w + x];
                    if s > 0.0 {
                        let code = (palette.iter().position(|&v| v == s).unwrap() + 1) as u8;
                        codes[y * w + x] = code;
                        if code < peak_code {
                            let row = &mut weak_rows[y];
                            row.0 = row.0.min(x);
                            row.1 = row.1.max(x + 1);
                        }
                    }
                }
            }
            let indexed = super::compute_ground_ao_indexed(codes, &palette, &weak_rows, w, h, radius, win, bounds());
            assert_eq!(indexed, cropped, "indexed AO mismatch for radius={radius} mixed={mixed}");
            for y in win.y0..win.y1 {
                for x in win.x0..win.x1 {
                    assert_eq!(
                        cropped[win.index(x, y)],
                        full[y * w + x],
                        "radius={radius} mixed={mixed} at ({x}, {y})"
                    );
                }
            }
        }
    }

    fn blocks(features: Vec<serde_json::Value>, paint: serde_json::Value) -> serde_json::Value {
        let mut all = json!({"fill-extrusion-color": ["get", "c"], "fill-extrusion-height": ["get", "h"],
            "fill-extrusion-base": ["coalesce", ["get", "base"], 0]});
        all.as_object_mut().unwrap().extend(paint.as_object().unwrap().clone());
        json!({"version": 8,
            "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [{"id": "bg", "type": "background", "paint": {"background-color": "#fff"}},
                {"id": "b", "type": "fill-extrusion", "source": "b", "paint": all}]})
    }

    #[test]
    fn overlapping_shadows_use_the_strongest_caster_at_each_receiver() {
        let unit = 360. / (512. * 65536.);
        let block = |x: f64, base: f64, h: f64, a: f64| {
            rect_feature(
                x * unit,
                -20. * unit,
                (x + 10.) * unit,
                20. * unit,
                json!({"c":"#888","h":h,"base":base,"a":a}),
            )
        };
        // At the equator each metre of height casts about 0.84 pixels east.
        let pale = block(-90., 0., 140., 0.25);
        let dark = block(-60., 0., 36., 0.75);
        let deck = block(-60., 35., 64., 0.75);
        let low = block(-44., 0., 6., 1.);
        for tiled in [true, false] {
            let view = View { tiled, ..ortho_view([0., 0.], 16., 256, 256) };
            let draw = |features, opacity, shadow| {
                let mut style = blocks(features, json!({"fill-extrusion-opacity":opacity}));
                style["light"] = json!({"position":[1.,270,45],"intensity":0.7,
                    "shadow-intensity":shadow,"ambient-intensity":0.3});
                render_geojson(style, view)
            };
            let value = |image: &[u8], x: i32| image[(128 * 256 + (128 + x) as usize) * 4];
            let prop = json!(["get", "a"]);
            let baseline = draw(vec![pale.clone()], json!(1.), 0.8);
            let full = value(&baseline, -40);
            assert!(full < 160);
            let check = |image: &[u8], x, alpha: f32| {
                let expected = 255. - (255. - f32::from(full)) * alpha;
                let got = value(image, x);
                assert!((f32::from(got) - expected).abs() < 2., "tiled={tiled} x={x} got={got} expected={expected}");
            };
            check(&draw(vec![pale.clone()], prop.clone(), 0.8), -40, 0.25);
            let both = draw(vec![pale.clone(), dark.clone()], prop.clone(), 0.8);
            assert!(both == draw(vec![dark.clone(), pale.clone()], prop.clone(), 0.8));
            for (x, alpha) in [(-70, 0.25), (-40, 0.75), (5, 0.25), (60, 0.)] {
                check(&both, x, alpha);
            }
            let raised = draw(vec![pale.clone(), deck.clone()], prop.clone(), 0.8);
            for (x, alpha) in [(-42, 0.25), (-14, 0.75), (18, 0.25)] {
                check(&raised, x, alpha);
            }
            // A second solid in the same column must survive rasterization.
            let short = block(-90., 0., 36., 0.75);
            let stacked = draw(vec![pale.clone(), short.clone()], prop.clone(), 0.8);
            let reversed = draw(vec![short, pale.clone()], prop.clone(), 0.8);
            for x in [-70, -40] {
                assert_eq!(value(&stacked, x), value(&reversed, x));
            }
            check(&stacked, -70, 0.75);
            check(&stacked, -40, 0.25);
            // The lower roof sees the same shadow as an opaque building
            // casting with the corresponding reduction in light intensity.
            let roof = draw(vec![pale.clone(), dark.clone(), low.clone()], prop, 0.8);
            let reference = draw(vec![dark.clone(), low.clone()], json!(1.), 0.6);
            let unlit = draw(vec![low.clone()], json!(1.), 0.);
            assert!(value(&reference, -39) + 8 < value(&unlit, -39));
            assert!(value(&roof, -39).abs_diff(value(&reference, -39)) <= 1);
        }
    }

    #[test]
    fn mixed_shadow_strips_match_fresh_renders_after_panning() {
        let mut style = bridges(None);
        style["layers"][1]["paint"]["fill-extrusion-opacity"] = json!(["case", ["==", ["%", ["id"], 2], 0], 0.3, 0.8]);
        let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
        for center in [[0., 0.], [0.0004, 0.], [0.0007, 0.0003], [0.00065, 0.00028], [0., 0.]] {
            let view = camera_view(center, 0.);
            r.set_view(view);
            assert!(r.needs().is_empty());
            assert!(r.render().unwrap() == render_geojson(style.clone(), view), "{center:?}");
        }
    }

    #[test]
    fn opacity_follows_the_visible_building_in_tiles_and_camera_views() {
        let left = rect_feature(-0.0013, -0.00033, -0.00022, 0.00033, json!({"c":"#063","h":24,"a":0.2}));
        let right = rect_feature(0.00022, -0.00033, 0.0013, 0.00033, json!({"c":"#063","h":24,"a":0.8}));
        for (tiled, pitch) in [(true, 0.), (false, 0.), (false, 45.)] {
            let view = View { tiled, ..ortho_view([0., 0.], 16., 259, 161) };
            for (shape, ao) in [("flat", 0.), ("flat", 1.), ("gabled", 1.)] {
                let render = |features, opacity| {
                    let mut style = blocks(
                        features,
                        json!({
                            "fill-extrusion-opacity":opacity,
                            "fill-extrusion-ambient-occlusion-ground-radius": 14,
                            "fill-extrusion-ambient-occlusion-ground-intensity": ao
                        }),
                    );
                    style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
                    tilted(&style, view, pitch)
                };
                let a = render(vec![left.clone()], json!(0.2));
                let b = render(vec![right.clone()], json!(0.8));
                let mixed = render(vec![left.clone(), right.clone()], json!(["get", "a"]));
                assert!(a.iter().any(|&v| v < 255) && b.iter().any(|&v| v < 255));
                // Ground in the gap, four pixels from either footprint.
                let ground = |x: usize| mixed[(80 * 259 + x) * 4];
                if ao > 0. {
                    assert!(ground(145) < ground(113) && ground(113) < 255);
                } else {
                    assert_eq!([ground(113), ground(145)], [255; 2]);
                }
                for (i, (&value, (&l, &r))) in mixed.iter().zip(a.iter().zip(&b)).enumerate() {
                    assert!(value.abs_diff(l.min(r)) <= 1, "{tiled} {shape} byte {i}: {value} vs {l} {r}");
                }
            }
        }
    }

    #[test]
    fn feature_state_hides_depth_ao_and_shadows_and_invalidates_cached_strips() {
        let mut upper = rect_feature(-0.00045, -0.00028, -0.00008, 0.00028, json!({"c":"#f00","h":65}));
        upper["id"] = json!(42);
        let lower = rect_feature(-0.00038, -0.0002, 0.00024, 0.0002, json!({"c":"#00f","h":12}));
        let style = |features, opacity| {
            let mut style = blocks(
                features,
                json!({"fill-extrusion-opacity":opacity,
                "fill-extrusion-ambient-occlusion-ground-radius":12,
                "fill-extrusion-ambient-occlusion-ground-intensity":1}),
            );
            style["light"] = json!({"position":[1.3,270,48],"shadow-intensity":0.8});
            style.to_string()
        };
        for tiled in [true, false] {
            let view = View { tiled, ..ortho_view([0., 0.], 16., 257, 163) };
            let mut r = Renderer::new(
                &style(vec![lower.clone(), upper.clone()], json!(["coalesce", ["feature-state", "alpha"], 1])),
                view,
            )
            .unwrap();
            let full = r.render().unwrap();
            let hidden = Renderer::new(&style(vec![lower.clone()], json!(1)), view).unwrap().render().unwrap();
            assert!(full != hidden);
            for a in [0., 0.4, 1., 0.] {
                let state = json!([{"source":"b","id":42,"state":{"alpha":a}}]).to_string();
                r.set_feature_states_json(Some(&state)).unwrap();
                let actual = r.render().unwrap();
                let expected = match a {
                    0. => &hidden,
                    1. => &full,
                    _ => {
                        let fresh =
                            style(vec![upper.clone(), lower.clone()], json!(["case", ["==", ["id"], 42], a, 1]));
                        let mixed = Renderer::new(&fresh, view).unwrap().render().unwrap();
                        assert!(mixed != hidden && mixed != full);
                        assert!(actual == mixed, "mixed opacity, tiled={tiled}");
                        continue;
                    }
                };
                assert!(actual == *expected, "alpha={a}, tiled={tiled}");
            }
        }
    }

    fn camera_view(center: [f64; 2], bearing: f64) -> View {
        View { bearing, tiled: false, ..ortho_view(center, 16.5, 256, 256) }
    }

    #[test]
    fn extrusion_patterns_select_sprites_per_feature_and_follow_runtime_updates() {
        let left = rect_feature(-0.0007, -0.0002, -0.0003, 0.0002, json!({"h":60,"image":"brick"}));
        let right = rect_feature(0.0003, -0.0002, 0.0007, 0.0002, json!({"h":60,"image":"tile"}));
        let style =
            blocks(vec![left, right], json!({"fill-extrusion-pattern":["get","image"],"fill-extrusion-color":"blue"}));
        for (tiled, pitch) in [(false, 0.), (true, 0.), (false, 55.)] {
            let view = View { tiled, ..camera_view([0., 0.], 17.) };
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            assert!(r.set_pitch(pitch));
            let empty = r.render().unwrap();
            assert!(empty.iter().all(|c| *c == 255));
            r.add_image_rgba("brick", &[255, 0, 0, 255, 80, 0, 0, 255], [2, 1], "{}").unwrap();
            let one = r.render().unwrap();
            r.add_image_rgba("tile", &[0, 255, 0, 255], [1, 1], "{}").unwrap();
            let both = r.render().unwrap();
            let mut reds = std::collections::BTreeSet::new();
            let mut greens = 0;
            for &[red, green, blue, _] in both.as_chunks::<4>().0 {
                if red > 0 && green == 0 && blue == 0 {
                    reds.insert(red);
                }
                if red == 0 && green > 0 && blue == 0 {
                    greens += 1;
                }
            }
            assert!(reds.len() > 2 && greens > 100, "{tiled:?}, {reds:?}, {greens}");
            r.remove_image("tile").unwrap();
            assert!(r.render().unwrap() == one);
            r.remove_image("brick").unwrap();
            assert!(r.render().unwrap() == empty);
        }
    }

    #[test]
    fn extrusion_patterns_multiply_alpha_once_and_reach_the_walls() {
        let feature = rect_feature(0.0003, -0.0002, 0.0005, 0.0002, json!({"h":150}));
        let mut style = blocks(vec![feature], json!({"fill-extrusion-pattern":"brick","fill-extrusion-opacity":0.5}));
        style["light"] = json!({"intensity":0});
        let draw = |tiled, opacity| {
            let mut doc = style.clone();
            doc["layers"][1]["paint"]["fill-extrusion-opacity"] = json!(opacity);
            let mut r = Renderer::new(&doc.to_string(), View { tiled, ..camera_view([0., 0.], 0.) }).unwrap();
            r.add_image_rgba("brick", &[255, 0, 0, 128].repeat(16), [4, 4], "{}").unwrap();
            r.render().unwrap()
        };
        let full = draw(false, 1.);
        let half = draw(false, 0.5);
        let tile = draw(true, 1.);
        // At this zoom the wall runs from about x=168 to x=201. The roof
        // continues past the orthographic footprint, which ends near x=194.
        let green = |bytes: &[u8], x: usize| bytes[4 * (128 * 256 + x) + 1];
        assert!(green(&full, 180) < 160 && green(&full, 219) < 160);
        assert_eq!(green(&tile, 219), 255);
        // Bilinear filtering can touch transparent corners of the atlas.
        // Compare each pixel to the same sample at full layer opacity.
        for (a, b) in full.as_chunks::<4>().0.iter().zip(half.as_chunks::<4>().0) {
            assert!(a[1] >= 127 && a[1] == a[2]);
            let expected = (255 + u16::from(a[1])) / 2;
            assert!(expected.abs_diff(u16::from(b[1])) <= 1 && b[3] == 255);
        }
    }

    #[test]
    fn mixed_opacity_scales_pattern_alpha_and_omits_hidden_hits() {
        let features = [(-0.0006, 0.25), (0., 0.), (0.0006, 0.75)]
            .map(|(x, a)| rect_feature(x - 0.00015, -0.0002, x + 0.00015, 0.0002, json!({"h": 16, "a": a})));
        let mut style = blocks(
            features.to_vec(),
            json!({
                "fill-extrusion-pattern": "brick", "fill-extrusion-opacity": ["get", "a"]
            }),
        );
        style["light"] = json!({"intensity":0});
        for tiled in [true, false] {
            for deferred in [true, false] {
                let mut r = Renderer::new(&style.to_string(), View { tiled, ..camera_view([0., 0.], 0.) }).unwrap();
                r.add_image_rgba("brick", &[255, 0, 0, 128].repeat(16), [4, 4], "{}").unwrap();
                r.enable_feature_queries();
                if deferred {
                    r.defer_feature_hits();
                }
                assert!(r.needs().is_empty());
                let pixels = r.render().unwrap();
                let mut index = r.take_feature_index().unwrap();
                r.settle_hits();
                index.complete();
                for (x, expected) in [(48, 223), (128, 255), (208, 159)] {
                    let green = pixels[4 * (128 * 256 + x) + 1];
                    assert!(green.abs_diff(expected) <= 1, "{tiled} {deferred} x={x} green={green}");
                    let hits = index.query_json(&json!({"bounds":[x,128,x,128]}).to_string()).unwrap();
                    assert_eq!(hits == "[]", x == 128);
                }
            }
        }
    }

    #[test]
    fn tilted_patterns_apply_each_opacity_once_and_skip_hidden_hits() {
        let tower = |x: f64, a: f64| rect_feature(x - 0.00012, -0.00015, x + 0.00012, 0.00015, json!({"h":55,"a":a}));
        let draw = |features, opacity, deferred| {
            let style = blocks(features, json!({"fill-extrusion-pattern":"brick","fill-extrusion-opacity":opacity}));
            let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
            assert!(r.set_pitch(55.));
            r.add_image_rgba("brick", &[255, 0, 0, 128].repeat(16), [4, 4], "{}").unwrap();
            r.enable_feature_queries();
            if deferred {
                r.defer_feature_hits();
            }
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            let hits = index.query_json(r#"{"bounds":[0,0,256,256]}"#).unwrap();
            let hits: Vec<serde_json::Value> = serde_json::from_str(&hits).unwrap();
            assert!(!hits.is_empty() && hits.iter().all(|h| h["properties"]["a"] != 0.));
            pixels
        };
        let left = tower(-0.00055, 0.25);
        let right = tower(0.00055, 0.75);
        let a = draw(vec![left.clone()], json!(0.25), false);
        let b = draw(vec![right.clone()], json!(0.75), false);
        assert!(a.iter().any(|&v| v < 240) && b.iter().any(|&v| v < 200));
        for deferred in [false, true] {
            let mixed = draw(vec![left.clone(), tower(0., 0.), right.clone()], json!(["get", "a"]), deferred);
            for (&v, (&l, &r)) in mixed.iter().zip(a.iter().zip(&b)) {
                assert!(v.abs_diff(l.min(r)) <= 1);
            }
        }
    }

    #[test]
    fn extrusion_patterns_move_with_the_building_and_respect_sprite_density() {
        let feature = rect_feature(-0.0005, -0.0003, 0.0005, 0.0003, json!({"h":0}));
        let draw = |dx: i32, ratio: i32| {
            let style = blocks(
                vec![feature.clone()],
                json!({"fill-extrusion-pattern":"stripe","fill-extrusion-translate":[dx,0]}),
            );
            let mut view = camera_view([0., 0.], 0.);
            view.zoom = 16.;
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            let row = [&[255u8, 0, 0, 255].repeat(4)[..], &[0, 0, 255, 255].repeat(4)[..]].concat();
            r.add_image_rgba("stripe", &row.repeat(8), [8, 8], &json!({"pixelRatio":ratio}).to_string()).unwrap();
            r.render().unwrap()
        };
        let normal = draw(0, 1);
        let moved = draw(3, 1);
        let dense = draw(0, 2);
        let red = |bytes: &[u8], x: usize| bytes[4 * (128 * 256 + x)];
        assert!(red(&normal, 128) > red(&normal, 132));
        assert!(red(&dense, 128) > red(&dense, 130));
        for x in 100..150 {
            assert_eq!(red(&normal, x), red(&moved, x + 3));
            assert_eq!(red(&dense, x), red(&dense, x + 4));
        }
    }

    #[test]
    fn projected_roof_stripes_repeat_on_the_output_grid() {
        let feature = rect_feature(-0.0006, -0.0006, 0.0006, 0.0006, json!({"h":0}));
        let style = blocks(vec![feature], json!({"fill-extrusion-pattern":"stripe"}));
        let params = [("Scale factor at natural origin", 1.)];
        let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
        let row = [&[255u8, 0, 0, 255].repeat(4)[..], &[0, 0, 255, 255].repeat(4)[..]].concat();
        r.add_image_rgba("stripe", &row.repeat(8), [8, 8], "{}").unwrap();
        for bearing in [0., 90.] {
            r.set_projected_view(&projected("Transverse Mercator", &params, [0., 0.], 0.85, bearing)).unwrap();
            let image = r.render().unwrap();
            let stride = if bearing == 0. { 1 } else { 256 };
            let red = |i: usize| image[4 * (128 * 256 + 128 + i * stride)];
            assert!((0..8).any(|i| red(i) != red(i + 4)));
            for i in 0..24 {
                assert_eq!(red(i), red(i + 8));
            }
        }
    }

    #[test]
    fn patterned_buildings_do_not_fall_back_to_solid_pickable_roofs() {
        let feature = rect_feature(-0.0004, -0.0004, 0.0004, 0.0004, json!({"h":30,"c":"#f00"}));
        let style = blocks(vec![feature], json!({"fill-extrusion-pattern":"hatch"}));
        let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
        r.enable_feature_queries();
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap().iter().all(|&v| v == 255));
        assert_eq!(r.take_feature_index().unwrap().query_json(r#"{"bounds":[128,128,128,128]}"#).unwrap(), "[]");
    }

    #[test]
    fn tilted_patterned_roofs_and_walls_match_deferred_hits() {
        let tower = rect_feature(-0.00035, -0.00015, 0.00035, 0.00015, json!({"h":65}));
        for shape in ["flat", "gabled"] {
            let mut style = blocks(vec![tower.clone()], json!({"fill-extrusion-pattern":"brick"}));
            style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
            for deferred in [false, true] {
                let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 12.)).unwrap();
                assert!(r.set_pitch(55.));
                r.add_image_rgba("brick", &[255, 0, 0, 255], [1, 1], "{}").unwrap();
                r.enable_feature_queries();
                if deferred {
                    r.defer_feature_hits();
                }
                assert!(r.needs().is_empty());
                let pixels = r.render().unwrap();
                let mut index = r.take_feature_index().unwrap();
                r.settle_hits();
                index.complete();
                let mut count = 0;
                for y in (4..256).step_by(9) {
                    for x in (4..256).step_by(9) {
                        let colored = pixels[4 * (y * 256 + x) + 1] != 255;
                        let (u, v) = (x as f64 + 0.5, y as f64 + 0.5);
                        let hits = index.query_json(&json!({"bounds":[u,v,u,v]}).to_string()).unwrap();
                        assert_eq!(hits != "[]", colored, "{shape} {deferred} {x} {y}");
                        count += usize::from(colored);
                    }
                }
                assert!(count > 20);
            }
        }
    }

    #[test]
    fn building_queries_follow_the_visible_roof_and_wall() {
        let low = rect_feature(0.0006, -0.0002, 0.0009, 0.0002, json!({"h": 20, "c": "#00f"}));
        let tall = rect_feature(0.0003, -0.0002, 0.0005, 0.0002, json!({"h": 150, "c": "#f00"}));
        for (tiled, deferred, shape) in
            [(false, false, "flat"), (false, true, "gabled"), (true, false, "gabled"), (true, true, "flat")]
        {
            let mut style = blocks(vec![tall.clone(), low.clone()], json!({}));
            style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
            let view = View { tiled, ..camera_view([0., 0.], 0.) };
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            r.enable_feature_queries();
            if deferred {
                r.defer_feature_hits();
            }
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            drop(r);
            let query = |bounds: [f64; 4]| -> Vec<serde_json::Value> {
                serde_json::from_str(&index.query_json(&json!({"bounds":bounds}).to_string()).unwrap()).unwrap()
            };
            assert!(query([0., 0., 16., 16.]).is_empty());
            let all = query([0., 0., 256., 256.]);
            assert!(all.iter().all(|hit| hit["layerType"] == "fill-extrusion"));
            for h in [20, 150] {
                assert!(
                    all.iter().any(|hit| hit["properties"]["h"].as_f64() == Some(f64::from(h))),
                    "{tiled} {shape} {all:?}"
                );
            }
            let mut red = 0;
            for x in 128..256 {
                let i = 4 * (129 * 256 + x);
                let px = &pixels[i..i + 3];
                // Orthographic edges use coverage AA. A partially red pixel
                // can have its center outside the geometric footprint.
                if px[1] > 30 || px[0].abs_diff(px[2]) < 50 {
                    continue;
                }
                let p = x as f64 + 0.5;
                let hits = query([p, 129.5, p, 129.5]);
                let h = if px[0] > px[2] {
                    red += 1;
                    150
                } else {
                    20
                };
                assert_eq!(hits.len(), 1, "{tiled} {shape} {x}");
                assert_eq!(hits[0]["properties"]["h"].as_f64(), Some(f64::from(h)), "{tiled} {shape} {x}");
            }
            assert!(red > 10);
        }
    }

    #[test]
    fn perspective_shows_walls_and_the_nearest_surface_in_any_order() {
        let low = rect_feature(0.0006, -0.0002, 0.0009, 0.0002, json!({"h": 20, "c": "#00f"}));
        let tall = rect_feature(0.0003, -0.0002, 0.0005, 0.0002, json!({"h": 150, "c": "#f00"}));
        let draw = |features| render_geojson(blocks(features, json!({})), camera_view([0.0, 0.0], 0.0));
        let picture = draw(vec![low.clone(), tall.clone()]);
        assert_eq!(picture, draw(vec![tall.clone(), low.clone()]));
        // The tall roof leans over the low building, and its wall faces the center.
        let blue = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[2] > p[0]).count();
        assert!(blue(&picture) < blue(&draw(vec![low])));
        let red: std::collections::HashSet<_> =
            picture.as_chunks::<4>().0.iter().filter(|p| p[0] > 40 && p[1] < 40 && p[2] < 40).collect();
        assert!(red.len() > 10, "a wall that runs north gets darker towards the ground");
        let turned = render_geojson(blocks(vec![tall], json!({})), camera_view([0.0004, -0.0004], 0.0));
        let shades: std::collections::HashSet<_> = turned.as_chunks::<4>().0.iter().collect();
        assert!(shades.len() > 10, "so does one that runs east");
    }

    fn tilted(style: &serde_json::Value, view: View, pitch: f64) -> Vec<u8> {
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        assert!(r.set_pitch(pitch));
        assert!(r.needs().is_empty());
        r.render().unwrap()
    }

    #[test]
    fn a_tilt_finds_the_places_that_it_shows() {
        let level = crate::tile::Transform::new([10., 50.], 15., 20., 300., 200., 1.5);
        let pitch = 52f64.to_radians();
        let tilt = perspective::Tilt::new(&level, [pitch.sin(), pitch.cos()], 0.);
        tilt.check();
    }

    #[test]
    fn a_tilted_building_stands_on_its_fill() {
        let rect = || rect_feature(0.0001, -0.0003, 0.0006, 0.0002, json!({"h": 0.001, "c": "#000"}));
        let walls = blocks(vec![rect()], json!({"fill-extrusion-vertical-gradient": false}));
        let mut ground = walls.clone();
        ground["layers"][1] =
            json!({"id": "b", "type": "fill", "source": "b", "paint": {"fill-color": "#000", "fill-antialias": false}});
        for (pitch, bearing, pixel_ratio, margin, height) in
            [(30., 0., 1., 0, 256), (60., 0., 1., 0, 256), (60., 130., 2., 0, 201), (45., -20., 1.5, 20, 256)]
        {
            let view = View { pixel_ratio, margin, height, ..camera_view([0.0002, 0.0], bearing) };
            let (standing, lying) = (tilted(&walls, view, pitch), tilted(&ground, view, pitch));
            assert!(differing(&lying, &vec![255; lying.len()], 130) > 20);
            let share = differing(&standing, &lying, 130);
            assert!(share <= 1, "{share} of 1000 pixels at {pitch} {bearing}");
            assert!(differing(&lying, &render_geojson(ground.clone(), view), 130) > 5, "it tilts");
        }
    }

    #[test]
    fn a_tilt_shows_the_nearest_surface_in_any_order() {
        let features = || -> Vec<_> {
            (0..5)
                .map(|i| {
                    let y = -0.0005 + 0.0002 * f64::from(i);
                    rect_feature(-0.0004, y, 0.0004, y + 0.0001, json!({"h": 20 + 15 * i, "c": format!("#{i}{i}8")}))
                })
                .collect()
        };
        let view = camera_view([0., 0.], 10.);
        let forward = tilted(&blocks(features(), json!({})), view, 55.);
        let backward = tilted(&blocks(features().into_iter().rev().collect(), json!({})), view, 55.);
        assert!(forward == backward);
        assert!(forward != render_geojson(blocks(features(), json!({})), view));
    }

    #[test]
    fn queries_find_the_surface_that_a_tilt_shows() {
        let low = rect_feature(-0.0003, 0.0001, 0.0003, 0.0004, json!({"h": 30, "c": "#00f"}));
        let tall = rect_feature(-0.0001, -0.0003, 0.0002, -0.0001, json!({"h": 60, "c": "#f00"}));
        for (pitch, deferred, shape) in
            [(40., false, "flat"), (60., true, "flat"), (60., false, "gabled"), (50., true, "dome")]
        {
            let mut style = blocks(vec![tall.clone(), low.clone()], json!({}));
            style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": shape});
            let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 20.)).unwrap();
            assert!(r.set_pitch(pitch));
            r.enable_feature_queries();
            if deferred {
                r.defer_feature_hits();
            }
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            let mut seen = [0; 3];
            for (i, px) in pixels.as_chunks::<4>().0.iter().enumerate().step_by(7) {
                let [x, y] = [i % 256, i / 256].map(|v| v as f64 + 0.5);
                let hits = index.query_json(&json!({"bounds": [x, y, x, y]}).to_string()).unwrap();
                let hits: Vec<serde_json::Value> = serde_json::from_str(&hits).unwrap();
                let (surface, expected) = match px {
                    [r, _, b, _] if r > b => (0, vec![60.]),
                    [r, _, b, _] if r < b => (1, vec![30.]),
                    _ => (2, vec![]),
                };
                seen[surface] += 1;
                let found: Vec<_> = hits.iter().map(|hit| hit["properties"]["h"].as_f64().unwrap()).collect();
                assert_eq!(found, expected, "{x} {y} {pitch} {shape}");
            }
            assert!(seen.iter().all(|&n| n > 100), "{seen:?}");
        }
    }

    #[test]
    fn a_tilt_cuts_buildings_that_reach_the_camera() {
        // The camera is 384 pixels away, and at this pitch half as high.
        let m_per_px = super::EARTH_CIRCUMFERENCE_M / (512. * 16.5f64.exp2());
        let camera = 384. * 60f64.to_radians().cos() * m_per_px;
        // South of the view, around the place below the camera.
        let around = |h: f64| rect_feature(-0.0004, -0.004, 0.0004, -0.0003, json!({"h": h, "c": "#00f"}));
        for shape in ["flat", "gabled", "dome"] {
            let draw = |h: f64| {
                let mut style = blocks(vec![around(h)], json!({}));
                style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": shape});
                tilted(&style, camera_view([0., 0.], 0.), 60.)
            };
            let share = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[2] > p[0]).count();
            assert!(share(&draw(0.5 * camera)) > 1000, "{shape}");
            // From inside, walls show only their backs, which are left out.
            assert_eq!(share(&draw(3. * camera)), 0, "{shape}");
        }
    }

    #[test]
    fn kept_shadows_match_new_ones_at_any_pitch() {
        let style = bridges(None);
        let mut r = Renderer::new(&style.to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
        let mut reused = 0;
        for (lng, bearing, pitch) in
            [(0., 0., 0.), (0., 0., 35.), (0.0001, 0., 35.), (0.0001, 25., 60.), (0.0001, 25., 0.), (0., 0., 0.)]
        {
            let view = camera_view([lng, 0.], bearing);
            let before = r.shadow_strips.borrow().clone();
            r.set_view(view);
            r.set_pitch(pitch);
            assert!(r.needs().is_empty());
            assert!(r.render().unwrap() == tilted(&style, view, pitch), "{lng} {bearing} {pitch}");
            reused += r.shadow_strips.borrow().shared(&before).1;
        }
        assert!(reused > 0);
    }

    #[test]
    fn map_tiles_do_not_tilt() {
        let style = bridges(None);
        let view = View { tiled: true, ..camera_view([0., 0.], 0.) };
        assert!(tilted(&style, view, 50.) == render_geojson(style.clone(), view));
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        assert!(!r.set_pitch(61.) && !r.set_pitch(-1.) && !r.set_pitch(f64::NAN));
    }

    #[test]
    fn translucent_perspective_blends_one_surface_per_pixel() {
        let features = || {
            (0..6)
                .map(|i| {
                    let x = 0.0002 + 0.0001 * i as f64;
                    rect_feature(x, -0.0003, x + 0.0002, 0.0003, json!({"h": 30 + 20 * i, "c": "#000"}))
                })
                .collect()
        };
        let dark = json!({"fill-extrusion-opacity": 0.5, "fill-extrusion-vertical-gradient": false});
        let mut style = blocks(features(), dark);
        style["light"] = json!({"intensity": 0});
        let picture = render_geojson(style, camera_view([0.0, 0.0], 0.0));
        let shades: std::collections::HashSet<_> = picture.as_chunks::<4>().0.iter().collect();
        assert_eq!(shades.len(), 2, "{shades:?}");
    }

    #[test]
    fn perspective_cuts_buildings_that_reach_the_camera() {
        let around = |h: f64, base: f64| {
            let props = json!({"h": h, "base": base, "c": "#f00"});
            render_geojson(
                blocks(vec![rect_feature(-0.0004, -0.0004, 0.0004, 0.0004, props)], json!({})),
                camera_view([0.0, 0.0], 0.0),
            )
        };
        let white = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[..3] == [255; 3]).count();
        assert_eq!(white(&around(2000.0, 1000.0)), 256 * 256);
        // The camera is inside. Every wall shows its back, which GL JS leaves out.
        assert_eq!(white(&around(2000.0, 0.0)), 256 * 256);
    }

    #[test]
    fn kept_perspective_matches_a_new_renderer() {
        let style = |taller: f64| {
            let mut style = town(taller);
            style["layers"][1]["layout"] = json!({});
            style
        };
        let mut r = Renderer::new(&style(0.0).to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let changed = style(60.0)["sources"]["b"]["data"]["features"][27].clone();
        r.update_geojson("b", &[changed], &[]).unwrap();
        for v in [camera_view([0.0, 0.0], 0.0), camera_view([0.0003, 0.0], 0.0), camera_view([0.0003, 0.0], 25.0)] {
            r.set_view(v);
            assert!(r.needs().is_empty());
            let kept = r.render().unwrap();
            assert_eq!(kept, render_geojson(style(60.0), v));
            assert_ne!(kept, render_geojson(style(60.0), View { tiled: true, ..v }));
        }
    }

    #[test]
    fn a_query_inside_one_tile_excludes_the_other_tiles_buffer() {
        let building = rect_feature(-0.0003, 0.0018, 0.0003, 0.0022, json!({"h":30,"c":"#f00"}));
        for shape in ["flat", "gabled"] {
            let mut style = blocks(vec![building.clone()], json!({}));
            style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
            for tiled in [false, true] {
                let view = View { tiled, ..camera_view([0., 0.002], 0.) };
                let mut r = Renderer::new(&style.to_string(), view).unwrap();
                r.enable_feature_queries();
                assert!(r.needs().is_empty());
                let pixels = r.render().unwrap();
                assert_eq!(pixels, render_geojson(style.clone(), view));
                let index = r.take_feature_index().unwrap();
                for x in [110., 140.] {
                    let q = json!({"bounds":[x,125.,x+5.,130.]});
                    let hits: Vec<serde_json::Value> =
                        serde_json::from_str(&index.query_json(&q.to_string()).unwrap()).unwrap();
                    assert_eq!(hits.len(), 1, "{tiled} {shape} {x} {hits:?}");
                }
            }
        }
    }

    #[test]
    fn a_raised_roof_near_a_tile_edge_has_one_direction() {
        // The buffer of the tile to the south cuts this building to a shape that is wider than long.
        let house = rect_feature(0.0014, 0.0003, 0.0018, 0.0008, json!({"h": 80, "c": "#8c9fb1"}));
        let mut style = blocks(vec![house], json!({}));
        style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": "gabled"});
        for tiled in [true, false] {
            let view = View { tiled, ..ortho_view([0.0016, 0.00055], 17.6, 200, 200) };
            let picture = render_geojson(style.clone(), view);
            for x in [70, 130] {
                let shades: std::collections::HashSet<_> =
                    (60..140).map(|y| &picture[(y * 200 + x) * 4..][..4]).collect();
                assert_eq!(shades.len(), 1, "column {x}, tiled {tiled}");
            }
        }
    }

    #[test]
    fn roofs_change_pitch_where_their_shape_does() {
        let ring = [[-20., -40.], [20., -40.], [20., 40.], [-20., 40.]];
        let frame = RoofFrame::compute(&ring, None);
        for (shape, p, expected) in crate::render::fill::ROOF_HEIGHTS {
            let roof = perspective::Roof { shape, frame, radial: None, eaves: 5., rise: 10., m_per_px: 1. };
            let height = (f64::from(roof.at(p).0) - 5.) / 10.;
            assert!((height - expected).abs() < 1e-5, "{shape:?} at {p:?}: {height}");
        }
    }

    #[test]
    fn roof_facets_cover_the_footprint_and_follow_its_heights() {
        let shapes = [
            RoofShape::Skillion,
            RoofShape::Gabled,
            RoofShape::Gambrel,
            RoofShape::Saltbox,
            RoofShape::Round,
            RoofShape::Hipped,
            RoofShape::HalfHipped,
            RoofShape::Mansard,
            RoofShape::Pyramidal,
            RoofShape::Dome,
        ];
        let box_ = vec![[10., 20.], [90., 30.], [84., 78.], [4., 68.]];
        // The centroid does not see every edge, so there are no radial faces.
        let hook = vec![[0., 0.], [90., 0.], [90., 90.], [70., 90.], [70., 8.], [0., 8.]];
        for ring in [box_, hook] {
            let area = |p: &[[f64; 2]]| {
                let next = p.iter().cycle().skip(1);
                p.iter().zip(next).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f64>() * 0.5
            };
            let (mut indices, mut cut) = (Vec::new(), earcut::Earcut::new());
            cut.earcut(ring.iter().copied(), &[], &mut indices);
            for shape in shapes {
                let radial = uses_radial_wedges(shape).then(|| RadialFootprint::from_ring(&ring)).flatten();
                let frame = RoofFrame::compute(&ring, None);
                let roof = perspective::Roof { shape, frame, radial, eaves: 5., rise: 20., m_per_px: 1. };
                let creases = roof.creases();
                let mut covered = 0.;
                for t in indices.as_chunks::<3>().0 {
                    roof.facets(t.map(|i: usize| ring[i]), &creases, &mut |part| {
                        covered += area(part).abs();
                        let n = part.len() as f64;
                        let middle = [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / n);
                        let mean = part.iter().map(|&p| f64::from(roof.at(p).0)).sum::<f64>() / n;
                        let miss = (f64::from(roof.at(middle).0) - mean).abs();
                        assert!(miss < if roof.curved() { 1. } else { 1e-3 }, "{shape:?}: {miss} at {middle:?}");
                    });
                }
                assert!((covered - area(&ring).abs()).abs() < 1e-3, "{shape:?}: {covered}");
            }
        }
    }

    #[test]
    fn hipped_roofs_and_their_walls_are_cut_only_where_they_bend() {
        // Two sides and both halves of two ends. The breaks of a mansard double them.
        for (shape, parts) in [(RoofShape::Hipped, 6), (RoofShape::HalfHipped, 6), (RoofShape::Mansard, 12)] {
            for ring in
                [[[10., 20.], [90., 30.], [84., 78.], [4., 68.]], [[20., 10.], [30., 90.], [78., 84.], [68., 4.]]]
            {
                let frame = RoofFrame::compute(&ring, None);
                let roof = perspective::Roof { shape, frame, radial: None, eaves: 5., rise: 20., m_per_px: 1. };
                let creases = roof.creases();
                let mut count = 0;
                creases.split(&ring, &mut |_| count += 1);
                assert_eq!(count, parts, "{shape:?}");
                // Walls in every direction through the roof.
                for i in 0..360 {
                    let (sin, cos) = (f64::from(i) * 0.5_f64).to_radians().sin_cos();
                    let off = f64::from(i * 7 % 50 - 25) * 0.7;
                    let [a, b] = [-60., 60.].map(|t| [47. + t * cos - off * sin, 49. + t * sin + off * cos]);
                    let at = |t: f64| roof.at(crate::render::roof::mix(a, b, t));
                    let inside = |t: f64| (at(t).0 - roof.eaves).abs() > 0.1;
                    let mut cuts = creases.cuts(a, b);
                    cuts.sort_by(f64::total_cmp);
                    // Only the center line, which also halves the ends, can cut where nothing bends.
                    let even = |t: f64| inside(t) && at(t - 1e-6).1 == at(t + 1e-6).1;
                    assert!(cuts.iter().filter(|&&t| even(t)).count() <= 1, "{shape:?}: wall {i}");
                    for k in 1..1000 {
                        let [s, t] = [k, k + 1].map(|k| f64::from(k) / 1001.);
                        if inside(s) && inside(t) && at(s).1 != at(t).1 {
                            assert!(cuts.iter().any(|c| (s..=t).contains(c)), "{shape:?}: a bend at {s} of wall {i}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn domes_are_cut_into_strips_within_each_face() {
        let ring = [[10., 20.], [90., 30.], [84., 78.], [4., 68.]];
        let frame = RoofFrame::compute(&ring, None);
        for (shape, strips) in [(RoofShape::Pyramidal, 1), (RoofShape::Dome, 8)] {
            let roof = perspective::Roof { shape, frame, radial: None, eaves: 5., rise: 20., m_per_px: 1. };
            let creases = roof.creases();
            let mut count = 0;
            creases.split(&ring, &mut |_| count += 1);
            assert_eq!(count, 4 * strips, "{shape:?}");
            // The face and the strip at a point, from its distance to the center along the two axes.
            let part = |[x, y]: [f64; 2]| {
                let d = [x - frame.center[0], y - frame.center[1]];
                let [a, b] = [(frame.u, frame.half_u), (frame.v, frame.half_v)]
                    .map(|(axis, half)| (d[0] * axis[0] + d[1] * axis[1]) / half);
                let along = a.abs() > b.abs();
                let t = if along { a } else { b };
                let strip = (t.abs().min(1.).asin() / std::f64::consts::FRAC_PI_2 * strips as f64) as usize;
                (along, t > 0., strip.min(strips - 1))
            };
            for i in 0..360 {
                let (sin, cos) = (f64::from(i) * 0.5_f64).to_radians().sin_cos();
                let off = f64::from(i * 7 % 50 - 25) * 0.7;
                let [a, b] = [-60., 60.].map(|t| [47. + t * cos - off * sin, 49. + t * sin + off * cos]);
                let at = |t: f64| part(crate::render::roof::mix(a, b, t));
                let mut cuts = creases.cuts(a, b);
                cuts.sort_by(f64::total_cmp);
                for &t in &cuts {
                    assert_ne!(at(t - 1e-7), at(t + 1e-7), "{shape:?}: no bend at {t} of wall {i}");
                }
                for ends in [0.].into_iter().chain(cuts).chain([1.]).collect::<Vec<_>>().windows(2) {
                    if ends[1] - ends[0] > 1e-6 {
                        assert_eq!(at(ends[0] + 3e-7), at(ends[1] - 3e-7), "{shape:?}: a missing bend of wall {i}");
                    }
                }
            }
        }
    }

    #[test]
    fn tiles_of_one_color_match_those_that_store_normals() {
        let shapes = ["gabled", "hipped", "mansard", "dome", "flat", "gambrel"];
        let mut houses: Vec<_> = (0..36)
            .map(|i| {
                let [x, y] = [i % 6, i / 6].map(|v| f64::from(v) * 0.0008 + 0.0003);
                let size = 0.0005 + f64::from(i % 5) * 0.0001;
                let props = json!({"h": 10 + i * 7 % 40, "c": "#c86d51", "shape": shapes[i as usize % 6]});
                rect_feature(x, y, x + size, y + size * 0.7, props)
            })
            .collect();
        let draw = |houses: &[serde_json::Value], opacity: f64, ao: f64| {
            let mut style = blocks(
                houses.to_vec(),
                json!({"fill-extrusion-opacity": opacity, "fill-extrusion-ambient-occlusion-ground-intensity": ao,
                    "fill-extrusion-ambient-occlusion-ground-radius": 4}),
            );
            style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": ["get", "shape"]});
            render_geojson(style, View::tile(16, 32768, 32767, 512))
        };
        houses[1]["properties"]["h"] = json!(60);
        let plain = [(1., 0.), (0.7, 0.), (1., 0.6)].map(|(opacity, ao)| draw(&houses, opacity, ao));
        let colors: std::collections::HashSet<_> = plain[0].as_chunks::<4>().0.iter().collect();
        assert!(colors.len() > 30, "{}", colors.len());
        // Hidden in a taller house. A second color makes the tile keep the normals.
        houses.insert(0, rect_feature(0.0013, 0.0004, 0.0014, 0.0005, json!({"h": 2, "c": "#00f", "shape": "flat"})));
        let mixed = [(1., 0.), (0.7, 0.), (1., 0.6)].map(|(opacity, ao)| draw(&houses, opacity, ao));
        assert!(plain == mixed);
    }

    #[test]
    fn a_shadow_climbs_a_sunlit_wall_and_leaves_its_top_lit() {
        let paint = json!({"fill-extrusion-vertical-gradient": false});
        let house = rect_feature(0.0003, 0.0003, 0.0007, 0.0007, json!({"h": 60, "c": "#ccc"}));
        let front = |h: f64, base: f64| {
            rect_feature(0.0001, -0.0001, 0.0005, 0.0001, json!({"h": h, "base": base, "c": "#ccc"}))
        };
        let draw = |features: Vec<serde_json::Value>, paint: &serde_json::Value| {
            let mut style = blocks(features, paint.clone());
            style["light"] = json!({"anchor": "map", "position": [1.15, 180, 45], "intensity": 0.6,
                "shadow-intensity": 1.0});
            render_geojson(style, View { zoom: 17.0, ..camera_view([0.0, -0.0003], 0.0) })
        };
        let column = |px: &[u8]| (0..256).map(|y| px[(y * 256 + 218) * 4]).collect::<Vec<_>>();
        let alone = column(&draw(vec![house.clone()], &paint));
        let shaded = column(&draw(vec![house.clone(), front(40.0, 0.0)], &paint));
        // The wall faces south, so it has one shade between the roof and the ground.
        let foot = alone.iter().rposition(|&v| v != 255).unwrap();
        let wall: Vec<_> = (0..=foot).rev().take_while(|&y| alone[y] == alone[foot]).collect();
        let dark = wall.iter().take_while(|&&y| shaded[y] < alone[y]).count();
        assert!(wall[dark + 1..].iter().all(|&y| shaded[y] == alone[y]), "one edge");
        // The gap is 22 m, so the light over the 40 m block meets the wall 18 m above the ground. The foot is
        // 112 pixels from the center, and the wall leans out by 8% up to there.
        assert!((8..=10).contains(&dark), "{dark} of {}", wall.len());
        let occlusion = json!({"fill-extrusion-vertical-gradient": false,
            "fill-extrusion-ambient-occlusion-wall-intensity": 1.0,
            "fill-extrusion-ambient-occlusion-wall-radius": 20.0});
        let foot = column(&draw(vec![house], &occlusion));
        assert!(foot.iter().zip(&alone).all(|(a, b)| a <= b));
        assert!(foot.iter().zip(&alone).any(|(a, b)| a < b), "the foot of the wall is darker");
    }

    #[test]
    fn a_partial_redraw_of_perspective_buildings_matches_a_new_renderer() {
        let mut style = town(0.0);
        style["layers"][1]["layout"]["fill-extrusion-rounded-corner-distance"] = json!(4);
        style["layers"][1]["paint"]["fill-extrusion-ambient-occlusion-wall-intensity"] = json!(0.6);
        let marker = |x: f64| rect_feature(x, 0.0021, x + 0.0004, 0.0025, json!({}));
        let with = |x: f64| {
            let mut style = style.clone();
            let mut f = marker(x);
            f["id"] = json!(1);
            style["sources"]["m"] = json!({"type": "geojson", "data": {"type": "FeatureCollection", "features": [f]}});
            style["layers"]
                .as_array_mut()
                .unwrap()
                .insert(1, json!({"id": "m", "type": "fill", "source": "m", "paint": {"fill-color": "#f00"}}));
            style
        };
        let view = View { zoom: 15.6, ..camera_view([0.0, 0.0], 20.0) };
        let mut r = Renderer::new(&with(0.0021).to_string(), view).unwrap();
        for x in [0.0021, 0.0019, 0.0012] {
            let mut f = marker(x);
            f["id"] = json!(1);
            r.update_geojson("m", &[f], &[]).unwrap();
            assert!(r.needs().is_empty());
            assert_eq!(r.render().unwrap(), render_geojson(with(x), view), "{x}");
        }
    }

    /// Buildings of many heights with bridges between them, which cast long shadows.
    fn bridges(changed: Option<usize>) -> serde_json::Value {
        let features = (0..120usize)
            .map(|i| {
                let (x, y) = ((i % 12) as f64 * 0.0006 - 0.0036, (i / 12) as f64 * 0.0007 - 0.0035);
                let h = 8. + (i * 37 % 60) as f64 + if changed == Some(i) { 45. } else { 0. };
                let base = if i % 5 == 2 { h * 0.6 } else { 0. };
                let mut f = rect_feature(x, y, x + 0.0004, y + 0.0003, json!({"h": h, "base": base, "c": "#cba"}));
                f["id"] = json!(i + 1);
                f
            })
            .collect();
        let mut style = blocks(
            features,
            json!({"fill-extrusion-ambient-occlusion-ground-intensity": 0.7,
                "fill-extrusion-ambient-occlusion-ground-radius": 9}),
        );
        style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": "gabled"});
        style["light"] = json!({"anchor": "map", "position": [1.15, 220, 62], "shadow-intensity": 0.8});
        style
    }

    #[test]
    fn kept_shadows_match_new_ones_wherever_the_view_was_before() {
        let base = camera_view([0.0, 0.0], 0.0);
        let mut r = Renderer::new(&bridges(None).to_string(), base).unwrap();
        let mut changed = None;
        let steps = [(0.0, 0.0, 16.5, 0.0), (0.0004, 0.0, 16.5, 0.0), (0.0008, 0.0003, 16.5, 0.0)]
            .into_iter()
            .chain([(0.0008, 0.0021, 16.5, 0.0), (0.0008, 0.0021, 16.6, 0.0), (0.0001, 0.0012, 17.2, 0.0)])
            .chain([(0.0001, 0.0012, 17.2, 33.0), (-0.0022, -0.0012, 15.7, 33.0), (0.0, 0.0, 16.5, 0.0)]);
        for (i, (x, y, zoom, bearing)) in steps.enumerate() {
            let view = View { center: [x, y], zoom, bearing, ..base };
            r.set_view(view);
            assert!(r.needs().is_empty());
            assert!(r.render().unwrap() == render_geojson(bridges(changed), view), "view {i}");
            let next = 47 + i;
            let mut features = vec![bridges(Some(next))["sources"]["b"]["data"]["features"][next].clone()];
            if let Some(last) = changed {
                features.push(bridges(None)["sources"]["b"]["data"]["features"][last].clone());
            }
            r.update_geojson("b", &features, &[]).unwrap();
            changed = Some(next);
            assert!(r.needs().is_empty());
            assert!(r.render().unwrap() == render_geojson(bridges(changed), view), "edit {i}");
        }
    }

    #[test]
    fn an_edit_and_a_small_move_leave_other_strips_alone() {
        let view = View { width: 700, height: 500, ..camera_view([0.0, 0.0], 0.0) };
        let mut r = Renderer::new(&bridges(None).to_string(), view).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let (first, _) = r.shadow_strips.borrow().shared(&Default::default());
        assert!(first > 6, "{first}");
        let before = r.shadow_strips.take();
        *r.shadow_strips.borrow_mut() = before.clone();
        let feature = bridges(Some(66))["sources"]["b"]["data"]["features"][66].clone();
        r.update_geojson("b", &[feature], &[]).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let (all, shared) = r.shadow_strips.borrow().shared(&before);
        assert!(shared < all && shared * 2 >= all, "{shared} of {all} after an edit");
        // The strips that were rebuilt have room, and the others are rebuilt once.
        r.set_view(View { center: [0.00001, 0.0], ..view });
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let before = r.shadow_strips.borrow().clone();
        r.set_view(View { center: [0.00004, 0.00002], zoom: 16.52, ..view });
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let (all, shared) = r.shadow_strips.borrow().shared(&before);
        assert!(shared + 1 >= all, "{shared} of {all} after a move");
        r.set_keep_buckets(false);
        r.render().unwrap();
        assert_eq!(r.shadow_strips.borrow().shared(&before), (0, 0));
    }

    #[test]
    fn a_square_roof_keeps_its_direction_in_every_view() {
        let ring = [[0., 0.], [20., 0.], [20., 20.], [0., 20.]];
        for deg in 0..360 {
            let (s, c) = (f64::from(deg) + 0.3).to_radians().sin_cos();
            let turned = ring.map(|[x, y]| [x * c - y * s + 1234.5, x * s + y * c + 987.6]);
            let v = RoofFrame::compute(&turned, None).v;
            assert!(v[0] * c + v[1] * s < -0.999, "{deg}: {v:?}");
        }
    }

    fn projected(method: &str, params: &[(&str, f64)], [x, y]: [f64; 2], units: f64, bearing: f64) -> ProjectedView {
        let half = units * 128.;
        ProjectedView {
            projjson: test_crs::projected(method, test_crs::WGS84, params),
            bbox: [x - half, y - half, x + half, y + half],
            bearing,
            width: 256,
            height: 256,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        }
    }

    fn render_projected(style: &serde_json::Value, view: &ProjectedView) -> Vec<u8> {
        let mut r = Renderer::new(&style.to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
        r.set_projected_view(view).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap()
    }

    /// How many of 1000 pixels differ by more than `by`.
    fn differing(a: &[u8], b: &[u8], by: u8) -> usize {
        let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > by)).count() * 1000 / a.len()
    }

    #[test]
    fn buildings_of_a_transverse_mercator_far_from_its_meridian_only_turn() {
        // The projection keeps angles, and turns north by more than 8 degrees here.
        let (lng, lat) = (10., 60.);
        let house = |x: f64, y: f64, h: f64, deg: f64| {
            let f = rect_feature(lng + x, lat + y, lng + x + 0.0008, lat + y + 0.0003, json!({"h": h, "c": "#cba"}));
            let mut f = f;
            f["properties"]["d"] = json!(deg);
            f
        };
        let mut style = blocks(
            vec![house(-0.0014, 0.0002, 30., 0.), house(0.0004, 0.0001, 12., 90.), house(-0.0004, -0.0006, 20., 40.)],
            json!({"fill-extrusion-ambient-occlusion-ground-intensity": 0.7,
                "fill-extrusion-ambient-occlusion-ground-radius": 9}),
        );
        style["layers"][1]["layout"] =
            json!({"fill-extrusion-roof-shape": "gabled", "fill-extrusion-roof-direction": ["get", "d"]});
        style["light"] = json!({"anchor": "viewport", "position": [1.15, 220, 50], "shadow-intensity": 0.8});
        let params = [("Scale factor at natural origin", 1.)];
        let crs =
            crate::projection::Projection::parse(&test_crs::projected("Transverse Mercator", test_crs::WGS84, &params));
        let crs = crs.unwrap();
        let ([x, y], north) = (crs.forward(lng, lat), crs.forward(lng, lat + 0.001));
        let turn = (north[0] - x).atan2(north[1] - y).to_degrees();
        assert!(turn.abs() > 8., "{turn}");
        // The scale of Web Mercator there, against that of the ellipsoid.
        let apart = (north[0] - x).hypot(north[1] - y) / 0.001;
        let mercator_apart = |v: f64| (crate::tile::mercator_y(v) - crate::tile::mercator_y(v + 0.001)) / 0.001;
        let units = apart / mercator_apart(lat) / (512. * 16.5f64.exp2());
        let picture = render_projected(&style, &projected("Transverse Mercator", &params, [x, y], units, turn));
        let mercator = render_geojson(style, View { ..camera_view([lng, lat], 0.0) });
        let share = differing(&picture, &mercator, 12);
        assert!(share <= 15, "{share} of 1000 pixels");
    }

    #[test]
    fn projected_tiles_join() {
        let params = [("Longitude of natural origin", -2.), ("Scale factor at natural origin", 0.9996)];
        let style = bridges(None);
        let tile = |x: f64, width: u32| {
            let view = projected("Transverse Mercator", &params, [x, 0.], 0.85, 0.);
            let half = 0.85 * f64::from(width) / 2.;
            let bbox = [x - half, view.bbox[1], x + half, view.bbox[3]];
            render_projected(&style, &ProjectedView { bbox, width, tiled: true, ..view })
        };
        let (left, right) = (tile(222_600. - 0.85 * 128., 256), tile(222_600. + 0.85 * 128., 256));
        let joined: Vec<u8> = left.chunks(1024).zip(right.chunks(1024)).flat_map(|(a, b)| [a, b].concat()).collect();
        let whole = tile(222_600., 512);
        assert!(differing(&whole, &vec![255; whole.len()], 8) > 300);
        // The shadows of each tile start at its own pixels, which moves their edges by a part of a pixel.
        let share = differing(&joined, &whole, 40);
        assert_eq!(share, 0);
    }

    #[test]
    fn kept_shadows_of_projected_views_match_new_ones() {
        let params = [("Longitude of natural origin", -2.), ("Scale factor at natural origin", 0.9996)];
        let style = bridges(None);
        let mut r = Renderer::new(&style.to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
        let mut reused = 0;
        for (dx, dy, units, bearing) in [
            (0., 0., 0.85, 0.),
            (30., 0., 0.85, 0.),
            (30., 12., 0.85, 21.),
            (30., 12., 0.7, 21.),
            (-160., 90., 1.5, 0.),
            (0., 0., 0.85, 0.),
        ] {
            let view = projected("Transverse Mercator", &params, [222_600. + dx, dy], units, bearing);
            let before = r.shadow_strips.borrow().clone();
            r.set_projected_view(&view).unwrap();
            assert!(r.needs().is_empty());
            assert!(r.render().unwrap() == render_projected(&style, &view), "{dx} {dy} {units} {bearing}");
            reused += r.shadow_strips.borrow().shared(&before).1;
        }
        assert!(reused > 0);
    }

    #[test]
    fn heatmap_margin_and_horizontal_jump_do_not_grow_shadow_strips_unboundedly() {
        let mut style = bridges(None);
        style["sources"]["pts"] = json!({
            "type": "geojson",
            "data": {"type": "FeatureCollection", "features": []}
        });
        style["layers"].as_array_mut().unwrap().push(json!({
            "id": "heat",
            "type": "heatmap",
            "source": "pts"
        }));
        let base = View { margin: 16, ..camera_view([0.0, 0.0], 0.0) };
        let mut r = Renderer::new(&style.to_string(), base).unwrap();
        assert!(r.needs().is_empty());
        r.render().unwrap();
        let initial_slots = r.shadow_strips.borrow().slot_count();
        assert!(initial_slots > 0);

        // Jump horizontally at the same zoom/latitude with a building at the destination:
        // a full frame with margin must not be misclassified as a partial dirty-rect repaint.
        let mut style2 = style.clone();
        style2["sources"]["b"]["data"]["features"].as_array_mut().unwrap().push(rect_feature(
            2.0,
            0.0,
            2.0005,
            0.0005,
            json!({"h": 25.0, "c": "#cba"}),
        ));
        let mut r2 = Renderer::new(&style2.to_string(), base).unwrap();
        r2.render().unwrap();
        r2.set_view(View { center: [2.00025, 0.00025], ..base });
        r2.render().unwrap();
        let after_jump_slots = r2.shadow_strips.borrow().slot_count();
        assert!(after_jump_slots <= initial_slots * 2 + 4, "slots grew to {after_jump_slots} (was {initial_slots})");
    }

    #[test]
    fn shadow_strips_are_cleared_on_empty_view_layer_removal_and_style_switch() {
        let view = camera_view([0.0, 0.0], 0.0);
        let style = bridges(None);
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.render().unwrap();
        assert!(r.shadow_strips.borrow().slot_count() > 0);

        // Panning to an empty ocean drops the layer's cached strips.
        r.set_view(View { center: [10.0, 10.0], ..view });
        r.render().unwrap();
        assert_eq!(r.shadow_strips.borrow().slot_count(), 0);

        // Repopulate, then remove the extrusion layer via style edit.
        r.set_view(view);
        r.render().unwrap();
        assert!(r.shadow_strips.borrow().slot_count() > 0);
        let ext_id = style["layers"][1]["id"].as_str().unwrap();
        r.apply_layer_edits([crate::LayerEdit::remove_layer(ext_id)]).unwrap();
        assert_eq!(r.shadow_strips.borrow().slot_count(), 0);

        // Repopulate, then replace style with one that has no extrusion layers.
        r.set_style(&style.to_string()).unwrap();
        r.render().unwrap();
        assert!(r.shadow_strips.borrow().slot_count() > 0);
        let plain = r#"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background"}]}"#;
        r.set_style(plain).unwrap();
        assert_eq!(r.shadow_strips.borrow().slot_count(), 0);
    }

    #[test]
    fn ao_emitter_and_ray_bounds_do_not_overflow_on_huge_coordinates() {
        let ao_win = super::RoofWindow { x0: 4, y0: 6, x1: 20, y1: 18 };
        let mut emitter = super::AoEmitter::Indexed {
            buf: vec![0; 16 * 12],
            palette: vec![0.25, 0.75],
            weak_rows: vec![(usize::MAX, 0); 12],
        };
        let code = emitter.code_for(0.25, [-1e15, -1e15, 1e15, 1e15], (0.0, 0.0), ao_win);
        assert_eq!(code, 1);
        let super::AoEmitter::Indexed { weak_rows, .. } = &emitter else { panic!("expected indexed emitter") };
        assert!(weak_rows.iter().all(|&(lo, hi)| lo == 0 && hi == 16));

        // Near-zero slope must not overflow 32-bit isize bounds.
        assert_eq!(super::ray_step_bounds(0, 1e-8, 256, 1000), (0, 256));
        assert_eq!(super::ray_step_bounds(0, -1e-8, 256, 1000), (0, 256));
    }
}
