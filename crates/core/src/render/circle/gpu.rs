//! Prepare circles either in tile units or in a single cross-tile draw.
use super::*;
use crate::Error;
use crate::render::{
    gpu::{Channel, HeldTile, Keys, Shade, Shared, TileShapes, tile_shapes},
    point_bucket::{PointBucket, PointLayer, Points},
};
use crate::tile::RenderTile;
use ex::style::Paint;
use std::rc::Rc;

struct Circle;

impl PointLayer for Circle {
    const KIND: &'static str = "point";
    const LAYER: &'static str = "circle";
}

const CIRCLE: &[Keys] = &[
    (Channel::Faint, &[Paint::CircleOpacity, Paint::CircleColor]),
    (Channel::Disk, &[Paint::CircleRadius, Paint::CircleStrokeWidth, Paint::CircleBlur]),
    (Channel::Faint, &[Paint::CircleStrokeOpacity, Paint::CircleStrokeColor]),
];

/// An active transition can still draw a stroke after its width was removed.
/// Edit-time plan invalidation only sees the style, without a frame context.
pub(in crate::render) fn channels(layer: &Layer, ctx: Option<&Ctx>) -> &'static [Keys] {
    let stroke = [Paint::CircleStrokeWidth, Paint::CircleStrokeColor, Paint::CircleStrokeOpacity];
    if layer.paint_properties().is_set(Paint::CircleStrokeWidth)
        || ctx.is_some_and(|ctx| stroke.iter().any(|&key| ctx.has_paint_transition_key(layer.index, key)))
    {
        CIRCLE
    } else {
        &CIRCLE[..2]
    }
}

/// How far a circle reaches, its soft edge, and where its stroke starts, for the shader.
pub(in crate::render) fn disk([radius, stroke_width, blur]: [f64; 3], pixel_ratio: f64) -> Shade {
    let d = CircleDisk::new(radius as f32, stroke_width as f32, blur as f32, pixel_ratio);
    let size = d.size as f32;
    // Without an extent the rest may not be a number.
    if !(size > 0. && size.is_finite()) {
        return [if size < 0. { size } else { 0. }, 0., 0., 0.];
    }
    [size, d.blur, d.shader_edge(), 0.]
}

/// Screen position, size, blur, two RGBA8 colors, the inner edge and how large things look there.
pub(crate) type CircleRow = [u32; 8];

pub(crate) enum Prepared {
    Tiles(Vec<TileShapes>),
    /// Already indexed while visiting the globally sorted points, even when all are clipped.
    Pixels(Vec<CircleRow>),
}

/// Whether the circles lie on the ground of a globe or a tilted map, and whether they shrink with the distance.
pub(crate) fn on_ground(layer: &Layer, ctx: &Ctx) -> [bool; 2] {
    follows_map(layer, ctx)
}

/// `in_view` has the tiles as the camera shows them, for circles that are placed in pixels.
pub(crate) fn prepare<'a>(
    layer: &Layer,
    (ctx, tiles, clip): (&Ctx, &[TileFeatures], [usize; 4]),
    in_view: (&Ctx, &[TileFeatures], [usize; 4]),
    shared: &Shared,
    held: impl Fn(RenderTile) -> Option<&'a HeldTile>,
    index: Option<&mut crate::FeatureIndex>,
) -> Result<Prepared, Error> {
    if ctx.transform.is_projected() || sort_across_tiles(layer, tiles) {
        return Ok(Prepared::Pixels(in_pixels(layer, in_view, index)));
    }
    tile_shapes(layer, ctx, tiles, clip, shared, held, |tf| {
        let bucket = PointBucket::of(layer, ctx, tf, Some(SORT_KEY));
        (!bucket.is_empty()).then(|| Rc::new(Points(bucket, Circle)))
    })
    .map(Prepared::Tiles)
}

/// One instance per point. Queries keep the original f64 positions.
fn in_pixels(
    layer: &Layer,
    (ctx, tiles, clip): (&Ctx, &[TileFeatures], [usize; 4]),
    mut index: Option<&mut crate::FeatureIndex>,
) -> Vec<CircleRow> {
    if let Some(index) = &mut index {
        index.begin_layer(layer, clip);
    }
    let dpr = ctx.transform.pixel_ratio;
    let globe = OnGlobe::new(layer, ctx);
    let mut rows = Vec::new();
    visit_circles(
        layer,
        ctx,
        tiles,
        clip,
        None,
        #[cfg(feature = "scene-capture")]
        false,
        |tf, to_world, tr, f, p| {
            let disk = CircleDisk::new(p.radius, p.stroke_width, p.blur, dpr);
            let (size, blur, edge) = (disk.size, disk.blur, disk.shader_edge());
            let fill = pack(p.fill);
            let stroke = pack(p.stroke);
            for pt in tf.points_in_tile(f.index) {
                let w = to_world(pt);
                if globe.is_some() && ctx.transform.on_map(w).is_none() {
                    continue;
                }
                let shifted = [w[0] + tr[0], w[1] + tr[1]];
                let [x, y] = ctx.transform.world_to_screen(shifted);
                if !x.is_finite() || !y.is_finite() || globe.as_ref().is_some_and(|globe| globe.hides(shifted)) {
                    continue;
                }
                let size = globe.as_ref().map_or(size, |globe| globe.size(shifted, size));
                let scale = ctx.scale_at(shifted);
                if let Some(index) = &mut index {
                    index.scale_there = scale;
                    index.circle(Hit::flat([x, y], size));
                }
                append(&mut rows, clip, [x, y], size, blur, fill, stroke, edge, scale);
            }
            if let Some(index) = &mut index {
                index.finish_feature(tf, f);
            }
        },
    );
    rows
}

#[expect(clippy::too_many_arguments)]
fn append(
    rows: &mut Vec<CircleRow>,
    clip: [usize; 4],
    [x, y]: [f64; 2],
    size: f64,
    blur: f32,
    fill: u32,
    stroke: u32,
    edge: f32,
    scale: f64,
) {
    if size > 0.
        && size.is_finite()
        && x + size > clip[0] as f64
        && y + size > clip[1] as f64
        && x - size < (clip[2] as f64)
        && y - size < (clip[3] as f64)
    {
        rows.push([
            (x as f32).to_bits(),
            (y as f32).to_bits(),
            (size as f32).to_bits(),
            blur.to_bits(),
            fill,
            stroke,
            edge.to_bits(),
            (scale as f32).to_bits(),
        ]);
    }
}

pub(crate) fn batch(
    batch: &crate::batch::Batch,
    layer: &Layer,
    ctx: &Ctx,
    place: crate::batch::Placement,
    clip: [usize; 4],
    query: bool,
) -> (Vec<CircleRow>, Option<crate::batch::BatchHits>) {
    let mut rows = Vec::new();
    let hits = visit_batch(batch, layer, ctx, place, query, |paint, points| {
        let disk = CircleDisk::new(paint.radius, paint.stroke_width, paint.blur, ctx.transform.pixel_ratio);
        let (fill, stroke) = (pack(paint.fill), pack(paint.stroke));
        for &p in points {
            append(&mut rows, clip, place.screen(p), disk.size, disk.blur, fill, stroke, disk.shader_edge(), 1.);
        }
    });
    (rows, hits)
}

fn pack(c: [f32; 4]) -> u32 {
    u32::from_le_bytes(c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8))
}
