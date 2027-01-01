//! Prototype: heatmaps for a GPU, which adds the kernels and looks up their colors.
use super::*;
use crate::Error;
use crate::render::{
    bucket::BucketFeature,
    changes::Revision,
    gpu::{Channel, HeldTile, Keys, Shared, TileShapes, tile_shapes},
    point_bucket::{PointBucket, PointLayer, Points},
};
use crate::tile::RenderTile;
use std::rc::Rc;

pub(in crate::render) const CHANNELS: &[Keys] = &[(Channel::Kernel, &[Paint::HeatmapWeight, Paint::HeatmapRadius])];

impl PointLayer for geometry::Mode {
    const KIND: &'static str = "kernel";
    const LAYER: &'static str = "heatmap";

    /// The others become segments or strips instead.
    fn draws(&self, feature: &BucketFeature) -> bool {
        !self.extended(feature.ty)
    }
}

/// Offsets in the fixed part of the buffer. Features near the viewport
/// boundary need clipping again on a pan, even if they emitted nothing before.
#[derive(Clone, Copy)]
struct Edge {
    tile: usize,
    feature: usize,
    before: usize,
}

#[derive(PartialEq)]
struct Inputs {
    mode: geometry::Mode,
    zoom: f64,
    bearing: f64,
    ratio: f64,
    size: [usize; 2],
    tiles: Vec<(RenderTile, Revision, f32, f32)>,
}

pub(crate) struct SpanCache {
    inputs: Inputs,
    center: [f64; 2],
    edges: Vec<Edge>,
    fixed: usize,
}

const RAMP: usize = 1 + 256 * 4;

fn append(numbers: &mut Vec<[u32; 1]>, k: geometry::Kernel, shift: [f32; 2]) {
    let [x, y] = k.center;
    let [c, s] = k.axis;
    let [a, b] = k.half;
    let row = [x - shift[0], y - shift[1], c, s, a, b, k.sigma, k.weight];
    numbers.extend(row.map(|x| [x.to_bits()]));
}

/// How a heatmap turns the density of its kernels into colors.
pub(crate) struct Heat {
    pub(crate) intensity: f32,
    /// Opacity, 256 premultiplied colors, then eight floats per segment or strip.
    pub(crate) numbers: Vec<[u32; 1]>,
    pub(crate) spans: usize,
    pub(crate) shift: [f32; 2],
    pub(crate) pieces: Vec<[usize; 2]>,
    pub(crate) cache: Option<SpanCache>,
}

/// The kernels of `layer` and how they differ from what is `held`. `None` if nothing shows. On a globe, `in_view` has
/// the tiles as the camera shows them, for lines and areas, which are in pixels. On a tilted flat map, it has them from
/// above, with all of the ground that shows.
pub(crate) fn gpu_heatmap<'a>(
    layer: &Layer,
    (ctx, tiles): (&Ctx, &[TileFeatures]),
    in_view: Option<(&Ctx, &[TileFeatures])>,
    clip: [usize; 4],
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
    previous: Option<(&SpanCache, &[[u32; 1]])>,
) -> Result<Option<(Vec<TileShapes>, Heat)>, Error> {
    let number = |key| num(&ctx.paint(layer, key, None, &crate::render::dummy_tile())) as f32;
    let opacity = number(Paint::HeatmapOpacity);
    if opacity == 0. || clip[2] < 4 || clip[3] < 4 {
        return Ok(None);
    }
    let intensity = number(Paint::HeatmapIntensity);
    let mode = geometry::Mode::of(layer, ctx);
    let ramp = color_ramp(layer, ctx);
    let mut numbers: Vec<_> =
        std::iter::once(opacity).chain(ramp.into_iter().flatten()).map(|v| [v.to_bits()]).collect();
    let (view_ctx, view_tiles) = in_view.unwrap_or((ctx, tiles));
    let t = view_ctx.transform;
    let cacheable = mode != geometry::Mode::Point
        && t.warp().is_none()
        && [Paint::HeatmapWeight, Paint::HeatmapRadius]
            .into_iter()
            .all(|key| layer.paint(key).is_feature_constant() && !ctx.has_paint_transition_key(layer.index, key));
    let mut inputs = Inputs {
        mode,
        zoom: t.zoom,
        bearing: t.bearing_rad,
        ratio: t.pixel_ratio,
        size: t.pixel_size(),
        tiles: Vec::new(),
    };
    // What the spans of a tile depend on, if they are kept.
    let constant = |tf: &TileFeatures, bucket: &PointBucket| {
        let paint = |key| num(&ctx.paint(layer, key, None, &tf.tile)) as f32;
        (tf.tile, bucket.edits.log.now(), paint(Paint::HeatmapRadius), paint(Paint::HeatmapWeight) * intensity)
    };
    let mut buckets = Vec::new();
    let shapes = tile_shapes(layer, ctx, tiles, clip, shared, held, |tf| {
        let bucket = PointBucket::of(layer, ctx, tf, None);
        if mode == geometry::Mode::Point {
            return (!bucket.is_empty()).then(|| Rc::new(Points(bucket, mode)));
        }
        // A segment can cross the tile without a single vertex inside it.
        if cacheable && in_view.is_none() {
            inputs.tiles.push(constant(tf, &bucket));
        }
        let points =
            bucket.features().iter().any(|f| !mode.extended(f.ty) && tf.points_in_tile(f.index).next().is_some());
        buckets.push(bucket.clone());
        points.then(|| Rc::new(Points(bucket, mode)))
    })?;

    // The points of a tile that shows on both sides of a globe are there once, but not its lines and areas.
    let tiles = view_tiles;
    if in_view.is_some() && mode != geometry::Mode::Point {
        buckets = tiles.iter().map(|tf| PointBucket::of(layer, ctx, tf, None)).collect();
        if cacheable {
            inputs.tiles = tiles.iter().zip(&buckets).map(|(tf, bucket)| constant(tf, bucket)).collect();
        }
    }

    let mut center = t.center;
    let mut shift = [0.; 2];
    let mut edges = Vec::new();
    let reuse = previous.filter(|(old, _)| cacheable && old.inputs == inputs).and_then(|(old, words)| {
        let [x, y] = t.world_to_screen(old.center);
        let [w, h] = t.pixel_size().map(|d| d as f64);
        let delta = [x - w * 0.5, y - h * 0.5];
        delta.iter().all(|v| v.abs() <= geometry::PAN).then_some((old, words, delta))
    });
    // Keep the interior at fixed offsets. An edge entering or leaving the
    // viewport would otherwise shift and re-upload the rest of the buffer.
    if let Some((old, words, delta)) = reuse {
        center = old.center;
        shift = delta.map(|v| v as f32);
        numbers.reserve(words.len() - RAMP);
        numbers.extend_from_slice(&words[RAMP..RAMP + old.fixed * 8]);
        edges.clone_from(&old.edges);
    } else {
        for (tile, (tf, bucket)) in tiles.iter().zip(buckets).enumerate() {
            for f in bucket.features() {
                if !mode.extended(f.ty) {
                    continue;
                }
                let start = numbers.len();
                let emit = |k| append(&mut numbers, k, shift);
                if cacheable {
                    let (_, _, radius, weight) = inputs.tiles[tile];
                    if geometry::visit::<true>(view_ctx, tf, f.index, mode, radius, weight, emit) {
                        edges.push(Edge { tile, feature: f.index, before: (start - RAMP) / 8 });
                    }
                } else {
                    let paint = |key| num(&ctx.paint(layer, key, Some(f), &tf.tile)) as f32;
                    geometry::visit::<false>(
                        view_ctx,
                        tf,
                        f.index,
                        mode,
                        paint(Paint::HeatmapRadius),
                        paint(Paint::HeatmapWeight) * intensity,
                        emit,
                    );
                }
            }
        }
    }
    // Interleave the two ranges in original order. R16Float addition is
    // sensitive to order where the kernels of several features overlap.
    let fixed = (numbers.len() - RAMP) / 8;
    let mut pieces = Vec::<[usize; 2]>::new();
    let mut draw = |start, end| {
        if start == end {
            return;
        }
        if let Some([base, count]) = pieces.last_mut()
            && *base + *count == start
        {
            *count += end - start;
        } else {
            pieces.push([start, end - start]);
        }
    };
    let mut cursor = 0;
    for edge in &edges {
        let start = (numbers.len() - RAMP) / 8;
        let (_, _, radius, weight) = inputs.tiles[edge.tile];
        geometry::visit::<false>(view_ctx, &tiles[edge.tile], edge.feature, mode, radius, weight, |k| {
            append(&mut numbers, k, shift)
        });
        let end = (numbers.len() - RAMP) / 8;
        if start != end {
            draw(cursor, edge.before);
            draw(start, end);
            cursor = edge.before;
        }
    }
    draw(cursor, fixed);
    let spans = (numbers.len() - RAMP) / 8;
    if spans == 0 && shapes.is_empty() && ramp[0] == [0.; 4] {
        return Ok(None);
    }
    let cache = cacheable.then_some(SpanCache { inputs, center, edges, fixed });
    Ok(Some((shapes, Heat { intensity, numbers, spans, shift, pieces, cache })))
}
