//! Prototype: heatmaps for a GPU, which adds the kernels and looks up their colors.
use super::*;
use crate::Error;
use crate::feature_state::FeatureStateKey;
use crate::render::{
    bucket::BucketFeature,
    changes::ChangeLog,
    circle::gpu::CircleBucket,
    gpu::{HeldTile, Mesh, Shapes, TileShapes, tile_shapes},
};
use crate::tile::RenderTile;
use std::rc::Rc;

/// The points of a tile, each with a kernel instead of a circle.
struct Kernels(Rc<CircleBucket>);

impl Shapes for Kernels {
    const KIND: &'static str = "kernel";
    const LAYER: &'static str = "heatmap";
    const STRIDE: usize = CircleBucket::STRIDE;
    const CLEARS: bool = true;
    const INDEXED: bool = false;
    const CLIPPED: bool = false;
    type Scratch = ();

    fn slots(&self) -> usize {
        self.0.slots()
    }

    fn feature(&self, slot: usize) -> &BucketFeature {
        self.0.feature(slot)
    }

    fn log(&self) -> &ChangeLog<usize> {
        self.0.log()
    }

    fn add(&self, slot: usize, base: u32, mesh: &mut Mesh, scratch: &mut ()) {
        self.0.add(slot, base, mesh, scratch);
    }
}

/// How a heatmap turns the density of its kernels into colors.
pub(crate) struct Heat {
    pub(crate) intensity: f32,
    /// The opacity, and the premultiplied colors of 256 densities.
    pub(crate) numbers: Vec<f32>,
}

/// The kernels of `layer` and how they differ from what is `held`. `None` if nothing shows.
pub(crate) fn gpu_heatmap<'a>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    states: &ChangeLog<FeatureStateKey>,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Option<(Vec<TileShapes>, Heat)>, Error> {
    let number = |key| num(&ctx.paint(layer, key, None, &crate::render::dummy_tile())) as f32;
    let opacity = number(Paint::HeatmapOpacity);
    if opacity == 0. || clip[2] < 4 || clip[3] < 4 {
        return Ok(None);
    }
    let shapes = tile_shapes(layer, ctx, tiles, clip, states, held, |tf| {
        CircleBucket::with_points(layer, ctx, tf).map(|bucket| Rc::new(Kernels(bucket)))
    })?;
    let ramp = color_ramp(layer, ctx);
    if shapes.is_empty() && ramp[0] == [0.; 4] {
        return Ok(None);
    }
    let numbers = std::iter::once(opacity).chain(ramp.into_iter().flatten()).collect();
    Ok(Some((shapes, Heat { intensity: number(Paint::HeatmapIntensity), numbers })))
}
