//! Prototype: solid fills for a GPU.
use super::*;
use crate::Error;
use crate::feature_state::FeatureStateKey;
use crate::render::{
    changes::ChangeLog,
    gpu::{HeldTile, Mesh, Shapes, TileShapes, tile_shapes},
};

/// Buffers for triangulation.
#[derive(Default)]
pub(crate) struct Shaper {
    earcut: Option<earcut::Earcut<f64>>,
    holes: Vec<usize>,
    scratch: Vec<usize>,
}

impl Shapes for FillBucket {
    const KIND: &'static str = "fill";
    /// The position and the slot.
    const STRIDE: usize = 3;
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

    fn add(&self, slot: usize, mut base: u32, mesh: &mut Mesh, Shaper { earcut, holes, scratch }: &mut Shaper) {
        for polygon in &self.polygons[self.groups[slot].1.clone()] {
            let points = &self.points[polygon.points.clone()];
            mesh.vertices
                .extend(points.iter().flat_map(|p| [(p[0] as f32).to_bits(), (p[1] as f32).to_bits(), slot as u32]));
            let rings = &self.ring_lens[polygon.ring_lens.clone()];
            let mut storage = self.triangles.borrow_mut();
            let triangles = polygon.ensure_triangles(points, rings, &mut storage, earcut, holes, scratch);
            mesh.indices.extend(triangles.iter().map(|&i| base + i as u32));
            base += points.len() as u32;
        }
    }
}

/// The solid fills of `layer` and how they differ from what is `held`, or why the prototype cannot
/// reproduce them.
pub(crate) fn gpu_fills<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    states: &ChangeLog<FeatureStateKey>,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Vec<TileShapes>, Error> {
    let Some(lp) = FillLayerPaint::new(layer, ctx, tiles, Pass::All) else { return Ok(Vec::new()) };
    let limits = [
        (lp.has_pattern, "fill-pattern"),
        (lp.antialias, "fill-antialias"),
        (lp.rounding.is_some(), "rounded corners"),
    ];
    if let Some((_, what)) = limits.iter().find(|(set, _)| *set) {
        return Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    }
    tile_shapes(layer, ctx, tiles, clip, states, held, |tf| {
        Some(fill_bucket_for_tile(layer, ctx, tf, None)).filter(|bucket| !bucket.groups.is_empty())
    })
}
