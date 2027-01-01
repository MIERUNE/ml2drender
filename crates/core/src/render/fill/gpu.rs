//! Prototype: solid fills for a GPU.
use super::*;
use crate::Error;
use crate::render::{
    changes::ChangeLog,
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
