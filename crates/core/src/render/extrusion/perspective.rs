//! Roofs and walls in camera space, with a straight-down fast path at zero pitch.
//! Which surface hides which depends on the camera, so this needs a depth buffer. It is allocated on
//! the first such layer of a frame and shared by the later ones, as in GL JS.
use super::{
    Ctx, Layer, LightParams, RadialFootprint, Raised, RoofFrame, RoofShape, Target, TileFeatures, eval_pitched_roof,
    meters_per_pixel, num, raster,
};
use crate::expression::style::Paint;
use crate::render::fill::Buildings;
use crate::render::{EXTENT, dummy_tile};

use super::field::{Field, Grid};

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

/// A raised roof above output pixels.
pub(super) struct Roof {
    pub(super) shape: RoofShape,
    pub(super) frame: RoofFrame,
    pub(super) radial: Option<RadialFootprint>,
    pub(super) eaves: f32,
    pub(super) rise: f32,
    pub(super) m_per_px: f64,
}

/// The value of `a * x + b * y + c`.
fn side([a, b, c]: [f64; 3], [x, y]: Point) -> f64 {
    a * x + b * y + c
}

fn mix(a: Point, b: Point, t: f64) -> Point {
    [0, 1].map(|k| a[k] + (b[k] - a[k]) * t)
}

/// The corners of a convex polygon.
#[derive(Clone, Copy)]
struct Part {
    points: [Point; MAX_CORNERS],
    len: usize,
}

/// The creases of a roof run in up to four directions, and a part has at most two sides along each of
/// them besides the three of the triangle.
const MAX_CORNERS: usize = 16;

impl Part {
    fn new(points: &[Point]) -> Self {
        let mut part = Self { points: [[0.; 2]; MAX_CORNERS], len: 0 };
        points.iter().for_each(|&p| part.push(p));
        part
    }

    fn push(&mut self, p: Point) {
        if self.len < MAX_CORNERS {
            self.points[self.len] = p;
            self.len += 1;
        }
    }

    fn all(&self) -> &[Point] {
        &self.points[..self.len]
    }
}

/// Emit the parts of a convex polygon between the lines.
fn split(polygon: &[Point], mut lines: &[[f64; 3]], emit: &mut impl FnMut(&[Point])) {
    while let Some((&line, rest)) = lines.split_first() {
        lines = rest;
        let (mut below, mut above) = (false, false);
        for &p in polygon {
            let d = side(line, p);
            below |= d <= -1e-9;
            above |= d >= 1e-9;
        }
        if !(below && above) {
            continue;
        }
        let (mut left, mut right) = (Part::new(&[]), Part::new(&[]));
        for (i, &p) in polygon.iter().enumerate() {
            let d = side(line, p);
            if d <= 0. {
                left.push(p);
            }
            if d >= 0. {
                right.push(p);
            }
            let q = polygon[(i + 1) % polygon.len()];
            let e = side(line, q);
            if d * e < 0. {
                let cut = mix(p, q, d / (d - e));
                left.push(cut);
                right.push(cut);
            }
        }
        split(left.all(), lines, emit);
        split(right.all(), lines, emit);
        return;
    }
    if polygon.len() > 2 {
        emit(polygon);
    }
}

/// The strips of a curved profile from its ridge to the eaves.
const STRIPS: usize = 8;

impl Roof {
    pub(super) fn curved(&self) -> bool {
        matches!(self.shape, RoofShape::Round | RoofShape::Dome)
    }

    pub(super) fn at(&self, p: Point) -> (f32, [f32; 3]) {
        eval_pitched_roof(self.shape, self.frame, self.radial.as_ref(), p, self.eaves, self.rise, self.m_per_px)
    }

    /// Where the roof bends, apart from radial faces. Curves are cut into strips.
    pub(super) fn creases(&self) -> Vec<[f64; 3]> {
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
            RoofShape::Gabled | RoofShape::Gambrel => out.push(line(1., 0., 0.)),
            RoofShape::Saltbox => out.push(line(1., 0., 0.3 * half_u)),
            RoofShape::Round => {
                out.push(line(1., 0., 0.));
                out.extend((1..STRIPS).flat_map(|i| [-1., 1.].map(|s| line(1., 0., s * bend(i) * half_u))));
            }
            RoofShape::Hipped | RoofShape::HalfHipped | RoofShape::Mansard => {
                let along = half_v >= half_u;
                let ridge = (half_v - half_u).abs();
                let line = |long: f64, short: f64, c| if along { line(short, long, c) } else { line(long, short, c) };
                out.push(line(0., 1., 0.));
                for s in [-1., 1.] {
                    out.extend([-1., 1.].map(|t| line(s, t, -ridge)));
                }
            }
            RoofShape::Pyramidal | RoofShape::Dome if self.radial.is_none() => {
                out.extend([-1., 1.].map(|s| line(1. / half_u, s / half_v, 0.)));
                if self.shape == RoofShape::Dome {
                    for i in 1..STRIPS {
                        out.extend([-1., 1.].map(|s| line(1., 0., s * bend(i) * half_u)));
                        out.extend([-1., 1.].map(|s| line(0., 1., s * bend(i) * half_v)));
                    }
                }
            }
            RoofShape::Pyramidal | RoofShape::Dome => {}
        }
        out
    }

    /// Cut a triangle of the footprint into convex parts that are flat, or nearly flat on a curve.
    pub(super) fn facets(&self, triangle: [Point; 3], creases: &[[f64; 3]], emit: &mut impl FnMut(&[Point])) {
        let Some(radial) = &self.radial else { return split(&triangle, creases, emit) };
        let c = radial.center;
        for wedge in &radial.wedges {
            // Zero on the two sides and positive between them.
            let through = |[x, y]: Point, s: f64| [-y * s, x * s, (y * c[0] - x * c[1]) * s];
            let sides = [through(wedge.e0, 1.), through(wedge.e1, -1.)];
            let mut lines = Vec::new();
            if self.shape == RoofShape::Dome {
                let [x, y] = wedge.grad_t;
                lines.extend((1..STRIPS).map(|i| {
                    let t = (std::f64::consts::FRAC_PI_2 * i as f64 / STRIPS as f64).sin();
                    [x, y, -x * c[0] - y * c[1] - t]
                }));
            }
            split(&triangle, &sides, &mut |part| {
                let middle = [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / part.len() as f64);
                if sides.iter().all(|&s| side(s, middle) > 0.) {
                    split(part, &lines, emit);
                }
            });
        }
    }
}

struct Canvas<'a> {
    target: &'a mut Target,
    /// Of the nearest surface in the clip, with alpha 0 where there is none. Unused by opaque layers.
    colors: Vec<[u8; 4]>,
}

impl Canvas<'_> {
    /// `depth` is one over the distance to the camera.
    #[inline(always)]
    fn put(&mut self, x: usize, y: usize, depth: f32, rgb: impl FnOnce() -> [u8; 3]) {
        let i = y * self.target.w + x;
        let nearest = self.target.depth[i];
        if depth < nearest || !self.target.visible(i) {
            return;
        }
        if self.colors.is_empty() {
            let [r, g, b] = rgb();
            self.target.px[i] = [r, g, b, 255];
        } else {
            let [x0, y0, x1, _] = self.target.clip;
            let color = &mut self.colors[(y - y0) * (x1 - x0) + x - x0];
            // Of two surfaces in one place, GL JS blends the first.
            if depth == nearest && color[3] != 0 {
                return;
            }
            let [r, g, b] = rgb();
            *color = [r, g, b, 255];
        }
        self.target.depth[i] = depth;
    }

    /// `put` for pixels from `from` to `to` that share a depth and a color.
    fn put_run(&mut self, y: usize, from: usize, to: usize, depth: f32, [r, g, b]: [u8; 3]) {
        if self.target.cull {
            return (from..to).for_each(|x| self.put(x, y, depth, || [r, g, b]));
        }
        let color = u32::from_ne_bytes([r, g, b, 255]);
        let row = y * self.target.w;
        let depths = &mut self.target.depth[row + from..row + to];
        // Without branches, so that the loops become vector instructions.
        if self.colors.is_empty() {
            for (px, nearest) in self.target.px[row + from..row + to].iter_mut().zip(depths) {
                let nearer = depth >= *nearest;
                *px = (if nearer { color } else { u32::from_ne_bytes(*px) }).to_ne_bytes();
                *nearest = if nearer { depth } else { *nearest };
            }
        } else {
            let [x0, y0, x1, _] = self.target.clip;
            let row = (y - y0) * (x1 - x0);
            for (px, nearest) in self.colors[row + from - x0..row + to - x0].iter_mut().zip(depths) {
                let old = u32::from_ne_bytes(*px);
                let nearer = (depth > *nearest) | ((depth == *nearest) & (old == 0));
                *px = (if nearer { color } else { old }).to_ne_bytes();
                *nearest = if nearer { depth } else { *nearest };
            }
        }
    }
}

/// A corner: the output pixel, one over the distance, and how far up the wall it is over that distance.
type Corner = [f64; 4];

/// The change of corner value `k` per pixel to the right, per pixel down, and the value at pixel 0, 0.
fn plane([a, b, c]: &[Corner; 3], k: usize) -> [f64; 3] {
    let ([ux, uy], [vx, vy]) = ([b[0] - a[0], b[1] - a[1]], [c[0] - a[0], c[1] - a[1]]);
    let (u, v, area) = (b[k] - a[k], c[k] - a[k], ux * vy - uy * vx);
    let (dx, dy) = ((u * vy - v * uy) / area, (v * ux - u * vx) / area);
    [dx, dy, a[k] - a[0] * dx - a[1] * dy]
}

fn winding([a, b, c]: &[Corner; 3]) -> bool {
    (b[0] - a[0]) * (c[1] - a[1]) > (c[0] - a[0]) * (b[1] - a[1])
}

fn depth_range(tri: &[Corner; 3]) -> [f64; 2] {
    let [a, b, c] = tri.map(|p| p[2]);
    [a.min(b).min(c), a.max(b).max(c)]
}

fn round(rgb: [f32; 3]) -> [u8; 3] {
    // Colors are not negative, so this rounds like `round`, which Wasm has no instruction for.
    rgb.map(|c| (c * 255. + 0.5) as u8)
}

/// GL JS leaves out walls where a tile cut the footprint.
fn on_boundary([a, b]: [[f64; 2]; 2]) -> bool {
    (0..2).any(|k| a[k] == b[k] && !(0. ..=EXTENT).contains(&a[k]))
}

fn entirely_outside(ring: &[[f64; 2]]) -> bool {
    (0..2).any(|k| ring.iter().all(|p| p[k] < 0.) || ring.iter().all(|p| p[k] > EXTENT))
}

/// Input vertices store the flat ground pixel, height in pixels and a wall varying.
/// Interpolate reciprocal camera depth and varying / depth in screen space.
struct Lens<'a> {
    pitch: Option<&'a crate::pitch::Camera>,
    center: Point,
    focal: f64,
    near: f64,
}

impl Lens<'_> {
    fn triangle(&self, points: [Corner; 3], mut emit: impl FnMut([Corner; 3])) {
        let project = |[x, y, w, v]: Corner| {
            let scale = self.focal / w;
            [x * scale + self.center[0], y * scale + self.center[1], 1. / w, v / w]
        };
        if let Some(c) = self.pitch {
            let tri = points.map(|[x, y, z, v]| {
                let dy = y - c.focus[1];
                [x - c.focus[0], dy * c.cos - z * c.sin, self.focal - dy * c.sin - z * c.cos, v]
            });
            crate::pitch::clip_near(tri, self.near, |tri| emit(tri.map(project)));
        } else {
            // Straight-down panels were already cut horizontally at the near plane.
            emit(points.map(|[x, y, z, v]| project([x - self.center[0], y - self.center[1], self.focal - z, v])));
        }
    }

    /// Invert the camera rotation for map-anchored shadow and roof sampling.
    fn position(&self, [x, y]: Point, w: f64) -> (Point, f64) {
        let scale = w / self.focal;
        let (x, y, z) = ((x - self.center[0]) * scale, (y - self.center[1]) * scale, self.focal - w);
        if let Some(c) = self.pitch {
            ([x + c.focus[0], y * c.cos + z * c.sin + c.focus[1]], z * c.cos - y * c.sin)
        } else {
            ([x + self.center[0], y + self.center[1]], z)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    light: &LightParams,
    opacity: f32,
    shadows: Option<(&Field, &Grid)>,
) {
    let [x0, y0, x1, y1] = target.clip;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    if target.depth.is_empty() {
        target.depth = vec![0.; target.w * target.h];
    }
    let clip = target.clip;
    let colors = if opacity < 1. { vec![[0; 4]; (x1 - x0) * (y1 - y0)] } else { Vec::new() };
    let mut canvas = Canvas { target, colors };

    let t = ctx.transform;
    let pitch = t.pitch.as_deref();
    let center = pitch.map_or_else(|| t.pixel_size().map(|v| v as f64 * 0.5), |c| c.center);
    let height_px = pitch.map_or_else(|| t.viewport_height_px(), |c| c.size[1] as f64);
    // The vertical field of view and the near plane of GL JS.
    let (focal, near) = (1.5 * height_px, height_px / 50.);
    let lens = Lens { pitch, center, focal, near };
    let eye = pitch.map_or(center, |c| [c.focus[0], c.focus[1] + focal * c.sin]);
    // GL JS measures heights on the mean sphere.
    let px_per_m = super::EARTH_CIRCUMFERENCE_M / (std::f64::consts::TAU * 6_371_008.8) / meters_per_pixel(ctx);
    let gradient = ctx.paint(layer, Paint::FillExtrusionVerticalGradient, None, &dummy_tile()).is_truthy();
    let up = light.up();
    let wall_ao = num(&ctx.paint(layer, Paint::FillExtrusionAmbientOcclusionWallIntensity, None, &dummy_tile()));
    let ao_reach = num(&ctx.paint(layer, Paint::FillExtrusionAmbientOcclusionWallRadius, None, &dummy_tile()));
    let wall_ao = if ao_reach > 0. { wall_ao.clamp(0., 1.) as f32 } else { 0. };
    let ao_reach = ao_reach as f32;
    let m_per_px = meters_per_pixel(ctx);
    let (mut screen, mut placed) = (Vec::new(), None);

    buildings.visit(|i, building| {
        let tile = &tiles[i].tile;
        if placed.as_ref().is_none_or(|&(of, _)| of != i) {
            placed = Some((i, super::tile_to_screen(layer, ctx, tile)));
        }
        let Some((_, to_screen)) = &placed else { return };
        let distance = |z: f64| focal - z * px_per_m;
        let (top, bottom) = (distance(building.height), distance(building.base));
        if pitch.is_none() && bottom <= near {
            return;
        }
        let at = |p: [f64; 2], w: f64| {
            let s = focal / w;
            [(p[0] - center[0]) * s + center[0], (p[1] - center[1]) * s + center[1]]
        };
        let sunlit = round(light.surface(building.roof, up, 1., 0.));
        for footprint in building.footprints() {
            if entirely_outside(&footprint.points[..footprint.ring_lens[0]]) {
                continue;
            }
            screen.clear();
            screen.extend(footprint.points.iter().map(|&p| to_screen(p)));
            // Without triangles, it leaves the map.
            if super::off_map(ctx, &screen) || t.is_projected() && building.is_area() && footprint.triangles.is_empty()
            {
                continue;
            }
            if pitch.is_none() {
                // It leans away from the center from its base to its top, or up to the camera.
                let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
                for &p in &screen {
                    for [x, y] in [at(p, bottom), at(p, top.max(near))] {
                        bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x), bounds[3].max(y)];
                    }
                }
                if bounds[0] > x1 as f64 || bounds[1] > y1 as f64 || bounds[2] < x0 as f64 || bounds[3] < y0 as f64 {
                    continue;
                }
            }
            let roof = (building.is_area() && building.shape != RoofShape::Flat).then(|| {
                let outer = &screen[..footprint.ring_lens[0]];
                let (frame, eaves, radial) =
                    Raised::new(building, ctx, tile, footprint.points[0]).over(outer, t.bearing_deg, m_per_px);
                Roof { shape: building.shape, frame, radial, eaves, rise: building.height as f32 - eaves, m_per_px }
            });
            let roof = roof.filter(|roof| roof.rise > 1e-4);
            let creases = roof.as_ref().map(Roof::creases).unwrap_or_default();
            if (roof.is_some() && top > near || pitch.is_some()) && building.is_area() {
                let mut facet = |part: &[Point]| {
                    let middle = [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / part.len() as f64);
                    // A slope is up to half a cell of rise away from the stored heights, which would dot it.
                    let cell_m = shadows.map_or(0., |(_, g)| m_per_px * g.scale) as f32;
                    let slope = |n: [f32; 3]| (light.facing(n), 0.5 * cell_m * n[0].hypot(n[1]) / n[2].max(0.1));
                    let plain = match &roof {
                        None => Some((up, 0.)),
                        Some(r) if !r.curved() => Some(slope(r.at(middle).1)),
                        Some(_) => None,
                    };
                    let corner = |p: Point| {
                        let h = roof.as_ref().map_or(building.height, |r| f64::from(r.at(p).0));
                        [p[0], p[1], h * px_per_m, 0.]
                    };
                    let first = corner(part[0]);
                    for edge in part[1..].windows(2) {
                        let vertices = [first, corner(edge[0]), corner(edge[1])];
                        lens.triangle(vertices, |tri| {
                            // The camera can be below a raised roof. Its underside is open.
                            if pitch.is_some() && winding(&vertices) != winding(&tri) {
                                return;
                            }
                            let Some(setup) = raster::Setup::new(clip, tri.map(|c| [c[0], c[1]])) else { return };
                            let depth = plane(&tri, 2);
                            let range = depth_range(&tri);
                            setup.runs(|y, from, to| {
                                let cy = y as f64 + 0.5;
                                for x in from..to {
                                    let cx = x as f64 + 0.5;
                                    let q = (depth[0] * cx + depth[1] * cy + depth[2]).clamp(range[0], range[1]);
                                    canvas.put(x, y, q as f32, || {
                                        if roof.is_none() && shadows.is_none() {
                                            return sunlit;
                                        }
                                        let (p, height) = lens.position([cx, cy], 1. / q);
                                        let (facing, lift) =
                                            plain.unwrap_or_else(|| slope(roof.as_ref().unwrap().at(p).1));
                                        let z = height / px_per_m;
                                        let shadow = shadows.map_or(0., |(f, g)| f.shadow(g, p, z as f32 + lift));
                                        round(light.surface(building.roof, facing, 1., shadow))
                                    });
                                }
                            });
                        });
                    }
                };
                for triangle in footprint.triangles.as_chunks::<3>().0 {
                    let points = triangle.map(|i| screen[i as usize]);
                    if let Some(roof) = &roof {
                        roof.facets(points, &creases, &mut facet);
                    } else {
                        facet(&points);
                    }
                }
            } else if top > near && building.is_area() {
                let depth = (1. / top) as f32;
                for triangle in footprint.triangles.as_chunks::<3>().0 {
                    let Some(setup) = raster::Setup::new(clip, triangle.map(|i| at(screen[i as usize], top))) else {
                        continue;
                    };
                    setup.runs(|y, from, to| {
                        let Some((f, g)) = shadows else { return canvas.put_run(y, from, to, depth, sunlit) };
                        for x in from..to {
                            canvas.put(x, y, depth, || {
                                let (p, _) = lens.position([x as f64 + 0.5, y as f64 + 0.5], top);
                                let shadow = f.shadow(g, p, building.height as f32);
                                if shadow == 0. { sunlit } else { round(light.surface(building.roof, up, 1., shadow)) }
                            });
                        }
                    });
                }
            }
            if building.height <= building.base {
                continue;
            }
            // Cut walls that reach the camera at the near plane.
            let base_px = building.base * px_per_m;
            let height_px = building.height * px_per_m;
            let upper = if pitch.is_some() { height_px } else { height_px.min(focal - near) };
            let share = (upper - base_px) / (height_px - base_px);
            let steep = (building.height / 150.).sqrt() as f32;
            let least = 0.98 - 0.28 * light.intensity;
            let [low, high] = [0., 1.].map(|v| ((v + building.base as f32) * steep).clamp(least, 1.));
            let mut start = 0;
            for (k, &len) in footprint.ring_lens.iter().enumerate() {
                let (ring, points) = (&footprint.points[start..start + len], &screen[start..start + len]);
                start += len;
                if entirely_outside(ring) {
                    continue;
                }
                let turn = if building.is_area() && super::clockwise(ring) != (k == 0) { -1. } else { 1. };
                // A line has no wall from its end to its start.
                let walls = if building.is_area() { len } else { len - 1 };
                for i in 0..walls {
                    let j = (i + 1) % len;
                    let (a, b) = (points[i], points[j]);
                    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                    let length = dx.hypot(dy);
                    if length == 0. || on_boundary([ring[i], ring[j]]) {
                        continue;
                    }
                    let normal = [dy / length * turn, -dx / length * turn];
                    // The camera sees only the front of a wall.
                    if normal[0] * (eye[0] - a[0]) + normal[1] * (eye[1] - a[1]) <= 0. {
                        continue;
                    }
                    let facing = light.facing([normal[0] as f32, normal[1] as f32, 0.]);
                    // GL JS darkens no walls that run straight north, by their encoded normal.
                    let graded = gradient && ring[i][0] != ring[j][0];
                    let [from, to] = if graded { [low, high] } else { [1.; 2] };
                    let [from, to] = [from, to].map(|v| light.surface(building.wall, facing, v, 0.));
                    let flat = (from == to).then(|| round(from));
                    // How much of the light remains with a shadow and near the ground.
                    let shares = light.shares(building.wall.map(|v| f32::from(v) / 255.), facing);
                    let shadows = shadows.filter(|_| facing > 0.);
                    let dim = |rgb: [f32; 3], p: Point, z: f32| {
                        let shadow = shadows.map_or(0., |(f, g)| {
                            // Read outside of the wall.
                            let away = 0.75 * g.scale;
                            f.shadow(g, [p[0] + normal[0] * away, p[1] + normal[1] * away], z) * light.shadow_intensity
                        });
                        let ao = if wall_ao > 0. { wall_ao * (1. - z / ao_reach).max(0.) } else { 0. };
                        if shadow == 0. && ao == 0. {
                            return rgb;
                        }
                        let [ambient, direct] = shares;
                        std::array::from_fn(|c| {
                            let left = ambient[c] * (1. - ao) + direct[c] * (1. - shadow);
                            (rgb[c] * left / (ambient[c] + direct[c]).max(1e-6)).max(light.darkest(c))
                        })
                    };
                    let plain = shadows.is_none() && wall_ao == 0.;
                    let corner = |p: Point, z: f64, up: f64| [p[0], p[1], z, up];
                    let mut panel = |a: Point, b: Point, [upper_a, upper_b]: [[f64; 2]; 2]| {
                        let quad = [
                            corner(a, base_px, 0.),
                            corner(b, base_px, 0.),
                            corner(b, upper_b[0], upper_b[1]),
                            corner(a, upper_a[0], upper_a[1]),
                        ];

                        for tri in [[quad[0], quad[1], quad[2]], [quad[0], quad[2], quad[3]]] {
                            lens.triangle(tri, |tri| {
                                let Some(setup) = raster::Setup::new(clip, tri.map(|c| [c[0], c[1]])) else { return };
                                let range = depth_range(&tri);
                                let (depth, rise) = (plane(&tri, 2), plane(&tri, 3));
                                setup.runs(|y, left, right| {
                                    let cy = y as f64 + 0.5;
                                    let [d, r] = [depth, rise].map(|p| p[1] * cy + p[2]);
                                    for x in left..right {
                                        let cx = x as f64 + 0.5;
                                        let q = (depth[0] * cx + d).clamp(range[0], range[1]);
                                        canvas.put(x, y, q as f32, || {
                                            if let Some(flat) = flat.filter(|_| plain) {
                                                return flat;
                                            }
                                            let v = ((rise[0] * cx + r) / q).clamp(0., 1.);
                                            let rgb = [0, 1, 2].map(|c| from[c] + (to[c] - from[c]) * v as f32);
                                            if plain {
                                                return round(rgb);
                                            }
                                            let z = building.base + (building.height - building.base) * v;
                                            round(dim(rgb, lens.position([cx, cy], 1. / q).0, z as f32))
                                        });
                                    }
                                });
                            });
                        }
                    };
                    let Some(roof) = &roof else {
                        panel(a, b, [[upper, share]; 2]);
                        continue;
                    };
                    // The wall ends at the roof, which can bend above it.
                    let mut cuts: Vec<f64> = creases
                        .iter()
                        .filter_map(|&line| {
                            let (d, e) = (side(line, a), side(line, b));
                            (d * e < 0.).then(|| d / (d - e))
                        })
                        .collect();
                    // Around a courtyard, a radial roof can bend anywhere.
                    if roof.radial.is_some() && k != 0 {
                        cuts.extend((1..STRIPS).map(|i| i as f64 / STRIPS as f64));
                    }
                    cuts.sort_unstable_by(f64::total_cmp);
                    let rim = |p: Point| {
                        // The distance to a radial roof can miss 1 at the edge by its rounding.
                        let z = if roof.radial.is_some() && k == 0 { roof.eaves } else { roof.at(p).0 };
                        let z = (f64::from(z) * px_per_m).clamp(base_px, upper);
                        [z, (z - base_px) / (height_px - base_px)]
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
    });

    let Canvas { target, colors } = canvas;
    for (row, y) in colors.chunks_exact(x1 - x0).zip(y0..) {
        let pixels = &mut target.px[y * target.w + x0..][..x1 - x0];
        // The four-pixel groups leave a tail.
        let tail = if cfg!(simd) { row.len() / 4 * 4 } else { 0 };
        #[cfg(simd)]
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            use fearless_simd::{f32x4, prelude::*, u32x4};
            let splat = |v| f32x4::splat(simd, v);
            for (dest, group) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(row.as_chunks::<4>().0) {
                if *group == [[0; 4]; 4] {
                    continue;
                }
                let source = u32x4::from_slice(simd, &group.map(u32::from_le_bytes));
                let [r, g, b] = [0, 8, 16].map(|shift| {
                    let channel = ((source >> shift) & u32x4::splat(simd, 255)).to_float::<f32x4<_>>();
                    channel / splat(255.) * splat(opacity)
                });
                let keep = !source.simd_eq(u32x4::splat(simd, 0));
                crate::render::simd::blend(simd, dest, [r, g, b, splat(opacity)], keep);
            }
        });
        for (px, &[r, g, b, a]) in pixels.iter_mut().zip(row).skip(tail) {
            if a != 0 {
                let [r, g, b] = [r, g, b].map(|c| f32::from(c) / 255. * opacity);
                *px = raster::blend_pixel(*px, [r, g, b, opacity]);
            }
        }
    }
}
