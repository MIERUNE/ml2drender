//! Prototype: solid lines for a GPU. The shader applies the width.
use super::strip::Stroke;
use super::*;
use crate::Error;
use crate::feature_state::FeatureStateKey;
use crate::render::{
    changes::ChangeLog,
    gpu::{HeldTile, Mesh, Shade, Shapes, TileShapes, tile_shapes},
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

/// The solid lines of `layer` and how they differ from what is `held`, or why the prototype cannot
/// reproduce them.
pub(crate) fn gpu_lines<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    states: &ChangeLog<FeatureStateKey>,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Vec<TileShapes>, Error> {
    let limits = [
        (Paint::LinePattern, "line-pattern"),
        (Paint::LineGradient, "line-gradient"),
        (Paint::LineDasharray, "line-dasharray"),
    ];
    if let Some((_, what)) = limits.iter().find(|(key, _)| layer.paint_properties().is_set(*key)) {
        return Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    }
    tile_shapes(layer, ctx, tiles, clip, states, held, |tf| {
        let bucket = cached_lines(layer, ctx, tf)
            .unwrap_or_else(|| tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, false)));
        bucket.ensure_tessellated(layer, ctx, &tf.tile);
        Some(bucket).filter(|bucket| !bucket.is_empty())
    })
}
