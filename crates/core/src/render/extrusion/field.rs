//! Sunlight around buildings, held on the map instead of on the output.
//!
//! The rows of the grid run across the sunlight, so light falls from each row to the next by the same
//! height and no ray has to be traced. A cell holds the height below which it is dark. Ground, walls and
//! roofs compare their own height with it. Nothing here depends on the position of the camera, so a moved
//! view reads the same cells.
use super::{
    AoStrengths, Casters, Column, Ctx, FeatureShape, Layer, LightParams, Raised, Roof, RoofFace, RoofWindow,
    ShadowColumns, TileFeatures, append_faces, compute_ground_ao_window, rasterize_roof, repeated,
};
use crate::hash::FxHasher;
use crate::render::EXTENT;
use crate::render::fill::Buildings;
use std::{hash::Hasher, ops::Range, sync::Arc};

type Point = [f64; 2];

/// Dark up to nowhere.
const LIT: f32 = -1e6;
/// The highest building has at most this many steps of the stored heights.
const STEPS: f64 = 30_000.;

/// The way from the world and from output pixels to cells.
#[derive(Clone, Copy)]
pub(super) struct Grid {
    /// Cells across the world, or per unit of the CRS of a projected output.
    size: f64,
    /// Across the sunlight and along it, from the axes of the map: right and down where nothing turns it.
    across: Point,
    down: Point,
    /// The same from output pixels.
    origin: Point,
    x: Point,
    y: Point,
    /// Output pixels per cell.
    pub(super) scale: f64,
    /// Clockwise from north, or from the y axis of a CRS, to the top of the grid.
    turn_deg: f64,
}

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

impl Grid {
    fn new(ctx: &Ctx, light: &LightParams) -> Self {
        let t = ctx.transform;
        let (sin, cos) = light.azimuth_deg.to_radians().sin_cos();
        let (down, across) = ([-sin, cos], [cos, sin]);
        if let Some(warp) = t.warp() {
            // The same light everywhere on the map, so its azimuth counts from the y axis of the CRS.
            let [start, right, below] = warp.pixels_to_crs().map(|[x, y]| [x, -y]);
            let pixels_per_unit = (right[0] * below[1] - right[1] * below[0]).abs().sqrt().recip();
            // In the same octaves of the zoom as below.
            let turn = 512. * warp.css_pixel(0.);
            let size = (pixels_per_unit / t.pixel_ratio * turn).log2().round().exp2() * t.pixel_ratio / turn;
            let row = |axis: Point| [right, below].map(|v| dot(axis, v) * size);
            let origin = [across, down].map(|axis| dot(axis, start) * size);
            let (x, y) = (row(across), row(down));
            return Self {
                size,
                across,
                down,
                origin,
                x,
                y,
                scale: pixels_per_unit / size,
                turn_deg: light.azimuth_deg,
            };
        }
        // About a pixel per cell, in octaves so that a zoom gesture keeps the grid.
        let level = t.world_size.log2().round();
        let size = level.exp2() * t.pixel_ratio;
        let scale = t.world_size * t.pixel_ratio / size;
        let [sx, sy] = light.shadow_xy;
        let (x, y) = ([sy / scale, -sx / scale], [sx / scale, sy / scale]);
        let (middle, screen) = (t.center.map(|v| v / t.world_size * size), t.world_to_screen(t.center));
        let origin = [dot(across, middle) - dot(x, screen), dot(down, middle) - dot(y, screen)];
        Self { size, across, down, origin, x, y, scale, turn_deg: light.azimuth_deg }
    }

    fn at(&self, p: Point) -> Point {
        [dot(self.x, p) + self.origin[0], dot(self.y, p) + self.origin[1]]
    }

    /// From a position where the world has a size of 1, or from the x and the negated y of a CRS.
    fn cell_of_world(&self, p: Point) -> Point {
        let p = p.map(|v| v * self.size);
        [dot(self.across, p), dot(self.down, p)]
    }
}

/// Strips of cells along the sunlight. A strip depends on no other one, so a view that moves only adds some.
pub(super) struct Field {
    /// Keep the choice of shadow representation consistent at strip boundaries.
    opacity: Option<f32>,
    /// The width of a strip is a power of two.
    shift: u32,
    /// Metres that sunlight falls from row to row.
    drop: f32,
    /// Metres per step of the stored heights.
    step: f32,
    first: i64,
    strips: Vec<Option<Arc<Strip>>>,
}

struct Strip {
    y0: i64,
    y1: i64,
    /// Cells per row, one of them shared with the next strip.
    width: usize,
    /// The top of what stands on the ground, or negative.
    solid: Vec<i16>,
    /// Uniform casters use the compact height field. Mixed casters keep their individual weights.
    rays: Option<Rays>,
    /// All is dark below.
    dark: Vec<i16>,
    /// All is dark between these heights, below raised structures. Empty without such.
    band: Vec<[i16; 2]>,
    /// Shadow and remaining ambient light on the ground, continued one cell below buildings.
    ground: Vec<[u8; 2]>,
    causes: Vec<Cause>,
}

/// A footprint that changes the rows from `top` to `bottom` of a strip.
#[derive(Clone, Copy)]
struct Cause {
    top: i64,
    bottom: i64,
    /// Of all that the cells depend on.
    hash: u64,
    raised: bool,
}

/// The rows whose causes decide what the rows of `range` hold. The dark intervals below raised structures
/// merge on their way, so those before the range count too when others carry them on.
fn origin(causes: &[Cause], [mut top, bottom]: [i64; 2]) -> [i64; 2] {
    if causes.iter().any(|c| c.raised) {
        while let Some(c) = causes.iter().find(|c| c.raised && c.top < top && c.bottom >= top) {
            top = c.top;
        }
    }
    [top, bottom]
}

/// In any order, because the highest surface wins in any order.
fn combined(causes: &[Cause], range: [i64; 2]) -> u64 {
    let [top, bottom] = origin(causes, range);
    let all = causes.iter().filter(|c| c.bottom >= top && c.top <= bottom);
    all.fold(0, |sum, c| sum.wrapping_add(c.hash))
}

/// The strips of the last frame, by layer. They show the same as new ones, whatever was drawn before.
#[derive(Clone, Default)]
pub(crate) struct Kept(Vec<KeptLayer>);

/// Extrusion layers with kept strips.
const MAX_LAYERS: usize = 4;

#[derive(Clone)]
struct KeptLayer {
    id: String,
    key: u64,
    first: i64,
    strips: Vec<Option<Arc<Strip>>>,
}

pub(super) struct Ao {
    pub(super) intensity: f32,
    pub(super) radius_m: f64,
}

struct Shapes {
    shapes: Vec<FeatureShape>,
    points: Vec<Point>,
    triangles: Vec<u32>,
    /// Of the outer ring in `points`, of all points and of `triangles`, by shape.
    ranges: Vec<[Range<usize>; 3]>,
    raised: Vec<Raised>,
    turn_deg: f64,
    m_per_cell: f64,
    hashes: Vec<u64>,
    /// Filled for the shapes that a strip needs, like their frames.
    faces: Vec<RoofFace>,
}

/// The rows that a convex polygon has between two columns.
fn rows(polygon: &[Point], left: f64, right: f64) -> Option<[f64; 2]> {
    let mut out = [f64::INFINITY, f64::NEG_INFINITY];
    let mut add = |y: f64| out = [out[0].min(y), out[1].max(y)];
    for (i, a) in polygon.iter().enumerate() {
        let b = polygon[(i + 1) % polygon.len()];
        if (left..=right).contains(&a[0]) {
            add(a[1]);
        }
        for x in [left, right] {
            if (a[0] < x) != (b[0] < x) {
                add(a[1] + (b[1] - a[1]) * (x - a[0]) / (b[0] - a[0]));
            }
        }
    }
    (out[0] <= out[1]).then_some(out)
}

/// The field for the output pixels of `area`, and the way to it. A `partial` frame keeps the strips beside it.
#[allow(clippy::too_many_arguments)]
pub(super) fn field(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    light: &LightParams,
    ao: &Ao,
    m_per_px: f64,
    partial: bool,
    area: impl Fn(f64) -> [Point; 2],
) -> Option<(Field, Grid)> {
    let grid = Grid::new(ctx, light);
    // The scale of the map changes with the latitude. Small steps keep the cells while a view moves.
    let m_per_cell = ((m_per_px * grid.scale).log2() * 1024.).round() / 1024.;
    let m_per_cell = m_per_cell.exp2();
    let casts = light.casts_shadows();
    let mut shapes = collect(layer, ctx, tiles, buildings, &grid, m_per_cell);
    let max_height = shapes.shapes.iter().fold(0f32, |v, s| v.max(s.height));
    if max_height <= 0. {
        return None;
    }
    let step = (f64::from(max_height) / STEPS).log2().ceil().exp2();
    let ao_cells = if ao.intensity > 0. { (ao.radius_m / m_per_cell) as f32 } else { 0. };
    let pad = (ao_cells.ceil() as usize).min(super::MAX_PAD_PX);
    // Occlusion from beyond the padding depends on where a strip starts.
    let store = ctx.shadow_strips.filter(|_| ctx.keep_buckets && ao_cells <= super::MAX_PAD_PX as f32);

    let opacity = if casts { super::shadow_opacity(shapes.shapes.iter()) } else { Some(1.) };
    let mut key = FxHasher::default();
    key.write_u32(opacity.unwrap_or(-1.).to_bits());
    for v in [grid.size, grid.turn_deg, light.tan_polar, m_per_cell, step, ao.radius_m] {
        key.write_u64(v.to_bits());
    }
    key.write_u32(ao.intensity.to_bits());
    key.write_u8(u8::from(casts));
    key.write_u64(ctx.transform.crs_key().unwrap_or(0));
    let key = key.finish();

    let polygon = if let Some(camera) = &ctx.transform.pitch {
        camera.receivers()
    } else {
        let [lo, hi] = area(f64::from(max_height));
        [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]], lo]
    }
    .map(|p| grid.at(p));
    let shift = (4 * pad).next_power_of_two().trailing_zeros().clamp(6, 9);
    let width = f64::from(1u32 << shift);
    let across = polygon.map(|p| p[0]);
    let first = ((across.into_iter().fold(f64::INFINITY, f64::min) - 2.) / width).floor() as i64;
    let last = ((across.into_iter().fold(f64::NEG_INFINITY, f64::max) + 2.) / width).floor() as i64;
    let count = (last - first + 1) as usize;

    let reach = |h: f32| if casts { f64::from(h) / m_per_cell * light.tan_polar } else { 0. };
    let mut causes = vec![Vec::new(); count];
    for (i, (shape, &hash)) in shapes.shapes.iter().zip(&shapes.hashes).enumerate() {
        let [left, top, right, bottom] = shape.bbox;
        let beside = pad as f64 + 2.;
        let cause = Cause {
            top: (top - beside).floor() as i64,
            bottom: (bottom + reach(shape.height) + beside).ceil() as i64,
            hash,
            raised: shape.base > 0.01 && shape.height > shape.base,
        };
        let from = ((left - beside) / width).floor() as i64 - first;
        let to = ((right + beside) / width).floor() as i64 - first;
        for s in from.max(0)..=to.min(count as i64 - 1) {
            causes[s as usize].push((i, cause));
        }
    }

    let mut old = store.and_then(|store| {
        let mut layers = store.borrow_mut();
        let i = layers.0.iter().position(|k| k.id == layer.id())?;
        Some(layers.0.remove(i)).filter(|k| k.key == key)
    });
    let mut field = Field {
        opacity,
        shift,
        drop: (m_per_cell / light.tan_polar.max(1e-6)) as f32,
        step: step as f32,
        first,
        strips: Vec::with_capacity(count),
    };
    for (s, touching) in (first..=last).zip(causes) {
        let left = s as f64 * width;
        let Some([a, b]) = rows(&polygon, left - 2., left + width + 2.) else {
            field.strips.push(None);
            continue;
        };
        let (mut y0, mut y1) = (a.floor() as i64 - 2, b.ceil() as i64 + 2);
        if store.is_none() {
            // A one-shot image never reuses lit rows. Include neighbors for
            // bilinear sampling and for continuing the ground under an edge.
            let mut start = y1;
            let mut end = y0;
            for (_, cause) in &touching {
                start = start.min(cause.top - 2);
                end = end.max(cause.bottom + 2);
            }
            y0 = y0.max(start);
            y1 = y1.min(end);
            if y0 >= y1 {
                field.strips.push(None);
                continue;
            }
        }
        let (indices, causes): (Vec<_>, Vec<_>) = touching.into_iter().unzip();
        if let Some(old) = &old {
            let kept = usize::try_from(s - old.first).ok().and_then(|i| old.strips.get(i)).and_then(Option::as_ref);
            if let Some(kept) = kept.filter(|k| k.y0 <= y0 && k.y1 >= y1)
                && combined(&kept.causes, [y0, y1]) == combined(&causes, [y0, y1])
            {
                field.strips.push(Some(kept.clone()));
                continue;
            }
            // A view that moves gets room to move in. A single picture does not pay for it.
            (y0, y1) = (y0 - 64, y1 + 64);
            if let Some(kept) = kept.filter(|_| partial) {
                (y0, y1) = (y0.min(kept.y0), y1.max(kept.y1));
            }
        }
        let [top, bottom] = origin(&causes, [y0, y1]);
        let needed = |c: &Cause| c.bottom >= top && c.top <= bottom;
        let indices: Vec<_> = indices.into_iter().zip(&causes).filter(|(_, c)| needed(c)).map(|(i, _)| i).collect();
        for &i in &indices {
            shapes.prepare(i);
        }
        let mut strip = build(&shapes, &indices, light, ao, m_per_cell, ao_cells, pad, &field, left as i64, [y0, y1]);
        if store.is_some() {
            strip.causes = causes.into_iter().filter(needed).collect();
        }
        field.strips.push(Some(Arc::new(strip)));
    }
    if let Some(store) = store {
        let mut kept = KeptLayer { id: layer.id().to_string(), key, first, strips: field.strips.clone() };
        if let Some(old) = old.as_mut().filter(|_| partial) {
            // The next whole frame needs what this one did not look at.
            let end = (last + 1).max(old.first + old.strips.len() as i64);
            kept.first = first.min(old.first);
            kept.strips = (kept.first..end)
                .map(|s| {
                    let in_ = |first: i64, strips: &[Option<Arc<Strip>>]| {
                        usize::try_from(s - first).ok().and_then(|i| strips.get(i).cloned()).flatten()
                    };
                    in_(first, &field.strips).or_else(|| in_(old.first, &old.strips))
                })
                .collect();
        }
        let layers = &mut store.borrow_mut().0;
        layers.truncate(MAX_LAYERS - 1);
        layers.insert(0, kept);
    }
    Some((field, grid))
}

fn collect(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    grid: &Grid,
    m_per_cell: f64,
) -> Shapes {
    let mut out = Shapes {
        shapes: Vec::new(),
        points: Vec::new(),
        triangles: Vec::new(),
        ranges: Vec::new(),
        raised: Vec::new(),
        turn_deg: grid.turn_deg,
        m_per_cell,
        hashes: Vec::new(),
        faces: Vec::new(),
    };
    let mut of_tile = None::<(usize, _, _)>;
    buildings.visit(|i, b| {
        if !b.is_area() {
            return;
        }
        let tile = &tiles[i].tile;
        let id = tile.canonical;
        if of_tile.as_ref().is_none_or(|&(of, ..)| of != i) {
            let tr = ctx.translate(layer, "fill-extrusion", tile);
            of_tile = Some((i, tr.map(|v| v / ctx.transform.world_size), super::tile_to_crs(ctx, tile, tr)));
        }
        let Some((_, shift, to_crs)) = &of_tile else { return };
        let tiles_across = f64::from(id.z).exp2();
        // Exact, so a tile puts its buildings at the same place in every view.
        let corner = [f64::from(id.x) + f64::from(tile.wrap) * tiles_across, f64::from(id.y)];
        let mut building = FxHasher::default();
        for v in [b.height, b.base, b.roof_height.unwrap_or(-1.), b.roof_direction.unwrap_or(-1e9)] {
            building.write_u64(v.to_bits());
        }
        building.write_u8(b.shape as u8);
        building.write_u32(b.opacity.to_bits());
        for v in corner.iter().chain(shift) {
            building.write_u64(v.to_bits());
        }
        building.write_u8(id.z);
        // The zoom of a tile decides how closely its projection is approximated.
        building.write_u8(to_crs.as_ref().map_or(0, |_| tile.overscaled_z));
        for footprint in b.footprints() {
            let outer = footprint.ring_lens[0];
            if footprint.triangles.is_empty() || repeated(tiles, i, &footprint.points[..outer]) {
                continue;
            }
            let mut hash = building;
            let (start, first) = (out.points.len(), out.triangles.len());
            let mut bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            out.points.extend(footprint.points.iter().map(|p| {
                hash.write_u64(p[0].to_bits());
                hash.write_u64(p[1].to_bits());
                let p = grid.cell_of_world(match to_crs {
                    Some(to_crs) => {
                        let [x, y] = to_crs(*p);
                        [x, -y]
                    }
                    None => [0, 1].map(|k| (corner[k] + p[k] / EXTENT) / tiles_across + shift[k]),
                });
                bbox = [bbox[0].min(p[0]), bbox[1].min(p[1]), bbox[2].max(p[0]), bbox[3].max(p[1])];
                p
            }));
            if super::off_map(ctx, &out.points[start..]) {
                out.points.truncate(start);
                continue;
            }
            for &len in footprint.ring_lens {
                hash.write_usize(len);
            }
            out.triangles.extend_from_slice(footprint.triangles);
            out.shapes.push(FeatureShape {
                faces: 0..0,
                bbox,
                height: b.height as f32,
                base: b.base as f32,
                opacity: b.opacity,
                color: b.roof,
                roof: Roof::horizontal(b.height),
            });
            out.ranges.push([start..start + outer, start..out.points.len(), first..out.triangles.len()]);
            out.raised.push(Raised::new(b, ctx, tile, footprint.points[0]));
            out.hashes.push(mixed(hash.finish()));
        }
    });
    out
}

/// Hashes are added up, so every bit has to depend on all others.
fn mixed(mut h: u64) -> u64 {
    h = (h ^ (h >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    h = (h ^ (h >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

impl Shapes {
    fn prepare(&mut self, i: usize) {
        if self.shapes[i].faces.is_empty() {
            let [outer, points, triangles] = self.ranges[i].clone();
            let first = self.faces.len();
            append_faces(&mut self.faces, &self.points[points], self.triangles[triangles].as_chunks::<3>().0);
            let shape = &mut self.shapes[i];
            shape.faces = first..self.faces.len();
            shape.roof = self.raised[i].over(&self.points[outer], self.turn_deg, self.m_per_cell);
        }
    }
}

/// The rows `y0..y1` of a strip under the shapes of `indices`.
#[allow(clippy::too_many_arguments)]
fn build(
    Shapes { shapes, faces, .. }: &Shapes,
    indices: &[usize],
    light: &LightParams,
    ao: &Ao,
    m_per_cell: f64,
    ao_cells: f32,
    pad: usize,
    field: &Field,
    left: i64,
    [y0, y1]: [i64; 2],
) -> Strip {
    let casts = light.casts_shadows();
    let elevated = indices.iter().any(|&i| shapes[i].base > 0.01 && shapes[i].height > shapes[i].base);
    let width = (1usize << field.shift) + 1;
    // One more cell on each side continues the ground below buildings.
    let side = pad.max(1);
    let w = width + 2 * side;
    let x0 = left as f64 - side as f64;
    // What casts a shadow into the strip stands before its first row.
    let first = if casts { indices.iter().fold(y0, |y, &i| y.min(shapes[i].bbox[1].floor() as i64)) } else { y0 };
    let before = ((y0 - first) as usize).max(side);
    let top_row = y0 - before as i64;
    let h = (y1 - top_row) as usize + side;
    let n = w * h;
    let mut solid = vec![-1f32; n];
    let opacity = field.opacity;
    let mut columns = ShadowColumns::for_shadows(n, casts, elevated, opacity);
    let mut emitters = if ao_cells > 0. { vec![0f32; n] } else { Vec::new() };
    let nothing = RoofWindow { x0: 0, y0: 0, x1: 0, y1: 0 };
    let all = RoofWindow { x0: 0, y0: 0, x1: w, y1: h };
    let mut strengths = AoStrengths::default();
    for &id in indices {
        let shape = &shapes[id];
        let strength = if ao_cells > 0. {
            let strength = shape.ground_ao(ao.intensity, ao.radius_m);
            // Nearly equal strengths would count as one, depending on what else is in the strip.
            (strength * 1024.).round() / 1024.
        } else {
            0.
        };
        strengths.include(strength);
        rasterize_roof(
            shapes,
            &faces[shape.faces.clone()],
            nothing,
            all,
            strength,
            m_per_cell,
            (x0, top_row as f64, w, h),
            &mut solid,
            columns.as_mut(),
            &mut emitters,
            &mut [],
            &mut [],
            &mut [],
            id as u32,
        );
    }
    let around = RoofWindow { x0: side - 1, y0: before - 1, x1: side + width + 1, y1: h - side + 1 };
    let ambient = if strengths.peak > 0. {
        compute_ground_ao_window(emitters, w, h, ao_cells, around, strengths)
    } else {
        Vec::new()
    };

    let cells = width * (y1 - y0) as usize;
    let mut rays = columns.as_mut().and_then(|c| c.weighted.take()).map(|casters| Rays {
        heads: vec![Column::default(); cells],
        rows: vec![0; casters.0.len()],
        casters,
    });
    let mut active = if rays.is_some() { vec![Column::default(); w] } else { Vec::new() };
    let uniform = casts && rays.is_none();
    let bands = uniform && elevated;
    let alpha = opacity.unwrap_or(1.);
    let mut out = Strip {
        y0,
        y1,
        width,
        solid: if casts { vec![0; cells] } else { Vec::new() },
        rays: None,
        dark: if uniform { vec![0; cells] } else { Vec::new() },
        band: if bands { vec![[0; 2]; cells] } else { Vec::new() },
        ground: vec![[0; 2]; cells],
        causes: Vec::new(),
    };
    let drop = field.drop;
    // Through i32, which vector instructions convert to. The last cast wraps, so clamp before it.
    let steps = 1. / field.step;
    let pack = |v: f32| ((v * steps) as i32).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
    let byte = |v: f32| (v * 255. + 0.5) as i32 as u8;
    let shadow = |v: f32| byte(((v - 0.05) / drop).clamp(0., 1.) * alpha);
    let mut dark = if uniform { vec![LIT; w] } else { Vec::new() };
    let mut band = if bands { vec![[LIT; 2]; w] } else { Vec::new() };
    let mut raised = vec![None; band.len()];
    // The rows above, at and below the one whose ground is stored.
    let mut around_row: [Ground; 3] = std::array::from_fn(|_| Ground::new(w));
    for y in 0..h {
        let row = &mut solid[y * w..(y + 1) * w];
        let below = &mut around_row[2];
        if let Some(rays) = &mut rays {
            let heads = &columns.as_ref().unwrap().heads[y * w..(y + 1) * w];
            let dy = y as i32 - before as i32;
            if y >= before && y < h - side {
                let i = (y - before) * width;
                rays.heads[i..i + width].copy_from_slice(&active[side..side + width]);
            }
            for (x, head) in active.iter_mut().enumerate() {
                below.shadow[x] = byte(rays.sample(*head, dy, 0., drop));
                row[x] = rays.advance(head, heads[x], dy, drop);
            }
        } else if uniform {
            if let Some(columns) = &columns {
                for (x, (raised, top)) in raised.iter_mut().zip(row.iter_mut()).enumerate() {
                    *raised = split(columns, y * w + x, top);
                }
            }
            for (g, &d) in below.shadow.iter_mut().zip(&dark) {
                *g = shadow(d);
            }
            for (g, &[low, high]) in below.shadow.iter_mut().zip(&band) {
                *g = (*g).max(shadow(high.min(drop - low + 0.05)));
            }
        }
        let row = &*row;
        for (open, &top) in below.open.iter_mut().zip(row) {
            *open = u8::from(top <= 0.);
        }
        if !ambient.is_empty() && (around.y0..around.y1).contains(&y) {
            let i = around.index(around.x0, y);
            for (a, &v) in below.ambient[around.x0..around.x1].iter_mut().zip(&ambient[i..]) {
                *a = byte(v);
            }
        }
        if casts && y >= before && y < h - side {
            let i = (y - before) * width;
            for (to, &v) in out.solid[i..i + width].iter_mut().zip(&row[side..]) {
                *to = pack(v);
            }
            if rays.is_none() {
                for (to, &v) in out.dark[i..i + width].iter_mut().zip(&dark[side..]) {
                    *to = pack(v);
                }
            }
            for (to, v) in out.band.iter_mut().skip(i).take(width).zip(band.iter().skip(side)) {
                *to = v.map(pack);
            }
        }
        // The ground of the row before, now that all its neighbors are known.
        if y > before && y <= h - side {
            let i = (y - 1 - before) * width;
            continue_ground(&around_row, side, &mut out.ground[i..i + width]);
        }
        around_row.rotate_left(1);
        if uniform {
            for (d, &s) in dark.iter_mut().zip(row) {
                *d = if s > *d { s } else { *d } - drop;
            }
            for (b, r) in band.iter_mut().zip(&raised) {
                if let Some(r) = r {
                    *b = if b[1] > 0. { [b[0].min(r[0]), b[1].max(r[1])] } else { *r };
                }
                *b = if b[1] > drop { b.map(|v| v - drop) } else { [LIT; 2] };
            }
        }
    }
    out.rays = rays;
    out
}

/// Each cell points to the casters closer to the sun on its ray. Reuse the
/// rasterized column links, so retaining the field costs one link per cell
/// plus one record per caster sample, independent of shadow length.
struct Rays {
    heads: Vec<Column>,
    casters: Casters,
    rows: Vec<i32>,
}

impl Rays {
    fn sample(&self, mut head: Column, y: i32, z: f32, drop: f32) -> f32 {
        let mut best = 0f32;
        while head.0 != 0 {
            let i = head.0 as usize - 1;
            let (span, next) = self.casters.0[i];
            // Subtract the integer row numbers before converting to metres.
            // A cached strip may start on another row after a pan.
            let height = z + (y - self.rows[i]) as f32 * drop;
            best = best.max(span.coverage(height, drop, 1. / drop));
            if best == 1. {
                break;
            }
            head = next;
        }
        best
    }

    /// Link this cell's casters into the ray after sampling its receivers.
    /// Skip expired and dominated heads without changing earlier cells' lists.
    fn advance(&mut self, head: &mut Column, mut here: Column, y: i32, drop: f32) -> f32 {
        // Empty rows also expire casters. Otherwise every remaining row
        // would keep visiting the last building, even beyond its reach.
        while head.0 != 0 {
            let j = head.0 as usize - 1;
            let (span, prev) = self.casters.0[j];
            if span.hi > (y + 1 - self.rows[j]) as f32 * drop {
                break;
            }
            *head = prev;
        }
        let mut solid = -1f32;
        while here.0 != 0 {
            let i = here.0 as usize - 1;
            let (span, next) = self.casters.0[i];
            if span.lo <= 0.01 {
                solid = solid.max(span.hi);
            }
            while head.0 != 0 {
                let j = head.0 as usize - 1;
                let (old, prev) = self.casters.0[j];
                let fall = (y - self.rows[j]) as f32 * drop;
                let top = old.hi - fall;
                if top > drop && !(span.alpha >= old.alpha && span.hi >= top && span.lo <= (old.lo - fall).max(0.)) {
                    break;
                }
                *head = prev;
            }
            self.rows[i] = y;
            self.casters.0[i].1 = *head;
            *head = here;
            here = next;
        }
        solid
    }
}

/// A row of the ground with its padding.
struct Ground {
    shadow: Vec<u8>,
    ambient: Vec<u8>,
    /// 1 where nothing stands.
    open: Vec<u8>,
}

impl Ground {
    fn new(w: usize) -> Self {
        Self { shadow: vec![0; w], ambient: vec![255; w], open: vec![0; w] }
    }
}

/// Store the middle row. Below the edge of a building the ground is the mean of the open cells around.
/// Deeper inside nothing reads it.
fn continue_ground(rows: &[Ground; 3], side: usize, out: &mut [[u8; 2]]) {
    let [above, row, below] = rows;
    let width = out.len();
    for ((to, &shadow), &ambient) in out.iter_mut().zip(&row.shadow[side..]).zip(&row.ambient[side..]) {
        *to = [shadow, ambient];
    }
    let mut extend = |x: usize| {
        let (mut sum, mut count) = ([0u32; 2], 0);
        for row in rows {
            for x in x + side - 1..=x + side + 1 {
                if row.open[x] != 0 {
                    sum = [sum[0] + u32::from(row.shadow[x]), sum[1] + u32::from(row.ambient[x])];
                    count += 1;
                }
            }
        }
        // An edge has an open cell beside it.
        out[x] = sum.map(|s| ((s + count / 2) / count) as u8);
    };
    // Open flags are 0 or 1. A neighbor can exceed the center only at an inner edge.
    let mut x = 0;
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{prelude::*, u8x16};
        let load = |r: &Ground, i: usize| u8x16::from_slice(simd, &r.open[i..i + 16]);
        while x + 16 <= width {
            let i = x + side;
            let beside = load(row, i - 1) | load(row, i + 1) | load(above, i) | load(below, i);
            let mut edges = beside.simd_gt(load(row, i)).to_bitmask() as u32;
            while edges != 0 {
                extend(x + edges.trailing_zeros() as usize);
                edges &= edges - 1;
            }
            x += 16;
        }
    });
    while x < width {
        let i = x + side;
        if (row.open[i - 1] | row.open[i + 1] | above.open[i] | below.open[i]) > row.open[i] {
            extend(x);
        }
        x += 1;
    }
}

/// Leave in `top` what stands on the ground and return the raised rest, from its bottom to its top.
fn split(columns: &ShadowColumns, i: usize, top: &mut f32) -> Option<[f32; 2]> {
    if *top <= 0. {
        return None;
    }
    let (mut raised, mut ground) = (None::<[f32; 2]>, -1f32);
    columns.for_each(columns.heads[i], *top, |low, high| {
        if low <= 0.01 {
            ground = high;
        } else {
            raised = Some(raised.map_or([low, high], |r| [r[0].min(low), r[1].max(high)]));
        }
    });
    *top = ground;
    raised
}

impl Field {
    /// The strip with a cell and the cell in it.
    #[inline(always)]
    fn cell(&self, x: i64, y: i64) -> Option<(&Strip, usize)> {
        let strip = self.strips.get(usize::try_from((x >> self.shift) - self.first).ok()?)?.as_deref()?;
        (y >= strip.y0 && y + 1 < strip.y1)
            .then(|| (strip, (y - strip.y0) as usize * strip.width + (x & ((1 << self.shift) - 1)) as usize))
    }

    /// The shadow on a surface `z` metres above the output pixel position `p` of the ground.
    pub(super) fn shadow(&self, grid: &Grid, p: Point, z: f32) -> f32 {
        let [x, y] = grid.at(p).map(|v| v - 0.5);
        let (left, upper) = (x.floor(), y.floor());
        let Some((strip, i)) = self.cell(left as i64, upper as i64) else { return 0. };
        let steps = 1. / self.step;
        let (height, near, drop) = (z * steps, 0.05 * steps, self.drop * steps);
        if strip.rays.is_none() && strip.band.is_empty() {
            // The strip includes one extra column for the right-hand samples.
            // Compare in packed units before computing any bilinear weights.
            let &[a, b] = strip.dark[i..].first_chunk::<2>().unwrap();
            let &[c, d] = strip.dark[i + strip.width..].first_chunk::<2>().unwrap();
            if f32::from(a.max(b).max(c.max(d))) - height - near <= 0. {
                return 0.;
            }
            if f32::from(a.min(b).min(c.min(d))) - height - near >= drop {
                return self.opacity.unwrap_or(1.);
            }
        }
        let (fx, fy) = ((x - left) as f32, (y - upper) as f32);
        let taps = [i, i + 1, i + strip.width, i + strip.width + 1];
        let weights = [(1. - fx) * (1. - fy), fx * (1. - fy), (1. - fx) * fy, fx * fy];
        let ceiling = height + near + 1.;
        if let Some(rays) = &strip.rays {
            let row = (upper as i64 - strip.y0) as i32;
            return strip.interpolate(taps, weights, ceiling, |j| {
                let y = row + i32::from(j >= i + strip.width);
                rays.sample(rays.heads[j], y, z, self.drop)
            });
        }
        let alpha = self.opacity.unwrap_or(1.);
        let scale = 1. / drop;
        alpha
            * strip.interpolate(taps, weights, ceiling, |j| {
                let mut dark = ((f32::from(strip.dark[j]) - height - near) * scale).clamp(0., 1.);
                if let Some(v) = strip.band.get(j) {
                    let [low, high] = v.map(f32::from);
                    dark = dark.max(((high - height - near).min(height - low + drop) * scale).clamp(0., 1.));
                }
                dark
            })
    }

    /// Darken a row of ground pixels.
    pub(super) fn shade_row(&self, grid: &Grid, shades: &Shades, x: usize, y: usize, px: &mut [[u8; 4]]) {
        self.shade_span(grid, shades, [x as f64 + 0.5, y as f64 + 0.5], 1., px);
    }

    pub(super) fn shade_span(&self, grid: &Grid, shades: &Shades, p: Point, stride: f64, px: &mut [[u8; 4]]) {
        let start = grid.at(p).map(|v| v - 0.5);
        // Cells in steps of 1 / 65536.
        let origin = start.map(|v| v.floor() as i64);
        let fixed = |v: f64| (v * 65536.).round() as i64;
        let first = [0, 1].map(|k| (origin[k] << 16) + fixed(start[k] - origin[k] as f64));
        let step = [grid.x[0], grid.y[0]].map(|v| fixed(v * stride));
        let mut from = 0;
        while from < px.len() {
            let at = |i: usize| [0, 1].map(|k| first[k] + step[k] * i as i64);
            let [gx, _] = at(from);
            // The pixels up to the end of this strip.
            let strip = gx >> 16 >> self.shift;
            let [left, right] = [strip, strip + 1].map(|s| s << self.shift << 16);
            let steps = match step[0] {
                0 => i64::MAX,
                s if s > 0 => (right - gx + s - 1) / s,
                s => (gx - left) / -s + 1,
            };
            let to = px.len().min(from.saturating_add(usize::try_from(steps).unwrap_or(usize::MAX)));
            let index = usize::try_from(strip - self.first).ok();
            if let Some(strip) = index.and_then(|i| self.strips.get(i)).and_then(Option::as_deref) {
                let [gx, gy] = at(from);
                strip.shade([gx - left, gy - (strip.y0 << 16)], step, shades, &mut px[from..to]);
            }
            from = to;
        }
    }
}

/// The light multipliers of the ground by stored shadow and by stored ambient light, whose sum counts.
pub(super) struct Shades {
    shadow: [[f32; 3]; 256],
    ambient: [[f32; 3]; 256],
}

impl Shades {
    pub(super) fn new(light: &LightParams) -> Self {
        let by_byte = |f: &dyn Fn(f32) -> [f32; 3]| std::array::from_fn(|i| f(i as f32 / 255.));
        Self {
            shadow: by_byte(&|v| light.ground_dir_share.map(|share| share * (1. - v * light.shadow_intensity))),
            ambient: by_byte(&|v| light.ground_amb_share.map(|share| share * v)),
        }
    }
}

impl Strip {
    // Ignore samples inside a building and renormalize the remaining weights.
    #[inline(always)]
    fn interpolate(&self, taps: [usize; 4], weights: [f32; 4], ceiling: f32, dark: impl Fn(usize) -> f32) -> f32 {
        let (mut sum, mut total) = (0., 0.);
        for (j, weight) in taps.into_iter().zip(weights) {
            if f32::from(self.solid[j]) <= ceiling {
                sum += dark(j) * weight;
                total += weight;
            }
        }
        if total > 1e-3 { sum / total } else { dark(taps[0]) }
    }

    /// Darken pixels from the cell `gx, gy` on, in 1 / 65536 of a cell from the corner of the strip.
    fn shade(&self, [mut gx, mut gy]: [i64; 2], step: [i64; 2], shades: &Shades, px: &mut [[u8; 4]]) {
        let rows = self.y1 - self.y0 - 1;
        for p in px {
            let (cx, cy) = (gx >> 16, gy >> 16);
            let (fx, fy) = ((gx >> 8 & 255) as u32, (gy >> 8 & 255) as u32);
            gx += step[0];
            gy += step[1];
            if !(0..rows).contains(&cy) {
                continue;
            }
            let i = cy as usize * self.width + cx as usize;
            let Some(&[a, b]) = self.ground[i..].first_chunk::<2>() else { continue };
            let Some(&[c, d]) = self.ground[i + self.width..].first_chunk::<2>() else { continue };
            let [shadow, ambient] = if a == b && a == c && a == d {
                if a == [0, 255] {
                    continue;
                }
                a
            } else {
                [0, 1].map(|k| {
                    let [a, b, c, d] = [a[k], b[k], c[k], d[k]].map(u32::from);
                    let (u, v) = (a * (256 - fx) + b * fx, c * (256 - fx) + d * fx);
                    ((u * (256 - fy) + v * fy + 0x8000) >> 16) as u8
                })
            };
            if [shadow, ambient] == [0, 255] {
                continue;
            }
            let (direct, ambient) = (shades.shadow[usize::from(shadow)], shades.ambient[usize::from(ambient)]);
            for c in 0..3 {
                p[c] = ((f32::from(p[c]) * (ambient[c] + direct[c]).clamp(0., 1.) + 0.5) as u8).min(p[3]);
            }
        }
    }
}

#[cfg(test)]
impl Kept {
    /// How many strips there are, and how many of them `other` has too.
    pub(super) fn shared(&self, other: &Kept) -> (usize, usize) {
        let strips = |kept: &Kept| kept.0.iter().flat_map(|k| k.strips.iter().flatten().cloned()).collect::<Vec<_>>();
        let (own, other) = (strips(self), strips(other));
        (own.len(), own.iter().filter(|a| other.iter().any(|b| Arc::ptr_eq(a, b))).count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::extrusion::RoofShape;

    #[test]
    fn ground_edges_match_individual_cells_across_simd_boundaries() {
        for width in [1, 15, 16, 17, 31, 32, 65, 513] {
            for side in [1, 7] {
                let w = width + 2 * side;
                let mut rows = std::array::from_fn(|_| Ground::new(w));
                for (y, row) in rows.iter_mut().enumerate() {
                    for x in 0..w {
                        row.shadow[x] = (x * 31 + y * 17) as u8;
                        row.ambient[x] = (x * 7 + y * 41) as u8;
                        row.open[x] = u8::from((x + y * 3) % 23 < 6 || (x + y) % 11 == 0);
                    }
                }
                let mut out = vec![[0; 2]; width];
                continue_ground(&rows, side, &mut out);
                for (x, &pixel) in out.iter().enumerate() {
                    // One output cell always takes the scalar tail.
                    let mut expected = [[0; 2]];
                    continue_ground(&rows, side + x, &mut expected);
                    assert_eq!(pixel, expected[0], "{width} cells, {side} padding, column {x}");
                }
            }
        }
    }

    #[test]
    fn heights_in_shadow_match_rays_through_a_building_and_a_bridge() {
        for (tan_polar, m_per_cell) in [(0.7, 0.5), (1.4, 1.0), (3.0, 0.8)] {
            for bridge in [false, true] {
                let (low, high) = if bridge { (14.0f32, 20.0f32) } else { (0.0, 20.0) };
                let ([x0, y0], [x1, y1]) = ([20.25, 30.5], [37.75, 41.0]);
                let mut shapes = Shapes {
                    shapes: vec![FeatureShape {
                        faces: 0..0,
                        bbox: [x0, y0, x1, y1],
                        height: high,
                        base: low,
                        opacity: 1.,
                        color: [0; 3],
                        roof: Roof::horizontal(f64::from(high)),
                    }],
                    points: vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
                    triangles: vec![0, 1, 2, 0, 2, 3],
                    ranges: vec![[0..4, 0..4, 0..6]],
                    raised: vec![Raised {
                        shape: RoofShape::Flat,
                        height: high,
                        base: low,
                        roof_height: None,
                        direction: None,
                    }],
                    turn_deg: 0.0,
                    m_per_cell,
                    hashes: vec![0],
                    faces: Vec::new(),
                };
                shapes.prepare(0);
                let light = LightParams {
                    dir: [0.0; 3],
                    shadow_xy: [0.0, 1.0],
                    azimuth_deg: 0.0,
                    tan_polar,
                    color: [1.0; 3],
                    intensity: 0.5,
                    shadow_intensity: 1.0,
                    explicit_ambient: None,
                    ground_amb_share: [0.5; 3],
                    ground_dir_share: [0.5; 3],
                };
                let drop = (m_per_cell / tan_polar) as f32;
                let mut field =
                    Field { opacity: Some(1.), shift: 6, drop, step: 1.0 / 1024.0, first: 0, strips: Vec::new() };
                let ao = Ao { intensity: 0.0, radius_m: 0.0 };
                let strip = build(&shapes, &[0], &light, &ao, m_per_cell, 0.0, 0, &field, 0, [35, 150]);
                field.strips.push(Some(Arc::new(strip)));
                let grid = Grid {
                    size: 1.0,
                    across: [1.0, 0.0],
                    down: [0.0, 1.0],
                    origin: [0.0; 2],
                    x: [1.0, 0.0],
                    y: [0.0, 1.0],
                    scale: 1.0,
                    turn_deg: 0.0,
                };
                let (mut dark, mut lit) = (0, 0);
                for y in 42..145 {
                    for x in 2..62 {
                        for z in [0.0f32, 3.0, 9.0, 13.0, 17.0, 22.0] {
                            let p = [f64::from(x) + 0.3, f64::from(y) + 0.6];
                            // The heights of the ray to the sun above the two edges of the roof.
                            let hit = |dx: f64, dy: f64| {
                                let ray = [y0, y1].map(|e| f64::from(z) + (p[1] + dy - e) * f64::from(drop));
                                (x0..x1).contains(&(p[0] + dx)) && ray[0] > f64::from(low) && ray[1] < f64::from(high)
                            };
                            let expected = hit(0.0, 0.0);
                            let around = [-2.6, 0.0, 2.6].map(|dx| [-2.6, 0.0, 2.6].map(|dy| hit(dx, dy)));
                            if around.as_flattened().iter().any(|&v| v != expected) {
                                continue;
                            }
                            let got = field.shadow(&grid, p, z);
                            let right = if expected { got > 0.99 } else { got < 0.01 };
                            assert!(right, "bridge {bridge}, {p:?} at {z}: {got}, expected {expected}");
                            if expected { dark += 1 } else { lit += 1 }
                        }
                    }
                }
                assert!(dark > 100 && lit > 100, "{dark} {lit}");
            }
        }
    }
}
