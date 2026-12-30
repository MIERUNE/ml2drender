//! Prototype: solid and dashed lines for a GPU. The shader applies the width and the dashes.
use super::atlas::{LINE_ATLAS_WIDTH, make_dash};
use super::strip::Stroke;
use super::tessellate::offset_distances_into;
use super::*;
use crate::Error;
use crate::feature_state::FeatureStateKey;
use crate::render::{
    changes::ChangeLog,
    dummy_tile,
    gpu::{DashScale, HeldTile, Mesh, Shade, Shapes, TileShapes, tile_shapes},
};
use crate::tile::RenderTile;

/// What the shader needs of `[width, gap, offset, blur]`.
pub(crate) fn stroke([width, gap, offset, blur]: [f64; 4], pixel_ratio: f64) -> Shade {
    let stroke = Stroke::new(&LinePaint { opacity: 1., width, gap, offset, blur, c: [0.; 4] }, pixel_ratio);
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

impl Shapes for LineBucket {
    const KIND: &'static str = "line";
    /// The position, both extrusion vectors in a byte for each axis, and the slot with two flags.
    const STRIDE: usize = 4;
    type Scratch = ();

    fn slots(&self) -> usize {
        self.with_triangles(|tess| tess.lines.len())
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
            mesh.vertices.extend(line.vertices.iter().flat_map(|v| {
                let [x, y] = v.pos.map(|p| (p as f32).to_bits());
                let ([ex, ey], [ox, oy]) = (v.extrude, v.offset);
                let flags = if v.round { ROUND } else { 0 } | if v.up { UP } else { 0 };
                [x, y, u32::from_le_bytes([ex, ey, ox, oy].map(|e| e as u8)), slot as u32 | flags]
            }));
            mesh.indices.extend(line.triangles().flatten().map(|i| base + i as u32));
        });
    }
}

/// Dashes need to know how far along the line a vertex is. Solid lines do without.
struct Dashed(Rc<LineBucket>);

impl Shapes for Dashed {
    const KIND: &'static str = "dash";
    const LAYER: &'static str = LineBucket::KIND;
    /// Like a solid line, with the distance along it before the slot, and how much longer the line is
    /// at an offset of one.
    const STRIDE: usize = LineBucket::STRIDE + 2;
    type Scratch = (Mesh, Vec<f64>);

    fn slots(&self) -> usize {
        self.0.slots()
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        self.0.feature(slot)
    }

    fn log(&self) -> &ChangeLog<usize> {
        self.0.log()
    }

    fn add(&self, slot: usize, base: u32, mesh: &mut Mesh, (solid, longer): &mut Self::Scratch) {
        solid.vertices.clear();
        solid.indices.clear();
        self.0.add(slot, base, solid, &mut ());
        mesh.indices.append(&mut solid.indices);
        self.0.with_triangles(|tess| {
            let line = tess.slice(tess.lines[slot]);
            offset_distances_into(line, true, 1., longer);
            let vertices = solid.vertices.as_chunks::<{ LineBucket::STRIDE }>().0;
            mesh.vertices.extend(vertices.iter().zip(line.vertices).zip(longer).flat_map(
                |((&[x, y, extrude, slot], v), longer)| {
                    [x, y, extrude, (v.linesofar as f32).to_bits(), (*longer as f32).to_bits(), slot]
                },
            ));
        });
    }
}

/// What a dash pattern is made from.
#[derive(PartialEq)]
pub(crate) struct DashKey {
    lengths: Vec<f64>,
    round: bool,
}

impl DashKey {
    /// The dashes of a layer at the integer zoom, by the rules of `LineStyle::dash`.
    fn new(layer: &Layer, ctx: &Ctx) -> Option<Self> {
        let zoom = ctx.transform.zoom.floor();
        let lengths = ctx.eval_paint(layer, layer.paint(Paint::LineDasharray), None, &dummy_tile(), zoom);
        let Value::Array(lengths) = lengths else { return None };
        let cap = Layout::LineCap;
        let round = layer.layout(cap).is_feature_constant()
            && ctx.layout(layer, cap, None, &dummy_tile()).as_str() == Some("round");
        Some(Self { lengths: lengths.iter().map(num).collect(), round }).filter(|key| !key.lengths.is_empty())
    }

    /// The sum of the lengths, in line widths.
    pub(crate) fn length(&self) -> f64 {
        self.lengths.iter().sum()
    }

    /// Rows of 256 distances, whose number is odd, and whether they have no gap at all.
    pub(crate) fn texture(&self) -> (Vec<u8>, bool) {
        let dash = make_dash(&self.lengths, self.round);
        (dash.rows.iter().flat_map(|row| &row[..LINE_ATLAS_WIDTH]).copied().collect(), dash.full)
    }
}

/// The lines of `layer` and how they differ from what is `held`, or why the prototype cannot
/// reproduce them.
pub(crate) fn gpu_lines<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    states: &ChangeLog<FeatureStateKey>,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Vec<TileShapes>, Error> {
    let limits = [(Paint::LinePattern, "line-pattern"), (Paint::LineGradient, "line-gradient")];
    if let Some((_, what)) = limits.iter().find(|(key, _)| layer.paint_properties().is_set(*key)) {
        return Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    }
    let bucket = |tf: &TileFeatures| {
        let bucket = cached_lines(layer, ctx, tf)
            .unwrap_or_else(|| tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, false)));
        bucket.ensure_tessellated(layer, ctx, &tf.tile);
        Some(bucket).filter(|bucket| !bucket.is_empty())
    };
    if !layer.paint_properties().is_set(Paint::LineDasharray) {
        return tile_shapes(layer, ctx, tiles, clip, states, held, bucket);
    }
    let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    if !layer.paint(Paint::LineDasharray).is_feature_constant() {
        return unsupported("a line-dasharray by feature");
    }
    let dash = DashKey::new(layer, ctx).map(Rc::new);
    if dash.as_ref().is_some_and(|dash| !(dash.length() > 0. && dash.length().is_finite())) {
        return unsupported("a line-dasharray without a length");
    }
    let mut shapes =
        tile_shapes(layer, ctx, tiles, clip, states, held, |tf| bucket(tf).map(|lines| Rc::new(Dashed(lines))))?;
    let zoom = ctx.transform.zoom.floor().max(0.);
    for shapes in &mut shapes {
        // The same scales as `StripPainter`.
        shapes.dash = dash.clone().map(|dash| DashScale {
            dash,
            along: 512. * 2f64.powf(zoom - shapes.tile.canonical.z as f64) / EXTENT,
            offset: EXTENT / ctx.tile_px(&shapes.tile),
        });
    }
    Ok(shapes)
}
