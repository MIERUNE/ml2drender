//! The shapes of roofs: their faces, the frame that they are fitted to, and the height and slope at a point.
use super::*;

pub(super) fn uses_radial_wedges(shape: RoofShape) -> bool {
    matches!(shape, RoofShape::Pyramidal | RoofShape::Dome)
}

/// One star-shaped radial wedge `(center, v0, v1)` from a footprint's centroid to one outer edge.
/// For any point `p` inside the wedge, writing `p - center = a*(v0 - c) + b*(v1 - c)` yields the
/// exact radial fraction `t = a + b` in `[0, 1]` and constant gradient `grad_t = (dt/dx, dt/dy)`.
#[derive(Clone, Copy)]
pub(super) struct RadialWedge {
    /// Edge vector `e0 = v0 - center`.
    pub(super) e0: [f64; 2],
    /// Edge vector `e1 = v1 - center`.
    pub(super) e1: [f64; 2],
    /// `1 / cross(e0, e1)` (positive when oriented CCW in y-down screen coordinates).
    inv_det: f64,
    /// Constant gradient `(dt/dx, dt/dy)` in pixel units inside this wedge.
    pub(super) grad_t: [f64; 2],
}

#[derive(Clone)]
pub(in crate::render) struct RadialFootprint {
    pub(super) center: [f64; 2],
    pub(super) wedges: Vec<RadialWedge>,
}

impl RadialFootprint {
    /// Build a radial decomposition around the area-weighted centroid of `outer` if every edge
    /// faces strictly outward from the centroid (i.e. star-shaped with respect to the centroid).
    pub(in crate::render) fn from_ring(outer: &[[f64; 2]]) -> Option<Self> {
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
    pub(in crate::render) fn eval(&self, p: [f64; 2]) -> Option<(f64, [f64; 2])> {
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

/// What a sloped roof leaves in each visible pixel.
pub(super) enum Slopes<'a> {
    /// For shadows and patterns, which change the light later. Empty if all roofs are flat.
    Normals(&'a mut [[f32; 3]]),
    /// The color, for one paint without them. Most pixels repeat the last normal.
    Colors { buf: &'a mut [[u8; 4]], light: &'a LightParams, paint: &'a RoofPaint, last: ([f32; 3], [u8; 4]) },
}

impl Slopes<'_> {
    #[cfg(simd)]
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Normals(buf) if buf.is_empty())
    }

    #[inline(always)]
    pub(super) fn set(&mut self, i: usize, normal: [f32; 3]) {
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
pub(super) enum RoofFace {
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
    pub(super) fn pixel_rows(
        &self,
        bounds: (f64, f64, usize, usize),
        mut flush: impl FnMut(usize, [(usize, usize); 3]),
    ) {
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
pub(super) fn append_faces(out: &mut Vec<RoofFace>, points: &[[f64; 2]], indices: &[[u32; 3]]) {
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

#[derive(Clone, Copy, Default)]
pub(super) struct RoofFrame {
    pub(super) center: [f64; 2],
    /// Unit descent axis (perpendicular to ridge for gabled/round/saltbox).
    pub(super) u: [f64; 2],
    /// Unit ridge axis.
    pub(super) v: [f64; 2],
    pub(super) half_u: f64,
    pub(super) half_v: f64,
}

impl RoofFrame {
    pub(super) fn compute(pts: &[[f64; 2]], explicit_dir: Option<f64>) -> Self {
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

/// What the heights of a roof follow besides its footprint.
#[derive(Clone, Copy)]
pub(super) struct Raised {
    pub(super) shape: RoofShape,
    pub(super) height: f32,
    pub(super) base: f32,
    pub(super) roof_height: Option<f64>,
    pub(super) direction: Option<f64>,
}

impl Raised {
    /// `at` is a point of the footprint in tile units.
    pub(super) fn new(b: &Building, ctx: &Ctx, tile: &crate::render::RenderTile, at: [f64; 2]) -> Self {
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
    pub(super) fn over(
        &self,
        outer: &[[f64; 2]],
        bearing_deg: f64,
        m_per_px: f64,
    ) -> (RoofFrame, f32, Option<RadialFootprint>) {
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

pub(super) fn eval_pitched_roof(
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
