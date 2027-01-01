//! GL JS picks the buffered centerline. Dashes, cap and join styles only affect paint.
use super::*;
use crate::query::{Bounds, Point};

impl LineBucket {
    // Index each source path once before any thin-line drawing or fallback.
    // Tessellation can insert extra vertices at sharp corners and round joins.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn capture(
        &self,
        index: &mut crate::FeatureIndex,
        layer: &Layer,
        ctx: &Ctx,
        tf: &TileFeatures,
        tr: P,
        shared: Option<LinePaint>,
        subset: Subset,
    ) {
        index.begin_tile(tf.mask);
        let transform = ctx.transform;
        index.line_plane(transform.warp().and_then(|warp| warp.plane()));
        let mut paths = CapturePaths::new(ctx, &tf.tile, tr);
        let transitioning = ctx.has_paint_transition(layer.index);
        let const_dim = |key| {
            (!transitioning && layer.paint(key).is_feature_constant())
                .then(|| num(&ctx.paint(layer, key, None, &tf.tile)))
        };
        let const_width = shared.map(|p| p.width).or_else(|| const_dim(Paint::LineWidth));
        let const_gap = shared.map(|p| p.gap).or_else(|| const_dim(Paint::LineGapWidth));
        let const_offset = shared.map(|p| p.offset).or_else(|| const_dim(Paint::LineOffset));
        let dimensions = |f: &BucketFeature| {
            let width = const_width.unwrap_or_else(|| num(&ctx.paint(layer, Paint::LineWidth, Some(f), &tf.tile)));
            let gap = const_gap.unwrap_or_else(|| num(&ctx.paint(layer, Paint::LineGapWidth, Some(f), &tf.tile)));
            let offset = const_offset.unwrap_or_else(|| num(&ctx.paint(layer, Paint::LineOffset, Some(f), &tf.tile)));
            let half = if gap > 0. { gap / 2. + width } else { width / 2. };
            (if width > 0. { half * transform.pixel_ratio } else { 0. }, offset)
        };
        let geom = self.geom.borrow();
        let lines = geom.lines();
        let mut unpacked = Vec::new();
        let mut add_feature = |fl: FeatureLines| {
            let f = &self.features[fl.feature_index()];
            let (radius, offset) = dimensions(f);
            paths.feature(&geom, fl, offset, &mut unpacked, LineCapture::Query(index, radius));
            index.finish_feature(tf, f);
        };
        let Some(subset) = subset else {
            return lines.iter().copied().for_each(add_feature);
        };
        for (_, source_index) in subset {
            if let Ok(feature) = self.features.binary_search_by_key(source_index, |f| f.index)
                && let Ok(i) = lines.binary_search_by_key(&feature, |fl| fl.feature_index())
            {
                add_feature(lines[i]);
            }
        }
    }
}

pub(in crate::render) fn query(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: Subset,
    index: &mut crate::FeatureIndex,
) {
    let shared_dims = shared_line_dims(layer, ctx);
    for tf in tiles {
        let subset = subset_in_tile(subset, tf.tile);
        if subset.is_some_and(<[_]>::is_empty) {
            continue;
        }
        let tile_clip = tf.mask.rectangle_clip(clip).unwrap_or(clip);
        if tile_clip[0] >= tile_clip[2] || tile_clip[1] >= tile_clip[3] {
            continue;
        }
        let cached = cached_lines(layer, ctx, tf);
        if cached.as_deref().is_some_and(LineBucket::is_empty) {
            continue;
        }
        if cached.is_none() && ctx.known_empty(layer, tf.tile) {
            tf.store_geometry(layer, ctx, 0.0, false, LineBucket::empty(&tf.tile));
            continue;
        }
        let bucket = match cached {
            Some(bucket) => bucket,
            None => {
                let bucket = tf.store_geometry(layer, ctx, 0.0, false, LineBucket::new(layer, ctx, tf, true));
                if bucket.is_empty() {
                    continue;
                }
                bucket
            }
        };
        let tr = ctx.translate(layer, "line", &tf.tile);
        bucket.capture(index, layer, ctx, tf, tr, shared_dims, subset);
    }
}

pub(crate) fn intersects(a: Point, b: Point, radius: f64, [l, t, r, bottom]: Bounds) -> bool {
    let [x, y] = a;
    let dx = b[0] - x;
    let dy = b[1] - y;
    let len2 = dx * dx + dy * dy;
    let radius2 = radius * radius;
    let near = |[u, v]: Point| {
        let k = if len2 == 0. { 0. } else { (((u - x) * dx + (v - y) * dy) / len2).clamp(0., 1.) };
        (u - (x + dx * k)).powi(2) + (v - (y + dy * k)).powi(2) < radius2
    };
    if l == r && t == bottom {
        return near([l, t]);
    }
    // A crossing can be far from every endpoint and corner. Test the box axes
    // and the segment normal before measuring distances between disjoint shapes.
    let corners = [[l, t], [r, t], [r, bottom], [l, bottom]];
    if x.min(b[0]) <= r && x.max(b[0]) >= l && y.min(b[1]) <= bottom && y.max(b[1]) >= t {
        let side = corners.map(|[u, v]| (v - y) * dx - (u - x) * dy);
        if side.iter().any(|&d| d >= 0.) && side.iter().any(|&d| d <= 0.) {
            return true;
        }
    }
    let near_box = |[u, v]: Point| (u - u.clamp(l, r)).powi(2) + (v - v.clamp(t, bottom)).powi(2) < radius2;
    near_box(a) || near_box(b) || corners.into_iter().any(near)
}
