//! Prototype: lines for a GPU. The shader applies the width, the dashes and the patterns.
use super::atlas::{Gradient, LINE_ATLAS_WIDTH, make_dash};
use super::strip::Stroke;
use super::tessellate::{Builder, P, for_each_offset_vertex};
use super::*;
use crate::Error;
use crate::gpu::batch::{BatchMesh, Chunk};
use crate::render::{
    changes::ChangeLog,
    dummy_tile,
    gpu::{
        Channel, GRADIENT_PLAN, HeldTile, Keys, Mesh, RampKey, Repeat, Shade, Shapes, Shared, TileShapes, batch_shapes,
        tile_shapes,
    },
};
use crate::tile::RenderTile;

/// The vertex layout and paint channels must agree on patterns, gradients and dashes.
/// A pattern replaces both the gradient and the dash array.
struct LineTextures {
    pattern: bool,
    gradient: bool,
    dashed: bool,
    per_feature_dashes: bool,
}

impl LineTextures {
    fn new(layer: &Layer) -> Self {
        let props = layer.paint_properties();
        let pattern = props.is_set(Paint::LinePattern);
        let gradient = !pattern && props.is_set(Paint::LineGradient);
        let dashed = !pattern && props.is_set(Paint::LineDasharray);
        let per_feature_dashes = dashed && !layer.paint(Paint::LineDasharray).is_feature_constant();
        Self { pattern, gradient, dashed, per_feature_dashes }
    }
}

pub(in crate::render) fn channels(layer: &Layer) -> &'static [Keys] {
    const LINE: &[Keys] = &[
        (Channel::Color, &[Paint::LineOpacity, Paint::LineColor]),
        (Channel::Stroke, &super::style::STROKE_KEYS),
        (Channel::DashWidth, &[Paint::LineWidth]),
    ];
    const DASHES: &[Keys] = &[LINE[0], LINE[1], (Channel::Dash, &[Paint::LineWidth, Paint::LineDasharray])];
    const LINE_PATTERN: &[Keys] = &[(Channel::Image, &[Paint::LineOpacity, Paint::LinePattern]), LINE[1], LINE[2]];
    const GRADIENT: &[Keys] = &[(Channel::Opacity, &[Paint::LineOpacity]), LINE[1], LINE[2]];
    const GRADIENT_DASHES: &[Keys] = &[GRADIENT[0], LINE[1], DASHES[2]];
    let LineTextures { pattern, gradient, dashed, per_feature_dashes } = LineTextures::new(layer);
    if pattern {
        LINE_PATTERN
    } else if gradient {
        if per_feature_dashes { GRADIENT_DASHES } else { GRADIENT }
    } else if per_feature_dashes {
        DASHES
    } else if dashed {
        LINE
    } else {
        &LINE[..2]
    }
}

/// What the shader needs of `[width, gap, offset, blur]`.
pub(crate) fn stroke(values: [f64; 4], pixel_ratio: f64) -> Shade {
    let [width, ..] = values;
    let stroke = Stroke::new(values, pixel_ratio);
    // Without a width, both sides are in the same place, even with a gap.
    if width == 0. || !stroke.fits_f32() {
        return [0., 0., 0., stroke.offset as f32];
    }
    [stroke.outset, stroke.inset, stroke.blur, stroke.offset].map(|v| v as f32)
}

const ROUND: u32 = 1 << 30;
const UP: u32 = 1 << 31;

impl LineBucket {
    fn with_triangles<T>(&self, read: impl FnOnce(&TessellatedLines) -> T) -> T {
        match &*self.geom.borrow() {
            LineGeom::Tessellated(tess) => read(tess),
            LineGeom::Raw(_) => unreachable!("a GPU frame tessellates its lines"),
        }
    }
}

fn projected<S: Shapes>(
    shapes: &S,
    bucket: &LineBucket,
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    clip: [usize; 4],
    out: &mut super::super::gpu::Projected,
) {
    let style = LineStyle::new(layer, ctx, false);
    let mut dashes = Vec::new();
    let tile = LineTile::new(&style, tf, (clip, Some(tf.mask)), None, &mut dashes);
    let painter = StripPainter::new(&style, &tile, clip, ctx.tile_to_world(&tf.tile), None);
    let mut rotations = None;
    let mut get_rotations = || Rc::clone(rotations.get_or_insert_with(|| ctx.rotations(&tf.tile)));
    let mut scratch = S::Scratch::default();
    let mut vertices = super::strip::VertexScratch::default();
    bucket.with_triangles(|tess| {
        for (slot, &line) in tess.lines.iter().enumerate() {
            let (base, mesh) = out.start();
            let at = mesh.indices.len();
            shapes.add(slot, base, mesh, &mut scratch);
            let f = shapes.feature(slot);
            let dash =
                tile.dash.unwrap_or_else(|| style.dash(&mut dashes, Some(f), &tf.tile)).map(|i| dashes[i].texture());
            let start = base as usize * S::STRIDE;
            if painter
                .project_gpu(
                    &mut vertices,
                    f,
                    dash,
                    tess.slice(line),
                    &mut get_rotations,
                    base,
                    &mut mesh.vertices[start..],
                    S::STRIDE,
                    &mut mesh.indices[at..],
                )
                .is_none()
            {
                mesh.vertices.truncate(start);
                mesh.indices.truncate(at);
            }
        }
    });
}

fn packed_vertex(v: &Vertex, slot: usize) -> [u32; 4] {
    let [x, y] = v.pos.map(|p| (p as f32).to_bits());
    let ([ex, ey], [ox, oy]) = (v.extrude, v.offset);
    let flags = if v.round() { ROUND } else { 0 } | if v.up() { UP } else { 0 };
    [x, y, u32::from_le_bytes([ex, ey, ox, oy].map(|e| e as u8)), slot as u32 | flags]
}

impl Shapes for LineBucket {
    fn project(
        self: &Rc<Self>,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        clip: [usize; 4],
        out: &mut super::super::gpu::Projected,
    ) {
        projected(&**self, self, layer, ctx, tf, clip, out)
    }

    fn bends(_: &Layer) -> bool {
        true
    }

    const KIND: &'static str = "line";
    /// The position, both extrusion vectors in a byte for each axis, and the slot with two flags.
    const STRIDE: usize = 4;
    type Scratch = ();

    fn slots(&self) -> usize {
        self.with_triangles(|tess| tess.lines.len())
    }

    fn mesh_size(&self) -> [usize; 2] {
        self.with_triangles(|tess| {
            // Each strip needs two vertices before it emits its first triangle.
            let vertices = tess.vertices.len();
            [vertices, vertices.saturating_sub(2 * tess.line_starts.len()) * 3]
        })
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        &self.features[self.with_triangles(|tess| tess.lines[slot].feature_index())]
    }

    fn log(&self) -> &ChangeLog<usize> {
        &self.edits.log
    }

    fn add(&self, slot: usize, base: u32, mesh: &mut Mesh, _: &mut ()) {
        assert!((slot as u32) < ROUND, "too many lines in a tile");
        self.with_triangles(|tess| {
            let line = tess.slice(tess.lines[slot]);
            mesh.vertices.extend(line.vertices.iter().flat_map(|v| packed_vertex(v, slot)));
            mesh.indices.extend(line.triangles().flatten().map(|i| base + i as u32));
        });
    }
}

/// Dashes need to know how far along the line a vertex is. Solid lines do without.
/// The solid lines of a batch.
struct BatchLine<'a> {
    chunk: Chunk<'a>,
    layer: &'a Layer,
    ctx: &'a Ctx<'a>,
    /// Of the integer zoom.
    tile: RenderTile,
    joints: Option<&'a Joints>,
}

impl Shapes for BatchLine<'_> {
    const KIND: &'static str = LineBucket::KIND;
    const STRIDE: usize = LineBucket::STRIDE;
    type Scratch = (Builder, Vec<P>);

    fn slots(&self) -> usize {
        self.chunk.len()
    }

    fn mesh_size(&self) -> [usize; 2] {
        let points: usize = self.chunk.rows().flat_map(|row| row.paths()).map(<[_]>::len).sum();
        [points * 4, points * 12]
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        self.chunk.row(slot).feature()
    }

    fn log(&self) -> &ChangeLog<usize> {
        self.chunk.log()
    }

    fn add(&self, slot: usize, base: u32, mesh: &mut Mesh, (builder, points): &mut (Builder, Vec<P>)) {
        assert!((slot as u32) < ROUND, "too many lines in a batch");
        let Some(row) = self.chunk.build(slot) else { return };
        let own = self.joints.is_none().then(|| Joints::new(self.layer, self.ctx, Some(row.feature()), &self.tile));
        let joints = own.as_ref().or(self.joints).expect("shared or its own");
        *builder = Builder::default();
        for path in row.paths() {
            // Normals do not depend on where the vertices count from. So much overscaling leaves out the
            // vertices that keep patterns straight at sharp corners, whose distance is in tile units.
            points.clear();
            points.extend(path.iter().map(|p| [p[0], -p[1]]));
            joints.add_line(builder, points, row.feature().ty == GeomType::Polygon, f64::INFINITY);
        }
        let line = builder.as_slice();
        mesh.vertices.extend(line.vertices.iter().flat_map(|v| {
            let ([x, y], [_, _, sides, slot]) = (self.chunk.vertex([v.pos[0], -v.pos[1]]), packed_vertex(v, slot));
            [x, y, sides, slot]
        }));
        mesh.indices.extend(line.triangles().flatten().map(|i| base + i as u32));
    }
}

/// Like `prepare`, for each chunk of a batch. Also tell whether any line has an offset.
pub(crate) fn prepare_batch<'h>(
    layer: &Layer,
    ctx: &Ctx,
    mesh: &BatchMesh,
    place: (&crate::gpu::batch::Placement, [usize; 4]),
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'h HeldTile>,
) -> Result<(Vec<TileShapes>, bool), Error> {
    let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what} of untiled features")));
    let LineTextures { pattern, gradient, dashed, .. } = LineTextures::new(layer);
    if pattern || gradient || dashed {
        return unsupported("patterns, gradients and dashes");
    }
    if layer.layout_properties().is_set(Layout::LineSortKey) {
        return unsupported("sort keys");
    }
    if ctx.translate(layer, "line", &dummy_tile()) != [0.; 2] {
        return unsupported("line-translate");
    }
    let tile = RenderTile { overscaled_z: ctx.transform.zoom.floor().max(0.) as u8, ..dummy_tile() };
    let joints = Joints::shared(layer, ctx, &tile);
    let lines = mesh.chunks().map(|chunk| BatchLine { chunk, layer, ctx, tile, joints: joints.as_ref() });
    let shapes = batch_shapes(layer, ctx, lines, place, shared, held)?;
    let offset = layer.paint(Paint::LineOffset).input_independent_value().is_none_or(|v| num(&v) != 0.);
    Ok((shapes, offset))
}

/// Dashes need to know how far along the line a vertex is. Solid lines do without.
struct Dashed(Rc<LineBucket>);

impl Shapes for Dashed {
    fn project(
        self: &Rc<Self>,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        clip: [usize; 4],
        out: &mut super::super::gpu::Projected,
    ) {
        projected(&**self, &self.0, layer, ctx, tf, clip, out)
    }

    fn bends(_: &Layer) -> bool {
        true
    }

    const MEASURES: bool = true;

    fn measured(&self, layer: &Layer, ctx: &Ctx, tf: &TileFeatures, known: Option<u64>) -> (u64, Option<Mesh>) {
        use std::hash::Hasher;
        let style = LineStyle::new(layer, ctx, false);
        let mut dashes = Vec::new();
        // No pixel is drawn here.
        let clip = [0; 4];
        let tile = LineTile::new(&style, tf, (clip, Some(tf.mask)), None, &mut dashes);
        let mut painter = StripPainter::new(&style, &tile, clip, ctx.tile_to_world(&tf.tile), None);
        painter.whole = true;
        let mut dash_of = |f| tile.dash.unwrap_or_else(|| style.dash(&mut dashes, Some(f), &tf.tile));
        let of_slot: Vec<_> = (0..self.slots()).map(|slot| dash_of(self.feature(slot))).collect();
        let dash = |slot: usize| of_slot[slot].map(|i| dashes[i].texture());
        let measures: Vec<_> = (0..self.slots()).map(|slot| painter.measures(self.feature(slot), dash(slot))).collect();
        let mut key = crate::hash::FxHasher::default();
        // The edges of a camera that moves are rounded, and so is its zoom.
        key.write_u64((ctx.transform.zoom * 1e6).round() as u64);
        key.write_u64(ctx.transform.pixel_ratio.to_bits());
        for m in &measures {
            key.write_u64(m.map_or(u64::MAX, |[x, y]| u64::from(x.to_bits()) << 32 | u64::from(y.to_bits())));
        }
        let key = key.finish();
        if known == Some(key) {
            return (key, None);
        }
        let mut rotations = None;
        let mut get_rotations = || Rc::clone(rotations.get_or_insert_with(|| ctx.rotations(&tf.tile)));
        let mut scratch = super::strip::VertexScratch::default();
        let mut mesh = Mesh::default();
        for (slot, _) in measures.iter().enumerate().filter(|(_, m)| m.is_some()) {
            let at = mesh.vertices.len();
            self.add(slot, (at / Self::STRIDE) as u32, &mut mesh, &mut ());
            self.0.with_triangles(|tess| {
                let (line, rows) = (tess.slice(tess.lines[slot]), &mut mesh.vertices[at..]);
                let f = self.feature(slot);
                painter.measure(&mut scratch, f, dash(slot), line, &mut get_rotations, rows, Self::STRIDE);
            });
        }
        (key, Some(mesh))
    }

    const KIND: &'static str = "dash";
    const LAYER: &'static str = LineBucket::KIND;
    /// Like a solid line, with the distance along it before the slot, and how much longer the line is
    /// at an offset of one.
    const STRIDE: usize = LineBucket::STRIDE + 2;
    type Scratch = ();

    fn slots(&self) -> usize {
        self.0.slots()
    }

    fn mesh_size(&self) -> [usize; 2] {
        self.0.mesh_size()
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        self.0.feature(slot)
    }

    fn log(&self) -> &ChangeLog<usize> {
        self.0.log()
    }

    fn add(&self, slot: usize, base: u32, mesh: &mut Mesh, _: &mut ()) {
        self.add_line(slot, base, mesh, None);
    }
}

impl Dashed {
    /// Write the final vertex layout as we accumulate offset distances along each path.
    #[inline]
    fn add_line(&self, slot: usize, base: u32, mesh: &mut Mesh, rows: Option<&[u32]>) {
        assert!((slot as u32) < ROUND, "too many lines in a tile");
        self.0.with_triangles(|tess| {
            let line = tess.slice(tess.lines[slot]);
            for_each_offset_vertex(line, true, 1., |i, v, longer| {
                let [x, y, extrude, flags] = packed_vertex(v, slot);
                let along = (line.linesofar(i) as f32).to_bits();
                let longer = (longer as f32).to_bits();
                if let Some(rows) = rows {
                    let (uv_x, split) = line.gradient(i);
                    // Without `lineMetrics`, a line has no row and does not show.
                    let row = split.checked_sub(1).map_or(u32::MAX, |clip| rows[clip as usize]);
                    let progress = if uv_x.is_nan() { 0. } else { uv_x };
                    mesh.vertices.extend_from_slice(&[x, y, extrude, along, longer, progress.to_bits(), row, flags]);
                } else {
                    mesh.vertices.extend_from_slice(&[x, y, extrude, along, longer, flags]);
                }
            });
            mesh.indices.extend(line.triangles().flatten().map(|i| base + i as u32));
        });
    }
}

/// Dashed lines with their place in a gradient. A tile has a row of colors for each different part of a
/// line that it shows.
struct Graded {
    lines: Dashed,
    /// The row of each clip.
    rows: Vec<u32>,
}

impl Shapes for Graded {
    fn project(
        self: &Rc<Self>,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        clip: [usize; 4],
        out: &mut super::super::gpu::Projected,
    ) {
        projected(&**self, &self.lines.0, layer, ctx, tf, clip, out)
    }

    const KIND: &'static str = "gradient";
    const LAYER: &'static str = LineBucket::KIND;
    /// Like a dashed line, with the progress and the row before the slot.
    const STRIDE: usize = Dashed::STRIDE + 2;
    type Scratch = ();

    fn slots(&self) -> usize {
        self.lines.slots()
    }

    fn mesh_size(&self) -> [usize; 2] {
        self.lines.mesh_size()
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        self.lines.feature(slot)
    }

    fn log(&self) -> &ChangeLog<usize> {
        self.lines.log()
    }

    fn add(&self, slot: usize, base: u32, mesh: &mut Mesh, _: &mut ()) {
        self.lines.add_line(slot, base, mesh, Some(&self.rows));
    }
}

impl Graded {
    /// The rows of a tile, and what each of them shows.
    fn new(lines: Dashed) -> (Self, Vec<(f64, f64)>) {
        let mut clips: Vec<(f64, f64)> = Vec::new();
        let mut known = crate::HashMap::default();
        let rows = lines.0.with_triangles(|tess| {
            let row = |&(start, end): &(f64, f64)| {
                *known.entry([start.to_bits(), end.to_bits()]).or_insert_with(|| {
                    clips.push((start, end));
                    clips.len() as u32 - 1
                })
            };
            tess.clips.iter().map(row).collect()
        });
        (Self { lines, rows }, clips)
    }
}

/// The rows of 256 distances of a pattern of dashes, whose number is odd, and whether it has no gap at all.
pub(crate) fn dash_rows(lengths: &[f64], round: bool) -> (Vec<u8>, bool) {
    let dash = make_dash(lengths, round);
    (dash.rows.iter().flat_map(|row| &row[..LINE_ATLAS_WIDTH]).copied().collect(), dash.full)
}

/// The dashes of a layer at the integer zoom, by the rules of `LineStyle::dash`.
fn shared_dash(layer: &Layer, ctx: &Ctx, shared: &Shared) -> [f32; 3] {
    let tile = dummy_tile();
    let lengths = super::style::eval_dasharray(layer, ctx, None, &tile, ctx.transform.zoom.floor());
    let round = super::style::dash_is_round(layer, ctx, None, &tile);
    shared.dash(&lengths, round)
}

/// The lines of `layer` and how they differ from what is `held`, or why the prototype cannot
/// reproduce them. `max_zooms` are those of the source and of the map.
pub(crate) fn prepare<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
    max_zooms: (u8, f64),
) -> Result<Vec<TileShapes>, Error> {
    let bucket = |tf: &TileFeatures| {
        let bucket = LineLookup::new(layer, ctx, tf)?.bucket(|| false)?;
        // A query or a thin CPU stroke can leave raw geometry in the cache.
        bucket.ensure_tessellated(layer, ctx, &tf.tile);
        (!bucket.is_empty()).then_some(bucket)
    };
    let LineTextures { pattern, gradient, dashed, per_feature_dashes } = LineTextures::new(layer);
    if !pattern && !gradient && !dashed {
        return tile_shapes(layer, ctx, tiles, clip, shared, held, bucket);
    }
    let ramps = std::cell::RefCell::new(crate::HashMap::default());
    let mut shapes = if gradient {
        tile_shapes(layer, ctx, tiles, clip, shared, held, |tf| {
            let lines = bucket(tf)?;
            let width = lines.with_triangles(|tess| gradient_width(layer, &tf.tile, tess, max_zooms));
            let (graded, clips) = Graded::new(Dashed(lines));
            ramps.borrow_mut().insert(tf.tile, (clips, width));
            Some(Rc::new(graded))
        })?
    } else {
        tile_shapes(layer, ctx, tiles, clip, shared, held, |tf| bucket(tf).map(|lines| Rc::new(Dashed(lines))))?
    };
    let dash =
        if per_feature_dashes { None } else { Some(if dashed { shared_dash(layer, ctx, shared) } else { [0.; 3] }) };
    let mut ramps = ramps.into_inner();
    for shapes in &mut shapes {
        let gradient = ramps.remove(&shapes.tile).map(|(clips, width)| {
            let plan = layer.gpu_plans[GRADIENT_PLAN]
                .get_or_init(|| std::sync::Arc::new(layer.property_plan([Paint::LineGradient])));
            let key = RampKey { plan: plan.clone(), state: ctx.global_state.cloned(), width, clips };
            let rows = |clips: &[_]| Gradient::new(layer, ctx, clips, width).rows.concat();
            let clips = key.clips.clone();
            let at = shared.ramp(key, || rows(&clips))?;
            Ok::<_, Error>([at, width as f32, f32::from(layer.paint(Paint::LineGradient).is_step())])
        });
        // The same scales as `StripPainter`.
        shapes.repeat = Some(Repeat::Line {
            along: super::style::dash_along_scale(ctx.transform.zoom, &shapes.tile),
            pattern,
            offset: if ctx.transform.is_projected() { -1. } else { EXTENT / ctx.tile_px(&shapes.tile) },
            soft: if gradient.is_some() { 1. } else { 1. / ctx.transform.pixel_ratio },
            dash,
            gradient: gradient.transpose()?,
        });
    }
    Ok(shapes)
}
