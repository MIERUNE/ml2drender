//! Prototype: solid fills for a GPU.
use super::*;
use crate::Error;
use crate::gpu::batch::{BatchMesh, Chunk};
use crate::render::{
    changes::ChangeLog,
    globe::{Grid, POLE, cut_segment, cut_triangle},
    gpu::{Channel, HeldTile, Keys, Mesh, Outline, Repeat, Shapes, Shared, TileShapes, batch_shapes, tile_shapes},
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
    fn bends(layer: &Layer) -> bool {
        !layer.paint_properties().is_set(ex::style::Paint::FillPattern)
    }

    const KIND: &'static str = "fill";
    /// The position, and the slot with a flag.
    const STRIDE: usize = 3;
    const CLEARS: bool = true;
    type Scratch = Shaper;

    fn project(
        self: &Rc<Self>,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        clip: [usize; 4],
        out: &mut super::super::gpu::Projected,
    ) {
        let warp = ctx.transform.warp().unwrap();
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let lp = FillLayerPaint::new(layer, ctx, std::slice::from_ref(tf), Pass::All).unwrap();
        let pattern = lp.has_pattern.then(|| pattern::TilePattern::new(ctx, &tf.tile));
        let tile = fill_tile(ctx, tf, |_| self.clone(), tr, clip, None, pattern);
        let mut screen = Vec::new();
        let mut scratch = FillScratch::default();
        let mut triangles = self.triangles.borrow_mut();
        for (slot, (feature, polygons)) in self.groups.iter().enumerate() {
            let (mut base, mesh) = out.start();
            let size = if lp.has_pattern {
                let Some(fill) = lp.feature(layer, ctx, tf, &self.features[*feature], &mut None, Pass::All) else {
                    continue;
                };
                fill.paint.pattern_size()
            } else {
                None
            };
            let mut emit = |p: [f64; 2], uv: [f32; 2], edge| {
                mesh.vertices.extend(p.map(|x| (x as f32).to_bits()));
                mesh.vertices.push(slot as u32 | if edge { EDGE } else { 0 });
                if lp.has_pattern {
                    mesh.vertices.extend(uv.map(f32::to_bits));
                }
            };
            for i in polygons.clone() {
                let Some(shape) = tile.shape(i, clip) else { continue };
                let points = shape.points;
                // Keep original ring edges separate from the triangles. A cut made by
                // the projection (or its horizon) must never gain an outline.
                tile.project(&shape, points.len(), &mut screen);
                if lp.antialias {
                    let mut start = 0;
                    for &n in shape.ring_lens {
                        for a in start..start + n {
                            let b = if a + 1 == start + n { start } else { a + 1 };
                            if points[a] == points[b] {
                                continue;
                            }
                            let project = |p| tile.to_screen(p);
                            let xy = [points[a], points[b]];
                            let s = [screen[a], screen[b]];
                            let uv = [a, b].map(|k| {
                                tile.pattern
                                    .as_ref()
                                    .zip(size)
                                    .map_or([0.; 2], |(tp, sz)| tp.pos(sz, points[k], screen[k]))
                            });
                            let (xy, s, uv) = match tile.projection.clip_z0 {
                                Some(range) => {
                                    let Some(edge) = super::cpu::clip_outline_edge_z0(range, xy, s, uv, &project)
                                    else {
                                        continue;
                                    };
                                    edge
                                }
                                None => (xy, s, uv),
                            };
                            if !s.iter().flatten().all(|x| x.is_finite())
                                || bent(project, xy[0], xy[1], s[0], s[1], BENT_MIN)
                            {
                                continue;
                            }
                            if shape.edge
                                && !warp.is_globe()
                                && xy[0][1] == xy[1][1]
                                && !(0. < xy[0][1] && xy[0][1] < EXTENT)
                            {
                                continue;
                            }
                            emit(s[0], uv[0], true);
                            emit(s[1], uv[1], false);
                            base += 2;
                        }
                        start += n;
                    }
                }
                let edge = shape.edge.then(|| {
                    tile::edge_triangles(
                        ctx,
                        &tile.to_world,
                        tf,
                        warp,
                        points,
                        shape.ring_lens,
                        scratch.earcut.get_or_insert_with(earcut::Earcut::new),
                        &mut scratch.earcut_holes,
                        &mut scratch.earcut_indices,
                    )
                });
                let (active, indices) = match &edge {
                    Some((p, t)) => (p.as_slice(), Some(t.as_slice())),
                    None => (screen.as_slice(), None),
                };
                update_vary(
                    &mut scratch.vary,
                    tile.pattern.as_ref(),
                    size,
                    if shape.edge { active } else { points },
                    active,
                );
                let mut triangle = |p: [[f64; 2]; 3], uv: [[f32; 2]; 3]| {
                    if p.iter().flatten().all(|v| v.is_finite()) {
                        for k in 0..3 {
                            emit(p[k], uv[k], false);
                        }
                        mesh.indices.extend([base, base + 1, base + 2]);
                        base += 3;
                    }
                };
                interior::draw_triangles(
                    true,
                    size.is_some(),
                    &tile,
                    &shape,
                    active,
                    indices,
                    &mut triangles,
                    &mut scratch,
                    &mut triangle,
                );
                if warp.is_globe() {
                    interior::draw_globe_poles(size, warp, &tile, &shape, &triangles, &mut scratch, triangle);
                }
            }
        }
    }

    fn slots(&self) -> usize {
        self.groups.len()
    }

    fn mesh_size(&self) -> [usize; 2] {
        let points = self.points.len();
        // A closed simple ring of n points (including its closing point) has n - 3 triangles.
        [points, points.saturating_sub(3 * self.ring_lens.len()) * 3]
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
            // Points that only the triangles of a projected output use.
            mesh.vertices.extend(points[start..].iter().flat_map(|p| vertex(*p, false)));
            // Rings that are smooth in the CRS are triangulated there, like on the CPU.
            let crs: Vec<_> = if polygon.rings && polygon.triangles.get().is_none() {
                self.polygon_crs(polygon, points.len()).collect()
            } else {
                Vec::new()
            };
            let around = if crs.is_empty() { points } else { &crs };
            let mut storage = self.triangles.borrow_mut();
            let triangles = polygon.ensure_triangles(around, rings, &mut storage, earcut, holes, scratch);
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

/// The fills of a batch. Rings keep the coordinates of the CRS until they are triangulated.
struct BatchFill<'a>(Chunk<'a>);

#[derive(Default)]
struct BatchScratch {
    points: Vec<[f64; 2]>,
    rings: Vec<usize>,
    earcut: Option<earcut::Earcut<f64>>,
    holes: Vec<u32>,
    indices: Vec<u32>,
}

impl Shapes for BatchFill<'_> {
    const KIND: &'static str = FillBucket::KIND;
    const STRIDE: usize = FillBucket::STRIDE;
    const CLEARS: bool = FillBucket::CLEARS;
    type Scratch = BatchScratch;

    fn slots(&self) -> usize {
        self.0.len()
    }

    fn mesh_size(&self) -> [usize; 2] {
        let points = self.0.rows().flat_map(|row| &row.paths).map(Vec::len).sum();
        [points, points * 3]
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        &self.0.row(slot).feature
    }

    fn log(&self) -> &ChangeLog<usize> {
        self.0.log()
    }

    fn add(&self, slot: usize, mut base: u32, mesh: &mut Mesh, scratch: &mut BatchScratch) {
        assert!((slot as u32) < EDGE >> 1, "too many fills in a batch");
        let Some(row) = self.0.build(slot) else { return };
        let BatchScratch { points, rings, earcut, holes, indices } = scratch;
        let vertex = |p: [f64; 2], edge| {
            let [x, y] = self.0.vertex(p);
            [x, y, slot as u32 | if edge { EDGE } else { 0 }]
        };
        for paths in row.areas() {
            points.clear();
            rings.clear();
            for ring in paths.iter().filter(|ring| !ring.is_empty()) {
                let start = points.len();
                points.extend(ring);
                // The outline follows the points, so that the last one has to be the first one.
                if ring.first() != ring.last() {
                    points.push(ring[0]);
                }
                rings.push(points.len() - start);
            }
            if points.is_empty() {
                continue;
            }
            let mut start = 0;
            for &len in &*rings {
                let ring = &points[start..start + len];
                mesh.vertices.extend(ring.iter().enumerate().flat_map(|(i, p)| vertex(*p, i + 1 < len)));
                start += len;
            }
            let triangles = FillPolygon::triangulate(points, rings, earcut, holes, indices);
            mesh.indices.extend(triangles.iter().map(|&i| base + i));
            base += points.len() as u32;
        }
    }
}

/// Like `prepare`, for each chunk of a batch.
pub(crate) fn prepare_batch<'h>(
    layer: &Layer,
    ctx: &Ctx,
    mesh: &BatchMesh,
    place: (&crate::gpu::batch::Placement, [usize; 4]),
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'h HeldTile>,
) -> Result<Vec<TileShapes>, Error> {
    use ex::style::Paint;
    let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what} of untiled features")));
    let paint = |key| ctx.paint(layer, key, None, &dummy_tile());
    if layer.paint_properties().is_set(Paint::FillPattern) {
        return unsupported("patterns");
    }
    if super::paint::rounding(layer).is_some() {
        return unsupported("rounded corners");
    }
    if layer.layout_properties().is_set(ex::style::Layout::FillSortKey) {
        return unsupported("sort keys");
    }
    if ctx.translate(layer, "fill", &dummy_tile()) != [0.; 2] {
        return unsupported("fill-translate");
    }
    let mut shapes = batch_shapes(layer, ctx, mesh.chunks().map(BatchFill), place, shared, held)?;
    // The rules of `FillLayerPaint`.
    let opaque = layer.paint(Paint::FillColor).is_constant()
        && layer.paint(Paint::FillOpacity).is_constant()
        && matches!(paint(Paint::FillColor), ex::Value::Color(c) if c.premultiplied_rgba()[3] == 1.)
        && num(&paint(Paint::FillOpacity)) == 1.
        && !layer.paint_properties().is_set(Paint::FillOutlineColor);
    let outline = match (paint(Paint::FillAntialias).is_truthy(), opaque) {
        (false, _) => Outline::None,
        (true, true) => Outline::Outside,
        (true, false) => Outline::Everywhere,
    };
    shapes.iter_mut().for_each(|shapes| shapes.outline = outline);
    Ok(shapes)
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
    mut index: Option<&mut crate::FeatureIndex>,
) -> Result<Vec<TileShapes>, Error> {
    if let Some(idx) = &mut index {
        idx.begin_layer(layer, clip);
    }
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
        if let Some(idx) = &mut index {
            // Hit-test the clipped output triangles, including holes and the projection rim.
            let tf = tiles.iter().find(|tf| tf.tile == shapes.tile).unwrap();
            let bucket = fill_bucket_for_tile(layer, ctx, tf, lp.rounding);
            idx.begin_tile(tf.mask);
            if !shapes.projected {
                let bend = ctx.bend(&tf.tile, false).expect("the same as in the shapes");
                let (mut mesh, mut shaper) = (Mesh::default(), Shaper::default());
                for slot in 0..bucket.slots() {
                    mesh.vertices.clear();
                    mesh.indices.clear();
                    bucket.add(slot, 0, &mut mesh, &mut shaper);
                    for tri in mesh.indices.as_chunks::<3>().0 {
                        idx.fill_triangle(tri.map(|v| {
                            let at = v as usize * shapes.stride;
                            bend.eval([0, 1].map(|i| f32::from_bits(mesh.vertices[at + i]) as f64))
                        }));
                    }
                    idx.finish_feature(tf, bucket.feature(slot));
                }
                continue;
            }
            let super::super::gpu::Geometry::All(mesh, _, _) = &shapes.geometry else { unreachable!() };
            let mut previous = None;
            for tri in mesh.indices.as_chunks::<3>().0 {
                let slot = mesh.vertices[tri[0] as usize * shapes.stride + 2] as usize;
                if let Some(last) = previous.replace(slot)
                    && slot != last
                {
                    idx.finish_feature(tf, bucket.feature(last));
                }
                idx.fill_triangle(tri.map(|v| {
                    let at = v as usize * shapes.stride;
                    [0, 1].map(|i| f32::from_bits(mesh.vertices[at + i]) as f64)
                }));
            }
            if let Some(slot) = previous {
                idx.finish_feature(tf, bucket.feature(slot));
            }
        }
    }
    Ok(shapes)
}
