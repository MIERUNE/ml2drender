//! Sunlight around buildings, held on the map instead of on the output.
//!
//! The rows of the grid run across the sunlight, so light falls from each row to the next by the same
//! height and no ray has to be traced. A cell holds the height below which it is dark. Ground, walls and
//! roofs compare their own height with it. Nothing here depends on the position of the camera, so a moved
//! view reads the same cells.
use super::{
    AoEmitter, AoStrengths, Casters, Column, Ctx, FeatureShape, Layer, LightParams, Raised, RoofFace, RoofWindow,
    ShadowColumns, Slopes, TileFeatures, append_faces, compute_ground_ao_emitter, rasterize_roof, repeated,
};
use crate::hash::FxHasher;
use crate::render::fill::{Building, Buildings};
use crate::render::{EXTENT, RenderTile};
use std::{cell::Cell, hash::Hasher, ops::Range, sync::Arc};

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
    pub(super) origin: Point,
    pub(super) x: Point,
    pub(super) y: Point,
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

    pub(super) fn at(&self, p: Point) -> Point {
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
    /// Mixed casters keep individual ray intervals instead of a single height.
    weighted: bool,
    /// The width of a strip is a power of two.
    shift: u32,
    /// Metres that sunlight falls from row to row.
    drop: f32,
    /// Metres per step of the stored heights.
    step: f32,
    /// Precomputed reciprocals and step-scaled constants for `shadow`.
    step_inv: f32,
    near_steps: f32,
    drop_steps: f32,
    drop_scale: f32,
    /// Highest `dark` entry across all present strips.
    max_dark: i16,
    /// Whether any present strip carries elevated shadow bands.
    has_band: bool,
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
    rays: Option<Rays>,
    /// All is dark below.
    dark: Vec<i16>,
    /// Maximum `dark` value per 16x16 cell block (`block_w` blocks per row), and across the whole strip.
    block_max_dark: Vec<i16>,
    block_w: usize,
    max_dark: i16,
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

impl Cause {
    fn reaches(&self, [top, bottom]: [i64; 2]) -> bool {
        self.bottom >= top && self.top <= bottom
    }
}

/// Whether light passes below it.
fn is_raised(b: &Building) -> bool {
    b.base as f32 > 0.01 && b.height as f32 > b.base as f32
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
    let rows = origin(causes, range);
    causes.iter().filter(|c| c.reaches(rows)).fold(0, |sum, c| sum.wrapping_add(c.hash))
}

/// The strips of the last frame, by layer. They show the same as new ones, whatever was drawn before.
#[derive(Clone, Default)]
pub(crate) struct Kept(Vec<KeptLayer>);

impl Kept {
    pub(crate) fn remove(&mut self, id: &str) {
        self.0.retain(|k| k.id != id);
    }

    pub(crate) fn retain_ids(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|k| keep(&k.id));
    }
}

/// Extrusion layers with kept strips.
const MAX_LAYERS: usize = 4;

#[derive(Clone)]
struct KeptLayer {
    id: String,
    key: u64,
    first: i64,
    strips: Vec<Option<Arc<Strip>>>,
}

impl KeptLayer {
    fn strip(&self, s: i64) -> Option<&Arc<Strip>> {
        self.strips.get(usize::try_from(s.checked_sub(self.first)?).ok()?)?.as_ref()
    }
}

pub(super) struct Ao {
    pub(super) intensity: f32,
    pub(super) radius_m: f64,
}

/// The roofs over a strip.
#[derive(Default)]
struct Shapes {
    shapes: Vec<FeatureShape>,
    faces: Vec<RoofFace>,
}

/// The footprints that decide what a strip holds. Dense maps have many, so a shape is only built for its strips.
#[derive(Default)]
struct Touching {
    /// For `Buildings::with` and `Building::footprint`, in drawing order.
    footprints: Vec<[usize; 2]>,
    causes: Vec<Cause>,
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

/// The field for the convex shape `area` in output pixels, which can depend on the greatest height, and the way to it. A `partial` frame keeps the strips beside it.
#[expect(clippy::too_many_arguments)]
pub(super) fn field(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    light: &LightParams,
    ao: &Ao,
    m_per_px: f64,
    partial: bool,
    area: impl Fn(f64) -> Vec<Point>,
) -> Option<(Field, Grid)> {
    let grid = Grid::new(ctx, light);
    // The scale of the map changes with the latitude. Small steps keep the cells while a view moves.
    let m_per_cell = ((m_per_px * grid.scale).log2() * 1024.).round() / 1024.;
    let m_per_cell = m_per_cell.exp2();
    let casts = light.casts_shadows();
    let max_height = {
        let max = Cell::new(0f32);
        let higher = |b: &Building| b.height as f32 > max.get();
        casters(layer, ctx, tiles, buildings, &grid, false, higher, |b, _, _, _| max.set(b.height as f32));
        max.get()
    };
    if max_height <= 0. {
        if !partial && let Some(store) = ctx.shadow_strips {
            store.borrow_mut().remove(layer.id());
        }
        return None;
    }
    let step = (f64::from(max_height) / STEPS).log2().ceil().exp2();
    let ao_cells = if ao.intensity > 0. { (ao.radius_m / m_per_cell) as f32 } else { 0. };
    let pad = (ao_cells.ceil() as usize).min(super::MAX_PAD_PX);
    // Occlusion from beyond the padding depends on where a strip starts.
    let store = ctx.shadow_strips.filter(|_| ctx.keep_buckets && ao_cells <= super::MAX_PAD_PX as f32);
    if store.is_none()
        && !partial
        && let Some(s) = ctx.shadow_strips
    {
        s.borrow_mut().remove(layer.id());
    }

    let weighted = casts && buildings.uniform_opacity().is_none();
    let mut key = FxHasher::default();
    key.write_u8(u8::from(weighted));
    for v in [grid.size, grid.turn_deg, light.tan_polar, m_per_cell, step, ao.radius_m] {
        key.write_u64(v.to_bits());
    }
    key.write_u32(ao.intensity.to_bits());
    key.write_u8(u8::from(casts));
    key.write_u64(ctx.transform.crs_key().unwrap_or(0));
    let key = key.finish();

    let polygon: Vec<_> = area(f64::from(max_height)).into_iter().map(|p| grid.at(p)).collect();
    if !polygon.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
        return None;
    }
    let shift = (4 * pad).next_power_of_two().trailing_zeros().clamp(6, 9);
    let width = f64::from(1u32 << shift);
    let across = polygon.iter().map(|p| p[0]);
    let first = ((across.clone().fold(f64::INFINITY, f64::min) - 2.) / width).floor() as i64;
    let last = ((across.fold(f64::NEG_INFINITY, f64::max) + 2.) / width).floor() as i64;
    let count = usize::try_from(last.checked_sub(first)?.checked_add(1)?).ok()?;

    let reach = |h: f32| if casts { f64::from(h) / m_per_cell * light.tan_polar } else { 0. };
    let mut old = store.and_then(|store| {
        let mut layers = store.borrow_mut();
        let i = layers.0.iter().position(|k| k.id == layer.id())?;
        Some(layers.0.remove(i)).filter(|k| k.key == key)
    });
    // The rows that the view looks at, and those to build.
    let rows = |s: i64| {
        let left = s as f64 * width;
        let [a, b] = rows(&polygon, left - 2., left + width + 2.)?;
        let seen = [a.floor() as i64 - 2, b.ceil() as i64 + 2];
        let Some(old) = &old else { return Some((seen, seen)) };
        // A view that moves gets room to move in. A single picture does not pay for it.
        let mut built = [seen[0] - 64, seen[1] + 64];
        if partial && let Some(kept) = old.strip(s) {
            built = [built[0].min(kept.y0), built[1].max(kept.y1)];
        }
        Some((seen, built))
    };
    let rows: Vec<_> = (first..=last).map(rows).collect();
    let cause = |b: &Building, bbox: [f64; 4], hash: u64| {
        let [left, top, right, bottom] = bbox;
        let beside = pad as f64 + 2.;
        let cause = Cause {
            top: (top - beside).floor() as i64,
            bottom: (bottom + reach(b.height as f32) + beside).ceil() as i64,
            hash,
            raised: is_raised(b),
        };
        let from = ((left - beside) / width).floor() as i64 - first;
        let to = ((right + beside) / width).floor() as i64 - first;
        (cause, from.max(0)..=to.min(count as i64 - 1))
    };
    let mut raised = vec![Vec::new(); count];
    casters(layer, ctx, tiles, buildings, &grid, false, is_raised, |b, _, bbox, hash| {
        let (cause, strips) = cause(b, bbox, hash);
        strips.for_each(|s| raised[s as usize].push(cause));
    });
    let needed: Vec<_> =
        rows.iter().zip(raised).map(|(rows, raised)| Some(origin(&raised, rows.as_ref()?.1))).collect();
    let mut touching: Vec<_> = (0..count).map(|_| Touching::default()).collect();
    casters(
        layer,
        ctx,
        tiles,
        buildings,
        &grid,
        store.is_some(),
        |_| true,
        |b, at, bbox, hash| {
            let (cause, strips) = cause(b, bbox, hash);
            for s in strips {
                if needed[s as usize].is_some_and(|rows| cause.reaches(rows)) {
                    let touching = &mut touching[s as usize];
                    touching.footprints.push(at);
                    touching.causes.push(cause);
                }
            }
        },
    );
    let drop = (m_per_cell / light.tan_polar.max(1e-6)) as f32;
    let step_f32 = step as f32;
    let step_inv = 1. / step_f32;
    let drop_steps = drop * step_inv;
    let mut field = Field {
        weighted,
        shift,
        drop,
        step: step_f32,
        step_inv,
        near_steps: 0.05 * step_inv,
        drop_steps,
        drop_scale: 1. / drop_steps,
        max_dark: i16::MIN,
        has_band: false,
        first,
        strips: Vec::with_capacity(count),
    };
    let mut shapes = Shapes::default();
    for ((s, rows), Touching { footprints, causes }) in (first..=last).zip(rows).zip(touching) {
        let Some((seen, built)) = rows else {
            field.strips.push(None);
            continue;
        };
        if let Some(kept) = old.as_ref().and_then(|old| old.strip(s))
            && kept.y0 <= seen[0]
            && kept.y1 >= seen[1]
            && combined(&kept.causes, seen) == combined(&causes, seen)
        {
            field.max_dark = field.max_dark.max(kept.max_dark);
            field.has_band |= !kept.band.is_empty();
            field.strips.push(Some(kept.clone()));
            continue;
        }
        shapes.fill(&footprints, layer, ctx, tiles, buildings, &grid, m_per_cell);
        let mut strip = build(&shapes, light, ao, m_per_cell, ao_cells, pad, &field, s << shift, built);
        if store.is_some() {
            strip.causes = causes;
        }
        field.max_dark = field.max_dark.max(strip.max_dark);
        field.has_band |= !strip.band.is_empty();
        field.strips.push(Some(Arc::new(strip)));
    }
    if let Some(store) = store {
        let mut kept = KeptLayer { id: layer.id().to_string(), key, first, strips: field.strips.clone() };
        if let Some(old) = old.as_mut().filter(|_| partial) {
            // The next whole frame needs what this one did not look at.
            let old_end = old.first.saturating_add(old.strips.len() as i64);
            let end = last.saturating_add(1).max(old_end);
            let merged_first = first.min(old.first);
            let span = end.saturating_sub(merged_first);
            if span <= (count + old.strips.len() + 16) as i64 {
                kept.first = merged_first;
                kept.strips = (kept.first..end)
                    .map(|s| {
                        let in_ = |first: i64, strips: &[Option<Arc<Strip>>]| {
                            s.checked_sub(first)
                                .and_then(|d| usize::try_from(d).ok())
                                .and_then(|i| strips.get(i).cloned())
                                .flatten()
                        };
                        in_(first, &field.strips).or_else(|| in_(old.first, &old.strips))
                    })
                    .collect();
            }
        }
        let layers = &mut store.borrow_mut().0;
        layers.truncate(MAX_LAYERS - 1);
        layers.insert(0, kept);
    }
    Some((field, grid))
}

/// Where a tile puts its points on the grid.
struct Place<F> {
    /// Exact, so a tile puts its buildings at the same place in every view.
    corner: Point,
    shift: Point,
    tiles_across: f64,
    /// For a projected output.
    to_crs: Option<F>,
}

fn place<'a>(layer: &Layer, ctx: &'a Ctx, tile: &'a RenderTile) -> Place<impl Fn(Point) -> Point + use<'a>> {
    let tr = ctx.translate(layer, "fill-extrusion", tile);
    let id = tile.canonical;
    let tiles_across = f64::from(id.z).exp2();
    Place {
        corner: [f64::from(id.x) + f64::from(tile.wrap) * tiles_across, f64::from(id.y)],
        shift: tr.map(|v| v / ctx.transform.world_size),
        tiles_across,
        to_crs: super::tile_to_crs(ctx, tile, tr),
    }
}

impl<F: Fn(Point) -> Point> Place<F> {
    fn cell(&self, grid: &Grid, p: Point) -> Point {
        grid.cell_of_world(match &self.to_crs {
            Some(to_crs) => {
                let [x, y] = to_crs(p);
                [x, -y]
            }
            None => [0, 1].map(|k| (self.corner[k] + p[k] / EXTENT) / self.tiles_across + self.shift[k]),
        })
    }
}

/// Calls `f` for the footprints of the `wanted` buildings that can change the field, in drawing order, with the place
/// for `Touching`, the bounds on the grid and, if `hashed`, a hash of all that the field depends on.
#[expect(clippy::too_many_arguments)]
fn casters(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    buildings: &Buildings,
    grid: &Grid,
    hashed: bool,
    wanted: impl Fn(&Building) -> bool,
    mut f: impl FnMut(&Building, [usize; 2], [f64; 4], u64),
) {
    let mut of_tile = None;
    let mut visited = 0..;
    buildings.visit(|i, b| {
        let index = visited.next().unwrap();
        if !b.is_area() || !wanted(b) {
            return;
        }
        let tile = &tiles[i].tile;
        if of_tile.as_ref().is_none_or(|&(of, _)| of != i) {
            of_tile = Some((i, place(layer, ctx, tile)));
        }
        let Some((_, place)) = &of_tile else { return };
        let mut building = FxHasher::default();
        for v in [b.height, b.base, b.roof_height.unwrap_or(-1.), b.roof_direction.unwrap_or(-1e9)] {
            building.write_u64(v.to_bits());
        }
        building.write_u8(b.shape as u8);
        building.write_u32(b.opacity.to_bits());
        for v in place.corner.iter().chain(&place.shift) {
            building.write_u64(v.to_bits());
        }
        building.write_u8(tile.canonical.z);
        // The zoom of a tile decides how closely its projection is approximated.
        building.write_u8(place.to_crs.as_ref().map_or(0, |_| tile.overscaled_z));
        for (n, footprint) in b.footprints().enumerate() {
            let outer = footprint.ring_lens[0];
            if footprint.triangles.is_empty() || repeated(tiles, i, &footprint.points[..outer]) {
                continue;
            }
            let mut bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            let mut on_map = true;
            for p in footprint.points {
                let p = place.cell(grid, *p);
                on_map &= p[0].is_finite() && p[1].is_finite();
                bbox = [bbox[0].min(p[0]), bbox[1].min(p[1]), bbox[2].max(p[0]), bbox[3].max(p[1])];
            }
            if ctx.transform.is_projected() && !on_map {
                continue;
            }
            let mut hash = building;
            if hashed {
                footprint.points.as_flattened().iter().for_each(|v| hash.write_u64(v.to_bits()));
                footprint.ring_lens.iter().for_each(|&len| hash.write_usize(len));
            }
            f(b, [index, n], bbox, mixed(hash.finish()));
        }
    });
}

/// Hashes are added up, so every bit has to depend on all others.
fn mixed(mut h: u64) -> u64 {
    h = (h ^ (h >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
    h = (h ^ (h >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

impl Shapes {
    /// Replaces the shapes by those of `footprints` from `Touching`.
    #[expect(clippy::too_many_arguments)]
    fn fill(
        &mut self,
        footprints: &[[usize; 2]],
        layer: &Layer,
        ctx: &Ctx,
        tiles: &[TileFeatures],
        buildings: &Buildings,
        grid: &Grid,
        m_per_cell: f64,
    ) {
        self.shapes.clear();
        self.faces.clear();
        let mut points = Vec::new();
        let mut of_tile = None;
        for &[building, footprint] in footprints {
            buildings.with(building, |i, b| {
                let tile = &tiles[i].tile;
                if of_tile.as_ref().is_none_or(|&(of, _)| of != i) {
                    of_tile = Some((i, place(layer, ctx, tile)));
                }
                let Some((_, place)) = &of_tile else { return };
                let footprint = b.footprint(footprint);
                points.clear();
                points.extend(footprint.points.iter().map(|p| place.cell(grid, *p)));
                let first = self.faces.len();
                append_faces(&mut self.faces, &points, footprint.triangles.as_chunks::<3>().0);
                let (frame, eaves, radial) = Raised::new(b, ctx, tile, footprint.points[0]).over(
                    &points[..footprint.ring_lens[0]],
                    grid.turn_deg,
                    m_per_cell,
                );
                self.shapes.push(FeatureShape {
                    faces: first..self.faces.len(),
                    bbox: points
                        .iter()
                        .fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, p| {
                            [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
                        }),
                    height: b.height as f32,
                    base: b.base as f32,
                    opacity: b.opacity,
                    eaves,
                    color: b.roof,
                    roof_shape: b.shape,
                    frame,
                    radial,
                });
            });
        }
    }
}

/// The rows `y0..y1` of a strip under the shapes of `indices`.
#[expect(clippy::too_many_arguments)]
fn build(
    Shapes { shapes, faces }: &Shapes,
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
    let elevated = shapes.iter().any(|s| s.base > 0.01 && s.height > s.base);
    let width = (1usize << field.shift) + 1;
    // One more cell on each side continues the ground below buildings.
    let side = pad.max(1);
    let w = width + 2 * side;
    let x0 = left as f64 - side as f64;
    // What casts a shadow into the strip stands before its first row.
    let first = if casts { shapes.iter().fold(y0, |y, s| y.min(s.bbox[1].floor() as i64)) } else { y0 };
    let before = ((y0 - first) as usize).max(side);
    let top_row = y0 - before as i64;
    let h = (y1 - top_row) as usize + side;
    let n = w * h;
    let mut solid = vec![-1f32; n];
    let mut columns = ShadowColumns::for_shadows(n, casts, elevated, field.weighted);
    let nothing = RoofWindow { x0: 0, y0: 0, x1: 0, y1: 0 };
    let all = RoofWindow { x0: 0, y0: 0, x1: w, y1: h };
    let mut strengths = AoStrengths::default();
    let mut shape_ao: Vec<f32> = Vec::new();
    let mut palette: Vec<f32> = Vec::new();
    if ao_cells > 0. {
        let r = ao.radius_m as f32;
        shape_ao.reserve(shapes.len());
        for shape in shapes {
            let lifted = 1. - (shape.base / r).clamp(0., 1.);
            let strength =
                ao.intensity * shape.opacity * lifted * lifted.sqrt() * ((shape.height - shape.base) / r).clamp(0., 1.);
            // Nearly equal strengths would count as one, depending on what else is in the strip.
            let s = (strength * 1024.).round() / 1024.;
            shape_ao.push(s);
            if s > 0. {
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
    let mut emitters = if strengths.peak <= 0. {
        AoEmitter::Empty
    } else if palette.len() <= 255 {
        AoEmitter::Indexed {
            buf: vec![0u8; n],
            palette,
            weak_rows: if strengths.mixed { vec![(usize::MAX, 0); h] } else { Vec::new() },
        }
    } else {
        AoEmitter::F32(vec![0f32; n])
    };
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        for (id, shape) in shapes.iter().enumerate() {
            let strength = shape_ao.get(id).copied().unwrap_or(0.);
            let ao_code = emitters.code_for(strength, shape.bbox, (x0, top_row as f64), all);
            rasterize_roof(
                simd,
                shapes,
                &faces[shape.faces.clone()],
                nothing,
                all,
                strength,
                ao_code,
                m_per_cell,
                (x0, top_row as f64, w, h),
                &mut solid,
                columns.as_mut(),
                &mut emitters,
                &mut Slopes::Normals(&mut []),
                &mut [],
                &mut [],
                id as u32,
            );
        }
    });
    #[cfg(not(simd))]
    for (id, shape) in shapes.iter().enumerate() {
        let strength = shape_ao.get(id).copied().unwrap_or(0.);
        let ao_code = emitters.code_for(strength, shape.bbox, (x0, top_row as f64), all);
        rasterize_roof(
            shapes,
            &faces[shape.faces.clone()],
            nothing,
            all,
            strength,
            ao_code,
            m_per_cell,
            (x0, top_row as f64, w, h),
            &mut solid,
            columns.as_mut(),
            &mut emitters,
            &mut Slopes::Normals(&mut []),
            &mut [],
            &mut [],
            id as u32,
        );
    }
    let around = RoofWindow { x0: side - 1, y0: before - 1, x1: side + width + 1, y1: h - side + 1 };
    let ambient = if strengths.peak > 0. {
        compute_ground_ao_emitter(emitters, w, h, ao_cells, around, strengths)
    } else {
        Vec::new()
    };

    let rows_out = (y1 - y0) as usize;
    let cells = width * rows_out;
    let block_w = width.div_ceil(16);
    let block_h = rows_out.div_ceil(16);
    let mut rays = columns.as_mut().and_then(|c| c.weighted.take()).map(|casters| Rays {
        heads: vec![Column::default(); cells],
        rows: vec![0; casters.0.len()],
        casters,
    });
    let mut active = if rays.is_some() { vec![Column::default(); w] } else { Vec::new() };
    let uniform = casts && rays.is_none();
    let bands = uniform && elevated;
    let mut out = Strip {
        y0,
        y1,
        width,
        solid: if casts { vec![0; cells] } else { Vec::new() },
        rays: None,
        dark: if uniform { vec![0; cells] } else { Vec::new() },
        block_max_dark: if uniform { vec![i16::MIN; block_w * block_h] } else { Vec::new() },
        block_w,
        max_dark: i16::MIN,
        band: if bands { vec![[0; 2]; cells] } else { Vec::new() },
        ground: vec![[0; 2]; cells],
        causes: Vec::new(),
    };
    let drop = field.drop;
    // Through i32, which vector instructions convert to. The last cast wraps, so clamp before it.
    let steps = 1. / field.step;
    let pack = |v: f32| ((v * steps) as i32).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
    let byte = |v: f32| (v * 255. + 0.5) as i32 as u8;
    let shadow = |v: f32| byte(((v - 0.05) / drop).clamp(0., 1.));
    let mut dark = if uniform { vec![LIT; w] } else { Vec::new() };
    let mut band = if bands { vec![[LIT; 2]; w] } else { Vec::new() };
    let mut raised = vec![None; band.len()];
    // The rows above, at and below the one whose ground is stored.
    let mut around_row: [Ground; 3] = std::array::from_fn(|_| Ground::new(w));
    let mut edges = vec![0; width];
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
            let row_idx = y - before;
            let i = row_idx * width;
            for (to, &v) in out.solid[i..i + width].iter_mut().zip(&row[side..]) {
                *to = pack(v);
            }
            if uniform {
                let mut row_max = i16::MIN;
                let b_row = (row_idx >> 4) * block_w;
                for (bx, (dst_chunk, src_chunk)) in
                    out.dark[i..i + width].chunks_mut(16).zip(dark[side..side + width].chunks(16)).enumerate()
                {
                    let mut bmax = out.block_max_dark[b_row + bx];
                    for (to, &v) in dst_chunk.iter_mut().zip(src_chunk) {
                        let p = pack(v);
                        *to = p;
                        if p > bmax {
                            bmax = p;
                        }
                    }
                    out.block_max_dark[b_row + bx] = bmax;
                    if bmax > row_max {
                        row_max = bmax;
                    }
                }
                if row_max > out.max_dark {
                    out.max_dark = row_max;
                }
            }
            for (to, v) in out.band.iter_mut().skip(i).take(width).zip(band.iter().skip(side)) {
                *to = v.map(pack);
            }
        }
        // The ground of the row before, now that all its neighbors are known.
        if y > before && y <= h - side {
            let i = (y - 1 - before) * width;
            continue_ground(&around_row, side, &mut edges, &mut out.ground[i..i + width]);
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
/// Deeper inside nothing reads it. `edges` is scratch space.
fn continue_ground(rows: &[Ground; 3], side: usize, edges: &mut [u8], out: &mut [[u8; 2]]) {
    let [above, row, below] = rows;
    let width = out.len();
    for ((to, &shadow), &ambient) in out.iter_mut().zip(&row.shadow[side..]).zip(&row.ambient[side..]) {
        *to = [shadow, ambient];
    }
    let (left, middle, right) = (&row.open[side - 1..], &row.open[side..], &row.open[side + 1..]);
    let beside = left[..width].iter().zip(&right[..width]).zip(&above.open[side..]).zip(&below.open[side..]);
    for ((edge, &open), (((a, b), c), d)) in edges.iter_mut().zip(middle).zip(beside) {
        *edge = (a | b | c | d) & (open ^ 1);
    }
    for (start, group) in (0..).step_by(16).zip(edges.chunks(16)) {
        if group.iter().fold(0, |all, e| all | e) == 0 {
            continue;
        }
        for (x, _) in (start..).zip(group).filter(|(_, edge)| **edge != 0) {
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
        }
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

/// Precomputed per-roof integer thresholds for fast shadow sampling on a flat roof at height `z`.
pub(super) struct FlatRoofShadow {
    z_steps: f32,
    /// When `strip.band.is_empty()` and every tap has `dark <= sunlit_max`, `shadow == 0.0` exactly.
    sunlit_max: i32,
    /// When `strip.band.is_empty()` and every tap has `dark >= shaded_min`, `shadow == 1.0` exactly.
    shaded_min: i32,
    /// True when no strip in the field can cast any shadow at this height.
    pub(super) always_sunlit: bool,
}

/// Cached strip lookup across a horizontal scanline of flat-roof pixels.
#[derive(Clone, Copy, Default)]
pub(super) struct StripCache<'a> {
    strip_id: i64,
    strip: Option<&'a Strip>,
}

impl Field {
    /// The strip with a cell and the cell in it.
    #[inline(always)]
    fn cell(&self, x: i64, y: i64) -> Option<(&Strip, usize)> {
        let idx = (x >> self.shift).checked_sub(self.first).and_then(|d| usize::try_from(d).ok())?;
        let strip = self.strips.get(idx)?.as_deref()?;
        (y >= strip.y0 && y < strip.y1.saturating_sub(1))
            .then(|| (strip, (y - strip.y0) as usize * strip.width + (x & ((1 << self.shift) - 1)) as usize))
    }

    /// Precompute integer thresholds for a flat roof at height `z`.
    #[inline]
    pub(super) fn flat_roof_shadow(&self, z: f32) -> FlatRoofShadow {
        let z_steps = z * self.step_inv;
        let near = self.near_steps;
        let drop = self.drop_steps;
        let h = |d: i32| (d as f32 - z_steps) - near;
        let sunlit_max = if h(i32::from(i16::MAX)) <= 0.0 {
            i32::from(i16::MAX)
        } else if h(i32::from(i16::MIN)) > 0.0 {
            i32::from(i16::MIN) - 1
        } else {
            let mut t = (z_steps + near).floor().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
            while t < i32::from(i16::MAX) && h(t + 1) <= 0.0 {
                t += 1;
            }
            while t >= i32::from(i16::MIN) && h(t) > 0.0 {
                t -= 1;
            }
            t
        };
        let shaded_min = if h(i32::from(i16::MIN)) >= drop {
            i32::from(i16::MIN)
        } else if h(i32::from(i16::MAX)) < drop {
            i32::from(i16::MAX) + 1
        } else {
            let mut t = (z_steps + near + drop).ceil().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
            while t > i32::from(i16::MIN) && h(t - 1) >= drop {
                t -= 1;
            }
            while t <= i32::from(i16::MAX) && h(t) < drop {
                t += 1;
            }
            t
        };
        let always_sunlit = !self.weighted && !self.has_band && i32::from(self.max_dark) <= sunlit_max;
        FlatRoofShadow { z_steps, sunlit_max, shaded_min, always_sunlit }
    }

    /// True when every cell in `[min_ix..=max_ix] x [min_iy..=max_iy]` (including the `+1`
    /// bilinear tap neighbors) is guaranteed to produce `shadow == 0.0` at `params.sunlit_max`.
    #[inline]
    pub(super) fn box_sunlit(
        &self,
        min_ix: i64,
        min_iy: i64,
        max_ix: i64,
        max_iy: i64,
        params: &FlatRoofShadow,
    ) -> bool {
        if params.always_sunlit || self.strips.is_empty() || min_ix > max_ix || min_iy > max_iy {
            return true;
        }
        let s0 = min_ix >> self.shift;
        let s1 = max_ix >> self.shift;
        let first = self.first;
        let last = first.saturating_add(self.strips.len() as i64 - 1);
        let lo_s = s0.max(first);
        let hi_s = s1.min(last);
        if lo_s > hi_s {
            return true;
        }
        let strip_mask = (1i64 << self.shift) - 1;
        for s in lo_s..=hi_s {
            let Some(strip) = self.strips[(s - first) as usize].as_deref() else {
                continue;
            };
            if strip.rays.is_some() || !strip.band.is_empty() {
                return false;
            }
            if i32::from(strip.max_dark) <= params.sunlit_max {
                continue;
            }
            let y_lo = min_iy.max(strip.y0);
            let y_hi = max_iy.saturating_add(1).min(strip.y1.saturating_sub(1));
            if y_lo > y_hi {
                continue;
            }
            let x_lo = if s == s0 { (min_ix & strip_mask) as usize } else { 0 };
            let x_hi =
                if s == s1 { ((max_ix & strip_mask) as usize + 1).min(strip.width - 1) } else { strip.width - 1 };
            let bx0 = x_lo >> 4;
            let bx1 = x_hi >> 4;
            let by0 = (y_lo - strip.y0) as usize >> 4;
            let by1 = (y_hi - strip.y0) as usize >> 4;
            for by in by0..=by1 {
                let row = by * strip.block_w;
                for &bmax in &strip.block_max_dark[row + bx0..=row + bx1] {
                    if i32::from(bmax) > params.sunlit_max {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Shadow at pre-transformed cell coordinates `(x, y)` (already offset by `-0.5`) for a flat roof.
    #[inline(always)]
    pub(super) fn shadow_flat<'a>(
        &'a self,
        x: f64,
        y: f64,
        params: &FlatRoofShadow,
        cache: &mut StripCache<'a>,
    ) -> f32 {
        if !(x.is_finite() && y.is_finite()) {
            return 0.;
        }
        let (left, upper) = (x.floor(), y.floor());
        let (ix, iy) = (left as i64, upper as i64);
        let strip_id = ix >> self.shift;
        let strip = if let Some(s) = cache.strip
            && cache.strip_id == strip_id
        {
            s
        } else {
            let found = strip_id
                .checked_sub(self.first)
                .and_then(|d| usize::try_from(d).ok())
                .and_then(|idx| self.strips.get(idx))
                .and_then(Option::as_deref);
            cache.strip_id = strip_id;
            cache.strip = found;
            let Some(s) = found else { return 0. };
            s
        };
        if iy < strip.y0 || iy >= strip.y1.saturating_sub(1) {
            return 0.;
        }
        let ry = (iy - strip.y0) as usize;
        let cx = (ix & ((1 << self.shift) - 1)) as usize;
        let w = strip.width;
        let i = ry * w + cx;
        if strip.rays.is_none() && strip.band.is_empty() {
            let d0 = strip.dark[i];
            let d1 = strip.dark[i + 1];
            let d2 = strip.dark[i + w];
            let d3 = strip.dark[i + w + 1];
            if i32::from(d0.max(d1).max(d2).max(d3)) <= params.sunlit_max {
                return 0.;
            }
            if i32::from(d0.min(d1).min(d2).min(d3)) >= params.shaded_min {
                return 1.;
            }
        }
        self.shadow_slow(strip, i, (x - left) as f32, (y - upper) as f32, params.z_steps)
    }

    /// Cached-strip shadow query for walls and pitched surfaces.
    #[inline(always)]
    pub(super) fn shadow_cached<'a>(&'a self, grid: &Grid, p: Point, z: f32, cache: &mut StripCache<'a>) -> f32 {
        let [x, y] = grid.at(p).map(|v| v - 0.5);
        if !(x.is_finite() && y.is_finite()) {
            return 0.;
        }
        let (left, upper) = (x.floor(), y.floor());
        let (ix, iy) = (left as i64, upper as i64);
        let strip_id = ix >> self.shift;
        let strip = if let Some(s) = cache.strip
            && cache.strip_id == strip_id
        {
            s
        } else {
            let found = strip_id
                .checked_sub(self.first)
                .and_then(|d| usize::try_from(d).ok())
                .and_then(|idx| self.strips.get(idx))
                .and_then(Option::as_deref);
            cache.strip_id = strip_id;
            cache.strip = found;
            let Some(s) = found else { return 0. };
            s
        };
        if iy < strip.y0 || iy >= strip.y1.saturating_sub(1) {
            return 0.;
        }
        let ry = (iy - strip.y0) as usize;
        let cx = (ix & ((1 << self.shift) - 1)) as usize;
        let w = strip.width;
        let i = ry * w + cx;
        let z_steps = z * self.step_inv;
        let near = self.near_steps;
        let drop = self.drop_steps;
        if strip.rays.is_none() && strip.band.is_empty() {
            if f32::from(strip.max_dark) - z_steps - near <= 0. {
                return 0.;
            }
            let d0 = strip.dark[i];
            let d1 = strip.dark[i + 1];
            let d2 = strip.dark[i + w];
            let d3 = strip.dark[i + w + 1];
            if f32::from(d0.max(d1).max(d2).max(d3)) - z_steps - near <= 0. {
                return 0.;
            }
            if f32::from(d0.min(d1).min(d2).min(d3)) - z_steps - near >= drop {
                return 1.;
            }
        }
        self.shadow_slow(strip, i, (x - left) as f32, (y - upper) as f32, z_steps)
    }

    /// The shadow on a surface `z` metres above the output pixel position `p` of the ground.
    #[inline]
    pub(super) fn shadow(&self, grid: &Grid, p: Point, z: f32) -> f32 {
        let [x, y] = grid.at(p).map(|v| v - 0.5);
        let (left, upper) = (x.floor(), y.floor());
        let Some((strip, i)) = self.cell(left as i64, upper as i64) else { return 0. };
        let z_steps = z * self.step_inv;
        let near = self.near_steps;
        let drop = self.drop_steps;
        if strip.rays.is_none() && strip.band.is_empty() {
            if f32::from(strip.max_dark) - z_steps - near <= 0. {
                return 0.;
            }
            let w = strip.width;
            let d0 = strip.dark[i];
            let d1 = strip.dark[i + 1];
            let d2 = strip.dark[i + w];
            let d3 = strip.dark[i + w + 1];
            if f32::from(d0.max(d1).max(d2).max(d3)) - z_steps - near <= 0. {
                return 0.;
            }
            if f32::from(d0.min(d1).min(d2).min(d3)) - z_steps - near >= drop {
                return 1.;
            }
        }
        self.shadow_slow(strip, i, (x - left) as f32, (y - upper) as f32, z_steps)
    }

    #[inline(never)]
    fn shadow_slow(&self, strip: &Strip, i: usize, fx: f32, fy: f32, z: f32) -> f32 {
        let near = self.near_steps;
        let drop = self.drop_steps;
        let scale = self.drop_scale;
        let taps = [i, i + 1, i + strip.width, i + strip.width + 1];
        let dark = |j: usize| {
            if let Some(rays) = &strip.rays {
                return rays.sample(rays.heads[j], (j / strip.width) as i32, z * self.step, self.drop);
            }
            let mut dark = ((f32::from(strip.dark[j]) - z - near) * scale).clamp(0., 1.);
            if let Some(v) = strip.band.get(j) {
                let [low, high] = v.map(f32::from);
                dark = dark.max(((high - z - near).min(z - low + drop) * scale).clamp(0., 1.));
            }
            dark
        };
        let (mut sum, mut total) = (0., 0.);
        let weights = [(1. - fx) * (1. - fy), fx * (1. - fy), (1. - fx) * fy, fx * fy];
        let solid_limit = z + near + 1.;
        for (j, weight) in taps.into_iter().zip(weights) {
            // Inside of a building there is no light to know about.
            if f32::from(strip.solid[j]) <= solid_limit {
                sum += dark(j) * weight;
                total += weight;
            }
        }
        if total > 1e-3 { sum / total } else { dark(i) }
    }

    /// Precompute horizontal fixed-point step once per layer for `shade_row`.
    #[inline]
    pub(super) fn row_step(grid: &Grid) -> [i64; 2] {
        [grid.x[0], grid.y[0]].map(|v| (v * 65536.).round() as i64)
    }

    /// Darken a row of ground pixels.
    pub(super) fn shade_row(
        &self,
        grid: &Grid,
        step: [i64; 2],
        shades: &Shades,
        x: usize,
        y: usize,
        px: &mut [[u8; 4]],
    ) {
        self.shade_line(grid, [x as f64 + 0.5, y as f64 + 0.5], step, shades, px);
    }

    /// The same from a position on the ground on, in steps of 1 / 65536 cells per pixel.
    pub(super) fn shade_line(&self, grid: &Grid, from: Point, step: [i64; 2], shades: &Shades, px: &mut [[u8; 4]]) {
        let start = grid.at(from).map(|v| v - 0.5);
        // Cells in steps of 1 / 65536.
        let origin = start.map(|v| v.floor() as i64);
        let fixed = |v: f64| (v * 65536.).round() as i64;
        let first = [0, 1].map(|k| (origin[k] << 16) + fixed(start[k] - origin[k] as f64));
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
    shadow_gray: [f32; 256],
    ambient_gray: [f32; 256],
    gray: bool,
}

impl Shades {
    pub(super) fn new(light: &LightParams) -> Self {
        let by_byte = |f: &dyn Fn(f32) -> [f32; 3]| std::array::from_fn(|i| f(i as f32 / 255.));
        let shadow = by_byte(&|v| light.ground_dir_share.map(|share| share * (1. - v * light.shadow_intensity)));
        let ambient = by_byte(&|v| light.ground_amb_share.map(|share| share * v));
        let gray = light.ground_dir_share[0] == light.ground_dir_share[1]
            && light.ground_dir_share[1] == light.ground_dir_share[2]
            && light.ground_amb_share[0] == light.ground_amb_share[1]
            && light.ground_amb_share[1] == light.ground_amb_share[2];
        let shadow_gray = std::array::from_fn(|i| shadow[i][0]);
        let ambient_gray = std::array::from_fn(|i| ambient[i][0]);
        Self { shadow, ambient, shadow_gray, ambient_gray, gray }
    }
}

/// Pixel index range `lo..hi` within `0..len` where `0 <= start + k * step < (limit << 16)`.
#[inline]
fn clip_axis(start: i64, step: i64, limit: i64, len: usize) -> Range<usize> {
    if limit <= 0 || len == 0 {
        return 0..0;
    }
    let hi_bound = i128::from(limit) << 16;
    let start = i128::from(start);
    let step = i128::from(step);
    let n = len as i128;
    if step == 0 {
        return if start >= 0 && start < hi_bound { 0..len } else { 0..0 };
    }
    let (lo, hi) = if step > 0 {
        if start >= hi_bound {
            return 0..0;
        }
        let lo = if start < 0 { (-start + step - 1) / step } else { 0 };
        let hi = (hi_bound - 1 - start) / step + 1;
        (lo, hi)
    } else {
        if start < 0 {
            return 0..0;
        }
        let s = -step;
        let lo = if start >= hi_bound { (start - hi_bound) / s + 1 } else { 0 };
        let hi = start / s + 1;
        (lo, hi)
    };
    let lo = lo.clamp(0, n) as usize;
    let hi = hi.clamp(0, n) as usize;
    if lo < hi { lo..hi } else { 0..0 }
}

const LIT_PAIR: u32 = u32::from_le_bytes([0, 255, 0, 255]);
const SHADOW_MASK: u32 = u32::from_le_bytes([255, 0, 255, 0]);
const AMBIENT_MASK: u32 = u32::from_le_bytes([0, 255, 0, 255]);

#[inline(always)]
fn load_pair(ground: &[[u8; 2]], i: usize) -> u32 {
    let [a, b] = [ground[i], ground[i + 1]];
    u32::from_le_bytes([a[0], a[1], b[0], b[1]])
}

#[inline(always)]
fn bilerp_pair(ab: u32, cd: u32, fx: u32, fy: u32) -> [u8; 2] {
    if ab == cd && (ab & 0xffff) == (ab >> 16) {
        let b = ab.to_le_bytes();
        return [b[0], b[1]];
    }
    let inv_fx = 256 - fx;
    let inv_fy = 256 - fy;
    let [a0, a1, b0, b1] = ab.to_le_bytes();
    let [c0, c1, d0, d1] = cd.to_le_bytes();
    let s = if ((ab | cd) & SHADOW_MASK) == 0 {
        0
    } else {
        let u = u32::from(a0) * inv_fx + u32::from(b0) * fx;
        let v = u32::from(c0) * inv_fx + u32::from(d0) * fx;
        ((u * inv_fy + v * fy + 0x8000) >> 16) as u8
    };
    let am = if (ab & cd & AMBIENT_MASK) == AMBIENT_MASK {
        255
    } else {
        let u = u32::from(a1) * inv_fx + u32::from(b1) * fx;
        let v = u32::from(c1) * inv_fx + u32::from(d1) * fx;
        ((u * inv_fy + v * fy + 0x8000) >> 16) as u8
    };
    [s, am]
}

impl Strip {
    /// Darken pixels from the cell `gx, gy` on, in 1 / 65536 of a cell from the corner of the strip.
    fn shade(&self, [gx, gy]: [i64; 2], step: [i64; 2], shades: &Shades, px: &mut [[u8; 4]]) {
        let rows = self.y1 - self.y0 - 1;
        let xr = clip_axis(gx, step[0], self.width as i64 - 1, px.len());
        let yr = clip_axis(gy, step[1], rows, px.len());
        let lo = xr.start.max(yr.start);
        let hi = xr.end.min(yr.end);
        if lo >= hi {
            return;
        }
        let gx0 = gx + step[0] * lo as i64;
        let gy0 = gy + step[1] * lo as i64;
        let slice = &mut px[lo..hi];
        let w = self.width;
        let ground = &self.ground;
        // All coordinates inside `lo..hi` are in `[0, width - 1)` x `[0, rows)`, so `i32`
        // fixed-point fits without overflow whenever `rows < 32767` and `width < 32767`.
        if rows < 32_767 && w < 32_767 && step[0].abs() < (1 << 30) && step[1].abs() < (1 << 30) && shades.gray {
            let (mut gx, mut gy) = (gx0 as i32, gy0 as i32);
            let (sx, sy) = (step[0] as i32, step[1] as i32);
            for p in slice {
                let cx = (gx >> 16) as usize;
                let cy = (gy >> 16) as usize;
                let fx = ((gx >> 8) & 255) as u32;
                let fy = ((gy >> 8) & 255) as u32;
                gx = gx.wrapping_add(sx);
                gy = gy.wrapping_add(sy);
                let i = cy * w + cx;
                let ab = load_pair(ground, i);
                let cd = load_pair(ground, i + w);
                if ab == LIT_PAIR && cd == LIT_PAIR {
                    continue;
                }
                let [shadow, ambient] = bilerp_pair(ab, cd, fx, fy);
                if shadow == 0 && ambient == 255 {
                    continue;
                }
                let factor =
                    (shades.ambient_gray[usize::from(ambient)] + shades.shadow_gray[usize::from(shadow)]).clamp(0., 1.);
                let a = p[3];
                if a == 255 {
                    p[0] = (f32::from(p[0]) * factor + 0.5) as u8;
                    p[1] = (f32::from(p[1]) * factor + 0.5) as u8;
                    p[2] = (f32::from(p[2]) * factor + 0.5) as u8;
                } else {
                    for c in 0..3 {
                        p[c] = ((f32::from(p[c]) * factor + 0.5) as u8).min(a);
                    }
                }
            }
            return;
        }
        self.shade_slow(gx0, gy0, step, shades, slice);
    }

    #[cold]
    #[inline(never)]
    fn shade_slow(&self, mut gx: i64, mut gy: i64, step: [i64; 2], shades: &Shades, slice: &mut [[u8; 4]]) {
        let w = self.width;
        let ground = &self.ground;
        for p in slice {
            let cx = (gx >> 16) as usize;
            let cy = (gy >> 16) as usize;
            let fx = ((gx >> 8) & 255) as u32;
            let fy = ((gy >> 8) & 255) as u32;
            gx += step[0];
            gy += step[1];
            let i = cy * w + cx;
            let ab = load_pair(ground, i);
            let cd = load_pair(ground, i + w);
            if ab == LIT_PAIR && cd == LIT_PAIR {
                continue;
            }
            let [shadow, ambient] = bilerp_pair(ab, cd, fx, fy);
            if shadow == 0 && ambient == 255 {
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

    pub(super) fn slot_count(&self) -> usize {
        self.0.iter().map(|k| k.strips.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::extrusion::{RoofFrame, RoofShape};
    use crate::{Renderer, View};
    use serde_json::json;

    proptest::proptest! {
        #![proptest_config(crate::proptests::cases(48))]

        /// Only the footprints that reach the rows of a strip are collected.
        #[test]
        fn some_rows_hold_the_same_as_in_the_whole_field(
            x in -0.004f64..0.004,
            y in -0.004f64..0.004,
            zoom in 14f64..17.,
            bearing in proptest::sample::select(vec![0., 31., 200.]),
            sun in (0f64..360., proptest::prop_oneof![5f64..60., 60f64..85.]),
            rows in (0f64..1., 1f64..40.),
            occlusion in proptest::sample::select(vec![0., 0.4]),
            // Dark intervals below raised structures merge on their way.
            raised in proptest::sample::select(vec![0., 0.5, 0.9, 0.9]),
            opacity in proptest::sample::select(vec![json!(0.9), json!(["case", [">", ["get", "h"], 50], 0.5, 1])]),
        ) {
            let mut style = crate::render::extrusion::tests::town(40.);
            style["light"]["position"] = json!([1.5, sun.0, sun.1]);
            style["layers"][1]["paint"]["fill-extrusion-base"] = json!(["*", ["get", "h"], raised]);
            style["layers"][1]["paint"]["fill-extrusion-opacity"] = opacity;
            let [w, h] = [200., 160.];
            let view = View { center: [x, y], zoom, bearing, width: 200, height: 160, ..View::tile(0, 0, 0, 256) };
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            // The second field must not reuse the first one.
            r.set_keep_buckets(false);
            assert!(r.needs().is_empty());
            let (ctx, layer, source) = (r.ctx(), &r.style.layers[1], &r.sources["b"]);
            let resolved = r.tile_layers(source);
            let mask = crate::render::raster::Mask::empty();
            let tiles: Vec<_> = resolved
                .iter()
                .filter_map(|(tile, layers, _)| {
                    let layer = layers.as_ref()?.iter().next()?;
                    Some(TileFeatures { tile: *tile, mask: &mask, layer, buckets: None })
                })
                .collect();
            let buildings = Buildings::new(layer, &ctx, &tiles, |_| None, false);
            let light = LightParams::eval(ctx.light, &ctx);
            let m_per_px = super::super::meters_per_pixel(&ctx);
            let field = |top: f64, bottom: f64| {
                let ao = Ao { intensity: occlusion, radius_m: 6. };
                let area = |_| vec![[0., top], [w, top], [w, bottom], [0., bottom]];
                field(layer, &ctx, &tiles, &buildings, &light, &ao, m_per_px, false, area)
            };
            let (top, bottom) = (rows.0 * h, (rows.0 * h + rows.1).min(h));
            if let (Some((whole, grid)), Some((part, _))) = (field(0., h), field(top, bottom)) {
                for (s, strip) in (part.first..).zip(&part.strips) {
                    let Some(strip) = strip else { continue };
                    let all = whole.strips[(s - whole.first) as usize].as_ref().unwrap();
                    let cells = strip.width * (strip.y1 - strip.y0) as usize;
                    let from = strip.width * (strip.y0 - all.y0) as usize;
                    proptest::prop_assert!(strip.ground[..cells] == all.ground[from..from + cells], "ground");
                    proptest::prop_assert!(strip.solid[..cells] == all.solid[from..from + cells], "solid");
                }
                for i in 0..2000 {
                    let p = [f64::from(i % 50) * 4. + 0.5, top + (bottom - top) * (f64::from(i / 50) + 0.5) / 40.];
                    for z in [0., 1., 9., 30., 70.] {
                        proptest::prop_assert_eq!(part.shadow(&grid, p, z), whole.shadow(&grid, p, z));
                    }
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
                        opacity: 1.,
                        faces: 0..0,
                        bbox: [x0, y0, x1, y1],
                        height: high,
                        base: low,
                        eaves: high,
                        color: [0; 3],
                        roof_shape: RoofShape::Flat,
                        frame: RoofFrame::default(),
                        radial: None,
                    }],
                    faces: Vec::new(),
                };
                let points = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
                append_faces(&mut shapes.faces, &points, &[[0, 1, 2], [0, 2, 3]]);
                shapes.shapes[0].faces = 0..shapes.faces.len();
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
                    #[cfg(simd)]
                    ground_gray: true,
                    #[cfg(simd)]
                    white_light: true,
                };
                let drop = (m_per_cell / tan_polar) as f32;
                let step = 1.0 / 1024.0;
                let step_inv = 1.0 / step;
                let drop_steps = drop * step_inv;
                let mut field = Field {
                    weighted: false,
                    shift: 6,
                    drop,
                    step,
                    step_inv,
                    near_steps: 0.05 * step_inv,
                    drop_steps,
                    drop_scale: 1.0 / drop_steps,
                    max_dark: i16::MIN,
                    has_band: false,
                    first: 0,
                    strips: Vec::new(),
                };
                let ao = Ao { intensity: 0.0, radius_m: 0.0 };
                let strip = build(&shapes, &light, &ao, m_per_cell, 0.0, 0, &field, 0, [35, 150]);
                field.max_dark = strip.max_dark;
                field.has_band = !strip.band.is_empty();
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

    #[test]
    fn box_sunlit_and_shadow_queries_handle_extreme_and_non_finite_coordinates() {
        let strip = Strip {
            rays: None,
            y0: 10,
            y1: 26,
            width: 65,
            solid: vec![0; 65 * 16],
            dark: vec![100; 65 * 16],
            block_max_dark: vec![100; 5],
            block_w: 5,
            max_dark: 100,
            band: Vec::new(),
            ground: vec![[0, 255]; 65 * 16],
            causes: Vec::new(),
        };
        let field = Field {
            weighted: false,
            shift: 6,
            drop: 1.0,
            step: 1.0,
            step_inv: 1.0,
            near_steps: 0.05,
            drop_steps: 1.0,
            drop_scale: 1.0,
            max_dark: 100,
            has_band: false,
            first: 2,
            strips: vec![Some(Arc::new(strip))],
        };
        let params = FlatRoofShadow { z_steps: 0.0, sunlit_max: 0, shaded_min: 10, always_sunlit: false };
        // Full i64 range covers strip 2 and returns false without hanging or overflowing.
        assert!(!field.box_sunlit(i64::MIN, i64::MIN, i64::MAX, i64::MAX, &params));
        // Completely outside strip 2 returns true quickly.
        assert!(field.box_sunlit(i64::MIN, 0, -1000, i64::MAX, &params));
        assert!(field.box_sunlit(10_000, 0, i64::MAX, i64::MAX, &params));
        // Extreme/non-finite cell queries return 0 without overflowing `iy + 1` or `strip_id - first`.
        let mut cache = StripCache::default();
        assert_eq!(field.shadow_flat(130.0, f64::INFINITY, &params, &mut cache), 0.0);
        assert_eq!(field.shadow_flat(130.0, f64::NAN, &params, &mut cache), 0.0);
        assert_eq!(field.shadow_flat(f64::NEG_INFINITY, 15.0, &params, &mut cache), 0.0);
        assert!(field.cell(130, i64::MAX).is_none());
        assert!(field.cell(i64::MIN, 15).is_none());
    }
}
