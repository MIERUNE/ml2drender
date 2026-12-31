//! Prototype: solid fills for a GPU.
use super::*;
use crate::Error;
use crate::feature_state::FeatureStateKey;
use crate::render::{
    changes::ChangeLog,
    gpu::{HeldTile, Mesh, Outline, Shapes, TileShapes, tile_shapes},
};

/// Buffers for triangulation.
#[derive(Default)]
pub(crate) struct Shaper {
    pub(super) earcut: Option<earcut::Earcut<f64>>,
    pub(super) holes: Vec<usize>,
    pub(super) scratch: Vec<usize>,
}

/// A vertex from which an edge of the outline leads to the next one.
const EDGE: u32 = 1 << 31;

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

    fn add(&self, slot: usize, mut base: u32, mesh: &mut Mesh, Shaper { earcut, holes, scratch }: &mut Shaper) {
        assert!((slot as u32) < EDGE >> 1, "too many fills in a tile");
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
            mesh.indices.extend(triangles.iter().map(|&i| base + i as u32));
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
    let limits = [(lp.has_pattern, "fill-pattern"), (lp.rounding.is_some(), "rounded corners")];
    if let Some((_, what)) = limits.iter().find(|(set, _)| *set) {
        return Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    }
    let outline = match (lp.antialias, lp.outline_hidden) {
        (false, _) => Outline::None,
        (true, true) => Outline::Outside,
        (true, false) => Outline::Everywhere,
    };
    let mut shapes = tile_shapes(layer, ctx, tiles, clip, states, held, |tf| {
        Some(fill_bucket_for_tile(layer, ctx, tf, None)).filter(|bucket| !bucket.groups.is_empty())
    })?;
    shapes.iter_mut().for_each(|tile| tile.outline = outline);
    Ok(shapes)
}
