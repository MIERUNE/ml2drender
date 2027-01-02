//! Circle layer. The CPU draw and GPU pixel path share paint evaluation.
//! Deferred picking uses only sizes but follows the same culling and cross-tile order.
//! Frame ordering, target composition and tile lifetimes stay with the caller.
mod cpu;
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;
mod paint;
mod query;
#[cfg(test)]
mod tests;

use super::{
    BucketFeature, Ctx, EXTENT, Layer, PaintPadHint, PaintScan, Rgba, TileFeatures, Value, color, dummy_tile, ex, num,
};
pub(crate) use cpu::draw;
use paint::{CircleDisk, CirclePaint, pad_px};
pub(super) use paint::{PAINT_SPEC, evaluate_pad_px};
pub(crate) use query::Hit;
pub(super) use query::query;

const SORT_KEY: &str = "circle-sort-key";

fn sort_across_tiles(layer: &Layer, tiles: &[TileFeatures]) -> bool {
    tiles.len() > 1 && !layer.layout(ex::style::Layout::CircleSortKey).is_feature_constant()
}

/// How circles lie on a globe: the same for the picture and for the hits.
struct OnGlobe<'a> {
    warp: &'a crate::reproject::Warp,
    world_size: f64,
    /// `circle-pitch-alignment: map`.
    flat_on_ground: bool,
    /// `circle-pitch-scale: map`.
    shrinks: bool,
}

/// The values of `circle-pitch-alignment` and `circle-pitch-scale` that follow the map.
fn follows_map(layer: &Layer, ctx: &Ctx) -> [bool; 2] {
    let is = |key, value| ctx.paint(layer, key, None, &dummy_tile()).as_str() == Some(value);
    [is(Paint::CirclePitchAlignment, "map"), !is(Paint::CirclePitchScale, "viewport")]
}

impl<'a> OnGlobe<'a> {
    fn new(layer: &Layer, ctx: &Ctx<'a>) -> Option<Self> {
        let warp = ctx.transform.warp().filter(|w| w.perspective_marks())?;
        let [flat_on_ground, shrinks] = follows_map(layer, ctx);
        Some(Self { warp, world_size: ctx.transform.world_size, flat_on_ground, shrinks })
    }

    /// The size on the screen of a circle around the world point `p`.
    fn size(&self, p: [f64; 2], size: f64) -> f64 {
        if self.shrinks { size * self.warp.globe_perspective_scale(p.map(|v| v / self.world_size)) } else { size }
    }

    fn hides(&self, p: [f64; 2]) -> bool {
        self.warp.hides(p.map(|v| v / self.world_size))
    }

    /// The corners of the parts of a circle with a radius in CSS pixels, if it lies on the ground.
    fn grid(&self, p: [f64; 2], radius: f64) -> Option<CircleGrid> {
        if !self.flat_on_ground {
            return None;
        }
        let m = p.map(|v| v / self.world_size);
        let mut angle = radius / self.warp.globe_radius_px().max(1e-6);
        if !self.shrinks {
            angle /= self.warp.globe_perspective_scale(m);
        }
        let at = |i: usize| (-1. + 2. * i as f64 / CIRCLE_STEPS as f64) * angle;
        Some(std::array::from_fn(|y| std::array::from_fn(|x| self.warp.globe_rotate_to_screen(m, at(x), at(y)))))
    }

    /// The hit of a circle at `center` in the output with a radius in CSS pixels.
    fn hit(&self, center: [f64; 2], p: [f64; 2], radius: f64, dpr: f64) -> Hit {
        match self.grid(p, radius) {
            Some(grid) => Hit::globe(center, grid),
            None => Hit::flat(center, self.size(p, radius * dpr)),
        }
    }
}

// A map-aligned circle on a globe uses the same subdivided tangent plane
// for rasterization and picking. Omit any quad crossing the horizon.
const CIRCLE_STEPS: usize = 4;
type CircleGrid = [[Option<[f64; 2]>; CIRCLE_STEPS + 1]; CIRCLE_STEPS + 1];

fn circle_triangles(grid: &CircleGrid) -> impl Iterator<Item = ([[f64; 2]; 3], [[f32; 2]; 3])> {
    let coord = |i| -1. + 2. * i as f32 / CIRCLE_STEPS as f32;
    (0..CIRCLE_STEPS).flat_map(move |y| {
        (0..CIRCLE_STEPS)
            .filter_map(move |x| {
                let (a, b, c, d) = (grid[y][x]?, grid[y][x + 1]?, grid[y + 1][x + 1]?, grid[y + 1][x]?);
                let (u, v, s, t) = (coord(x), coord(y), coord(x + 1), coord(y + 1));
                Some([([a, b, c], [[u, v], [s, v], [s, t]]), ([a, c, d], [[u, v], [s, t], [u, t]])])
            })
            .flatten()
    })
}

/// Result of mapping a padded screen clip rectangle into raw MVT tile coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawTileClip {
    /// Entire tile is inside the padded clip (or bounds cannot be narrowed safely): skip per-feature checks.
    All,
    /// Padded clip misses the tile's owned `[0, EXTENT)^2` interior completely.
    Empty,
    /// Conservative inclusive bounds `[min_x, min_y, max_x, max_y]` in raw MVT coordinates.
    Bounds([i32; 4]),
}

/// Conservatively map `clip` (expanded by `pad_px` physical pixels on all sides) into raw MVT
/// integer coordinates for a flat Mercator tile translated by `tr` world pixels.
fn circle_raw_clip(ctx: &Ctx, tf: &TileFeatures, tr: [f64; 2], clip: [usize; 4], pad_px: f64) -> RawTileClip {
    if ctx.transform.is_projected() || tf.layer.extent == 0 || !pad_px.is_finite() || pad_px < 0.0 {
        return RawTileClip::All;
    }
    let scale = EXTENT / tf.layer.extent as f64;
    let s = ctx.tile_px(&tf.tile) / EXTENT;
    if !(scale.is_finite() && scale > 0.0 && s.is_finite() && s > 0.0) {
        return RawTileClip::All;
    }
    let o = ctx.tile_origin(&tf.tile);
    let [x0, y0, x1, y1] = clip.map(|v| v as f64);
    let pad = pad_px;
    let corners = [[x0 - pad, y0 - pad], [x1 + pad, y0 - pad], [x1 + pad, y1 + pad], [x0 - pad, y1 + pad]];
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for sc in corners {
        let w = ctx.transform.screen_to_world(sc);
        let tx = (w[0] - tr[0] - o[0]) / s;
        let ty = (w[1] - tr[1] - o[1]) / s;
        if !(tx.is_finite() && ty.is_finite()) {
            return RawTileClip::All;
        }
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    if max_x < 0.0 || min_x >= EXTENT || max_y < 0.0 || min_y >= EXTENT {
        return RawTileClip::Empty;
    }
    if min_x <= 0.0 && max_x >= EXTENT && min_y <= 0.0 && max_y >= EXTENT {
        return RawTileClip::All;
    }
    let tx0 = min_x.max(0.0);
    let ty0 = min_y.max(0.0);
    let tx1 = max_x.min(EXTENT);
    let ty1 = max_y.min(EXTENT);
    let rx0 = ((tx0 - 1.0) / scale).floor();
    let ry0 = ((ty0 - 1.0) / scale).floor();
    let rx1 = ((tx1 + 1.0) / scale).ceil();
    let ry1 = ((ty1 + 1.0) / scale).ceil();
    if [rx0, ry0, rx1, ry1].iter().all(|&v| v.is_finite() && v >= i32::MIN as f64 && v <= i32::MAX as f64) {
        RawTileClip::Bounds([rx0 as i32, ry0 as i32, rx1 as i32, ry1 as i32])
    } else {
        RawTileClip::All
    }
}

fn candidates(
    layer: &Layer,
    ctx: &Ctx,
    tf: &TileFeatures,
    tr: [f64; 2],
    clip: [usize; 4],
    pad: Option<f64>,
) -> Vec<BucketFeature> {
    let bounds = match pad.map(|pad| circle_raw_clip(ctx, tf, tr, clip, pad)) {
        Some(RawTileClip::Empty) => return Vec::new(),
        Some(RawTileClip::Bounds(b)) => Some(b),
        Some(RawTileClip::All) | None => None,
    };
    ctx.bucket_features_in_bounds(layer, tf, Some(SORT_KEY), bounds)
}

/// Visit the features that `read` finds in each tile, with their values, in the order in which they are
/// drawn. Drawing and queries share it, so that the topmost circle is also the first hit.
fn visit_in_order<P: Copy>(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    read: impl Fn(&TileFeatures, [f64; 2]) -> Vec<BucketFeature>,
    mut value: impl FnMut(&TileFeatures, &BucketFeature) -> P,
    mut visit: impl FnMut(&TileFeatures, &dyn Fn([f64; 2]) -> [f64; 2], [f64; 2], &BucketFeature, P),
) {
    let sort_tiles = sort_across_tiles(layer, tiles);
    let mut batches = Vec::new();
    for tf in tiles {
        let tr = ctx.translate(layer, "circle", &tf.tile);
        let features = read(tf, tr);
        if features.is_empty() {
            continue;
        }
        let to_world = ctx.tile_to_world(&tf.tile);
        if sort_tiles {
            let values: Vec<P> = features.iter().map(|f| value(tf, f)).collect();
            batches.push((tf, to_world, tr, features, values));
        } else {
            for f in &features {
                let v = value(tf, f);
                visit(tf, &to_world, tr, f, v);
            }
        }
    }

    // Each tile is already sorted. Stable sorting equal-key runs preserves
    // tile order on ties and keeps the values with their source tile.
    let mut runs = Vec::new();
    for (tf, to_world, tr, features, values) in &batches {
        let mut offset = 0;
        for run in features.chunk_by(|a, b| a.sort_key == b.sort_key) {
            let end = offset + run.len();
            runs.push((*tf, to_world, *tr, run, &values[offset..end]));
            offset = end;
        }
    }
    crate::sort_cold_by(&mut runs, |(_, _, _, a, _), (_, _, _, b, _)| {
        a[0].sort_key.partial_cmp(&b[0].sort_key).unwrap_or(std::cmp::Ordering::Equal)
    });
    for (tf, to_world, tr, run, values) in runs {
        for (f, &v) in run.iter().zip(values) {
            visit(tf, to_world, tr, f, v);
        }
    }
}

use ex::style::Paint;
pub(crate) const KEYS: [Paint; 7] = [
    Paint::CircleRadius,
    Paint::CircleBlur,
    Paint::CircleStrokeWidth,
    Paint::CircleColor,
    Paint::CircleOpacity,
    Paint::CircleStrokeColor,
    Paint::CircleStrokeOpacity,
];
fn paint_from(row: &[Value]) -> CirclePaint {
    CirclePaint {
        radius: num(&row[0]) as f32,
        blur: num(&row[1]) as f32,
        stroke_width: num(&row[2]) as f32,
        fill: color(&row[3], num(&row[4])),
        stroke: color(&row[5], num(&row[6])),
    }
}

// Keep paint evaluation, culling and the cross-tile sort identical for both renderers.
fn visit_circles(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    mut pad_hint: Option<PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] capturing: bool,
    draw_feature: impl FnMut(&TileFeatures, &dyn Fn([f64; 2]) -> [f64; 2], [f64; 2], &BucketFeature, CirclePaint),
) {
    let dpr = ctx.transform.pixel_ratio;
    let transitioning = ctx.has_paint_transition(layer.index);
    let shared_paint = !transitioning && KEYS.iter().all(|&k| layer.paint(k).is_feature_constant());
    let shared = shared_paint.then(|| {
        let dummy = dummy_tile();
        let row = KEYS.map(|k| ctx.eval(layer.paint(k), None, &dummy, ctx.transform.zoom));
        paint_from(&row)
    });
    let const_circle_size = (!transitioning && !ctx.transform.is_projected() && PAINT_SPEC.has_constant_size(layer))
        .then(|| {
            let (radius, stroke_width) = match shared {
                Some(p) => (p.radius as f64, p.stroke_width as f64),
                None => {
                    let dummy = dummy_tile();
                    (
                        num(&ctx.eval(layer.paint(Paint::CircleRadius), None, &dummy, ctx.transform.zoom)),
                        num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, &dummy, ctx.transform.zoom)),
                    )
                }
            };
            pad_px(radius, stroke_width, dpr)
        })
        .flatten();
    #[cfg(feature = "scene-capture")]
    let const_circle_size = if capturing { None } else { const_circle_size };
    if let Some(PaintPadHint::Observe(max_pad)) = &mut pad_hint {
        if transitioning || ctx.transform.is_projected() {
            **max_pad = f64::INFINITY;
        } else if let Some(pad) = const_circle_size {
            **max_pad = max_pad.max(pad);
        }
    }
    let clip_pad_px = const_circle_size.or_else(|| match &pad_hint {
        Some(PaintPadHint::Clip(pad)) if !transitioning && !ctx.transform.is_projected() && pad.is_finite() => {
            Some(*pad)
        }
        _ => None,
    });
    #[cfg(feature = "scene-capture")]
    let clip_pad_px = if capturing { None } else { clip_pad_px };
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut scan = None;
    let observe_per_feature = matches!(pad_hint, Some(PaintPadHint::Observe(_))) && const_circle_size.is_none();
    let read = |tf: &TileFeatures, tr| candidates(layer, ctx, tf, tr, clip, clip_pad_px);
    let eval_paint = |tf: &TileFeatures, f: &BucketFeature| {
        let p = if let Some(p) = shared {
            p
        } else if transitioning {
            let row = KEYS.map(|k| ctx.paint(layer, k, Some(f), &tf.tile));
            paint_from(&row)
        } else {
            let scan = scan.get_or_insert_with(|| {
                let plan = layer.circle_plan.get_or_init(|| std::sync::Arc::new(layer.property_plan(KEYS)));
                PaintScan::new(ctx, layer, plan, &env)
            });
            paint_from(scan.evaluate(f))
        };
        if observe_per_feature && let Some(PaintPadHint::Observe(max_pad)) = &mut pad_hint {
            match pad_px(f64::from(p.radius), f64::from(p.stroke_width), dpr) {
                Some(pad) => **max_pad = max_pad.max(pad),
                None => **max_pad = f64::INFINITY,
            }
        }
        p
    };
    visit_in_order(layer, ctx, tiles, read, eval_paint, draw_feature);
}

// Visit each projected point once in feature order. Only a queryable frame
// retains visibility and per-feature radii. The grid stays lazy.
fn visit_batch(
    batch: &crate::batch::Batch,
    layer: &Layer,
    ctx: &Ctx,
    place: crate::batch::Placement,
    query: bool,
    mut visit: impl FnMut(CirclePaint, &[crate::batch::P]),
) -> Option<crate::batch::BatchHits> {
    use crate::batch::{BatchHits, CHUNK, Parts, Reach, place_in_chunk};
    let env = ctx.eval_environment(ctx.transform.zoom.floor());
    let visible = |row: &crate::batch::Row| {
        !row.points().is_empty()
            && layer
                .filter()
                .is_none_or(|filter| filter.evaluate(&env.context().with_feature(&row.feature().feature)).is_truthy())
    };
    let shown = query.then(|| Parts::new(batch.rows.iter().map(|r| visible(r))));
    let mut widths = query.then(|| vec![Reach::Same(0.); batch.rows.len().div_ceil(CHUNK)]);
    let tile = dummy_tile();
    let paint = |feature| paint_from(&KEYS.map(|key| ctx.paint(layer, key, feature, &tile)));
    let shared = (!ctx.has_paint_transition(layer.index) && KEYS.iter().all(|&k| layer.paint(k).is_feature_constant()))
        .then(|| paint(None));
    for (slot, row) in batch.rows.iter().enumerate() {
        if !shown.as_ref().map_or_else(|| visible(row), |s| *s.get(slot)) {
            continue;
        }
        let p = shared.unwrap_or_else(|| paint(Some(row.feature())));
        if let Some(widths) = &mut widths {
            let (chunk, i) = place_in_chunk(slot);
            widths[chunk].record(i, ((p.radius + p.stroke_width) as f64 * ctx.transform.pixel_ratio) as f32);
        }
        visit(p, row.points());
    }
    shown.map(|shown| BatchHits {
        rows: batch.rows.clone(),
        shown,
        grid: batch.grid.clone(),
        place,
        reach: widths,
        zoom: ctx.transform.zoom,
    })
}

pub(crate) fn draw_batch(
    target: &mut crate::render::Target,
    batch: &crate::batch::Batch,
    layer: &Layer,
    ctx: &Ctx,
    place: crate::batch::Placement,
    query: bool,
) -> Option<crate::batch::BatchHits> {
    visit_batch(batch, layer, ctx, place, query, |paint, points| {
        let centers =
            points.iter().map(|&p| place.screen(p)).filter(|c| c.iter().all(|v| v.is_finite())).map(|c| (c, c));
        cpu::disks(
            target,
            paint,
            ctx.transform.pixel_ratio,
            &None,
            centers,
            None,
            #[cfg(feature = "scene-capture")]
            None,
        );
    })
}
