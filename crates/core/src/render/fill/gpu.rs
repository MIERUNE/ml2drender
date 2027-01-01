//! Prototype: solid fills for a GPU.
use super::*;
use crate::Error;
use crate::render::{
    changes::ChangeLog,
    globe::{Grid, POLE, cut_segment, cut_triangle},
    gpu::{Channel, HeldTile, Keys, Mesh, Outline, Repeat, Shapes, Shared, TileShapes, tile_shapes},
};

/// Outline color and pattern are independent optional channels.
pub(in crate::render) fn channels(layer: &Layer) -> &'static [Keys] {
    use ex::style::Paint;
    const FILL: &[Keys] = &[
        (Channel::Color, &[Paint::FillOpacity, Paint::FillColor]),
        (Channel::Color, &[Paint::FillOpacity, Paint::FillOutlineColor]),
    ];
    const FILL_PATTERN: &[Keys] = &[FILL[0], (Channel::Image, &[Paint::FillOpacity, Paint::FillPattern])];
    const OUTLINED_PATTERN: &[Keys] = &[FILL[0], FILL[1], FILL_PATTERN[1]];
    let paint = layer.paint_properties();
    match (paint.is_set(Paint::FillPattern), paint.is_set(Paint::FillOutlineColor)) {
        (true, true) => OUTLINED_PATTERN,
        (true, false) => FILL_PATTERN,
        (false, true) => FILL,
        (false, false) => &FILL[..1],
    }
}

/// Buffers for triangulation.
#[derive(Default)]
pub(crate) struct Shaper {
    pub(super) earcut: Option<earcut::Earcut<f64>>,
    pub(super) holes: Vec<u32>,
    pub(super) scratch: Vec<u32>,
    /// How the shape is cut for a globe.
    grid: Grid,
    cut: [Vec<[f64; 2]>; 4],
    path: Vec<[f64; 2]>,
    /// The index of the vertex at each place.
    known: crate::HashMap<[u32; 2], u32>,
}

/// A vertex from which an edge of the outline leads to the next one.
const EDGE: u32 = 1 << 31;

impl FillBucket {
    /// The polygon in cells of a grid, with a fan to the pole if the tile goes on to one.
    fn add_cut(&self, polygon: &FillPolygon, slot: u32, base: u32, mesh: &mut Mesh, shaper: &mut Shaper) {
        let Shaper { earcut, holes, scratch, grid, cut, path, known } = shaper;
        let points = &self.points[polygon.points.clone()];
        let rings = &self.ring_lens[polygon.ring_lens.clone()];
        let first = mesh.vertices.len() / Self::STRIDE;
        let bits = |p: [f64; 2]| p.map(|v| (v as f32).to_bits());
        known.clear();
        let shows = |p: [f64; 2]| {
            (!grid.whole || (0. ..=EXTENT).contains(&p[0]))
                && (!grid.north || p[1] >= 0.)
                && (!grid.south || p[1] <= EXTENT)
        };
        let mut start = 0;
        for &len in rings {
            let ring = &points[start..start + len];
            start += len;
            path.clear();
            for (i, &p) in ring.iter().enumerate() {
                path.push(p);
                let q = ring[(i + 1) % len];
                if q != p {
                    cut_segment(p, q, grid.cell(), path);
                }
            }
            path.extend(ring.first());
            for (i, &p) in path.iter().enumerate() {
                let edge = path.get(i + 1).is_some_and(|&q| q != p && shows(p) && shows(q));
                let [x, y] = bits(p);
                known.entry([x, y]).or_insert((mesh.vertices.len() / Self::STRIDE - first) as u32 + base);
                mesh.vertices.extend([x, y, slot | if edge { EDGE } else { 0 }]);
            }
        }
        let mut storage = self.triangles.borrow_mut();
        let triangles = polygon.ensure_triangles(points, rings, &mut storage, earcut, holes, scratch);
        for t in triangles.as_chunks::<3>().0 {
            cut_triangle(t.map(|i| points[i as usize]), *grid, cut, |part| {
                let mut index = |p: [f64; 2]| {
                    let at = bits(p);
                    *known.entry(at).or_insert_with(|| {
                        mesh.vertices.extend([at[0], at[1], slot]);
                        (mesh.vertices.len() / Self::STRIDE - 1 - first) as u32 + base
                    })
                };
                let a = index(part[0]);
                let mut last = index(part[1]);
                for &p in &part[2..] {
                    let next = index(p);
                    mesh.indices.extend([a, last, next]);
                    last = next;
                }
                for (i, &p) in part.iter().enumerate() {
                    let q = part[(i + 1) % part.len()];
                    for (reaches, edge, pole) in [(grid.north, 0., POLE), (grid.south, EXTENT, -POLE)] {
                        if reaches && p[1] == edge && q[1] == edge && p[0] != q[0] {
                            mesh.indices.extend([index(p), index(q), index([p[0], pole])]);
                        }
                    }
                }
            });
        }
    }
}

impl Shapes for FillBucket {
    const KIND: &'static str = "fill";
    /// The position, and the slot with a flag.
    const STRIDE: usize = 3;
    const CLEARS: bool = true;
    type Scratch = Shaper;

    fn slots(&self) -> usize {
        self.groups.len()
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        &self.features[self.groups[slot].0]
    }

    fn log(&self) -> &ChangeLog<usize> {
        &self.edits.log
    }

    fn set_grid(shaper: &mut Shaper, grid: Grid) {
        shaper.grid = grid;
    }

    fn add(&self, slot: usize, mut base: u32, mesh: &mut Mesh, shaper: &mut Shaper) {
        assert!((slot as u32) < EDGE >> 1, "too many fills in a tile");
        if shaper.grid.cuts() {
            for polygon in &self.polygons[self.groups[slot].1.clone()] {
                let before = mesh.vertices.len();
                self.add_cut(polygon, slot as u32, base, mesh, shaper);
                base += ((mesh.vertices.len() - before) / Self::STRIDE) as u32;
            }
            return;
        }
        let Shaper { earcut, holes, scratch, .. } = shaper;
        let vertex = |p: [f64; 2], edge| {
            [(p[0] as f32).to_bits(), (p[1] as f32).to_bits(), slot as u32 | if edge { EDGE } else { 0 }]
        };
        for polygon in &self.polygons[self.groups[slot].1.clone()] {
            let points = &self.points[polygon.points.clone()];
            let rings = &self.ring_lens[polygon.ring_lens.clone()];
            let mut start = 0;
            for &len in rings {
                let ring = &points[start..start + len];
                mesh.vertices.extend(ring.iter().enumerate().flat_map(|(i, p)| vertex(*p, i + 1 < len)));
                start += len;
            }
            let mut storage = self.triangles.borrow_mut();
            let triangles = polygon.ensure_triangles(points, rings, &mut storage, earcut, holes, scratch);
            mesh.indices.extend(triangles.iter().map(|&i| base + i));
            base += points.len() as u32;
            // An open ring, like that of a line, gets its last edge apart from its points.
            start = 0;
            for &len in rings {
                let (first, last) = (points[start], points[start + len - 1]);
                if first != last {
                    mesh.vertices.extend(vertex(last, true).into_iter().chain(vertex(first, false)));
                    base += 2;
                }
                start += len;
            }
        }
    }
}

/// The fills of `layer` and how they differ from what is `held`, or why the prototype cannot
/// reproduce them.
pub(crate) fn prepare<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Vec<TileShapes>, Error> {
    let Some(lp) = FillLayerPaint::new(layer, ctx, tiles, Pass::All) else { return Ok(Vec::new()) };
    let outline = match (lp.antialias, lp.outline_hidden) {
        (false, _) => Outline::None,
        (true, true) => Outline::Outside,
        (true, false) => Outline::Everywhere,
    };
    let mut shapes = tile_shapes(layer, ctx, tiles, clip, shared, held, |tf| {
        Some(fill_bucket_for_tile(layer, ctx, tf, lp.rounding)).filter(|bucket| !bucket.groups.is_empty())
    })?;
    for shapes in &mut shapes {
        shapes.outline = outline;
        shapes.repeat = lp.has_pattern.then(|| {
            let pattern = pattern::TilePattern::new(ctx, &shapes.tile);
            Repeat::Fill { offset: pattern.corner(), along: pattern.tile_ratio, outlined: lp.has_outline_color }
        });
    }
    Ok(shapes)
}
