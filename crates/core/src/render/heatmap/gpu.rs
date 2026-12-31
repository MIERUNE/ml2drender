//! Prototype: heatmaps for a GPU, which adds the kernels and looks up their colors.
use super::*;
use crate::Error;
use crate::render::{
    bucket::BucketFeature,
    gpu::{HeldTile, Shared, TileShapes, tile_shapes},
    point_bucket::{PointBucket, PointLayer, Points},
};
use crate::tile::RenderTile;
use std::rc::Rc;

impl PointLayer for geometry::Mode {
    const KIND: &'static str = "kernel";
    const LAYER: &'static str = "heatmap";

    /// The others become segments or strips instead.
    fn draws(&self, feature: &BucketFeature) -> bool {
        !self.extended(feature.ty)
    }
}

/// How a heatmap turns the density of its kernels into colors.
pub(crate) struct Heat {
    pub(crate) intensity: f32,
    /// Opacity, 256 premultiplied colors, then eight floats per segment or strip.
    pub(crate) numbers: Vec<f32>,
    pub(crate) spans: usize,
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
    let intensity = number(Paint::HeatmapIntensity);
    let mode = geometry::Mode::of(layer, ctx);
    let ramp = color_ramp(layer, ctx);
    let mut numbers: Vec<_> = std::iter::once(opacity).chain(ramp.into_iter().flatten()).collect();
    let mut spans = 0;
    let shapes = tile_shapes(layer, ctx, tiles, clip, shared, held, |tf| {
        let bucket = PointBucket::of(layer, ctx, tf, None);
        if mode == geometry::Mode::Point {
            return (!bucket.is_empty()).then(|| Rc::new(Points(bucket, mode)));
        }
        // A segment can cross the tile without a single vertex inside it.
        let mut points = false;
        for f in bucket.features() {
            if !mode.extended(f.ty) {
                points |= tf.points_in_tile(f.index).next().is_some();
                continue;
            }
            let paint = |key| num(&ctx.paint(layer, key, Some(f), &tf.tile)) as f32;
            let weight = paint(Paint::HeatmapWeight) * intensity;
            geometry::visit(ctx, tf, f.index, mode, paint(Paint::HeatmapRadius), weight, |k| {
                numbers.extend(k.center);
                numbers.extend(k.axis);
                numbers.extend(k.half);
                numbers.extend([k.sigma, k.weight]);
                spans += 1;
            });
        }
        points.then(|| Rc::new(Points(bucket, mode)))
    })?;
    if spans == 0 && shapes.is_empty() && ramp[0] == [0.; 4] {
        return Ok(None);
    }
    Ok(Some((shapes, Heat { intensity, numbers, spans })))
}
