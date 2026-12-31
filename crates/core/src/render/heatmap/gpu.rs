//! Prototype: heatmaps for a GPU, which adds the kernels and looks up their colors.
use super::*;
use crate::Error;
use crate::render::{
    gpu::{Channel, HeldTile, Keys, Shared, TileShapes, tile_shapes},
    point_bucket::{PointBucket, PointLayer},
};
use crate::tile::RenderTile;

pub(in crate::render) const CHANNELS: &[Keys] = &[(Channel::Kernel, &[Paint::HeatmapWeight, Paint::HeatmapRadius])];

pub(in crate::render) struct Heatmap;

impl PointLayer for Heatmap {
    const KIND: &'static str = "kernel";
    const LAYER: &'static str = "heatmap";
    const SORT_KEY: Option<&'static str> = None;
}

pub(in crate::render) type HeatmapBucket = PointBucket<Heatmap>;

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
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
) -> Result<Option<(Vec<TileShapes>, Heat)>, Error> {
    let number = |key| num(&ctx.paint(layer, key, None, &crate::render::dummy_tile())) as f32;
    let opacity = number(Paint::HeatmapOpacity);
    if opacity == 0. || clip[2] < 4 || clip[3] < 4 {
        return Ok(None);
    }
    let shapes = tile_shapes(layer, ctx, tiles, clip, shared, held, |tf| HeatmapBucket::with_points(layer, ctx, tf))?;
    let ramp = color_ramp(layer, ctx);
    if shapes.is_empty() && ramp[0] == [0.; 4] {
        return Ok(None);
    }
    let numbers = std::iter::once(opacity).chain(ramp.into_iter().flatten()).collect();
    Ok(Some((shapes, Heat { intensity: number(Paint::HeatmapIntensity), numbers })))
}
