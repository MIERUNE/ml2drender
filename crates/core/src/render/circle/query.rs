//! Index circles without repainting them, and intersect flat or globe hits.
use super::*;
use crate::query::Bounds;
use crate::render::{Subset, subset_in_tile};

pub(in crate::render) fn query(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: Subset,
    index: &mut crate::FeatureIndex,
) {
    use ex::style::Paint;
    let dpr = ctx.transform.pixel_ratio;
    // On the way from one size to another, each feature has its own.
    let const_size = [Paint::CircleRadius, Paint::CircleStrokeWidth]
        .iter()
        .all(|&key| layer.paint(key).is_feature_constant() && !ctx.has_paint_transition_key(layer.index, key))
        .then(|| {
            let dummy = dummy_tile();
            let r = num(&ctx.eval(layer.paint(Paint::CircleRadius), None, &dummy, ctx.transform.zoom)) as f32;
            let sw = num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, &dummy, ctx.transform.zoom)) as f32;
            (r, sw)
        });
    let globe = OnGlobe::new(layer, ctx);
    let const_pad = const_size.and_then(|(r, sw)| pad_px(r as f64, sw as f64, dpr));
    let index_feature =
        |tf: &TileFeatures, to_world: &dyn Fn([f64; 2]) -> [f64; 2], tr: [f64; 2], f: &BucketFeature, size: f64| {
            for pt in tf.points_in_tile(f.index) {
                let w = to_world(pt);
                let Some(c) = ctx.transform.on_map(w) else {
                    continue;
                };
                let shifted = [w[0] + tr[0], w[1] + tr[1]];
                let c = if tr == [0.0; 2] { c } else { ctx.transform.world_to_screen(shifted) };
                if !c[0].is_finite() || globe.as_ref().is_some_and(|globe| globe.hides(shifted)) {
                    continue;
                }
                #[cfg(feature = "gpu-prototype")]
                if index.hides_marks {
                    index.scale_there = ctx.scale_at(shifted);
                }
                index.circle(match &globe {
                    Some(globe) => globe.hit(c, shifted, size / dpr, dpr),
                    None => Hit::flat(c, size),
                });
            }
            index.finish_feature(tf, f);
        };
    let read = |tf: &TileFeatures, tr| {
        if let Some(subset) = subset_in_tile(subset, tf.tile) {
            return subset.iter().filter_map(|&(_, i)| ctx.prepare_bucket_feature(layer, tf, i)).collect();
        }
        candidates(layer, ctx, tf, tr, clip, const_pad)
    };
    let size_of = |tf: &TileFeatures, f: &BucketFeature| {
        let (r, sw) = const_size.unwrap_or_else(|| {
            [Paint::CircleRadius, Paint::CircleStrokeWidth]
                .map(|key| num(&ctx.paint(layer, key, Some(f), &tf.tile)) as f32)
                .into()
        });
        (r + sw) as f64 * dpr
    };
    visit_in_order(layer, ctx, tiles, read, size_of, index_feature);
}

pub(crate) struct Hit {
    center: [f64; 2],
    radius: f64,
    grid: Option<Box<CircleGrid>>,
}

impl Hit {
    pub(super) fn flat(center: [f64; 2], radius: f64) -> Self {
        Self { center, radius, grid: None }
    }

    pub(super) fn globe(center: [f64; 2], grid: CircleGrid) -> Self {
        let radius =
            grid.iter().flatten().flatten().map(|p| (p[0] - center[0]).hypot(p[1] - center[1])).fold(0., f64::max);
        Self { center, radius, grid: Some(Box::new(grid)) }
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn center(&self) -> [f64; 2] {
        self.center
    }

    pub(crate) fn bounds(&self) -> Bounds {
        let [x, y] = self.center;
        let r = self.radius;
        [x - r, y - r, x + r, y + r]
    }

    pub(crate) fn visible(&self, clip: Bounds) -> bool {
        self.radius > 0. && (self.grid.is_some() || self.radius.is_finite()) && self.intersects(clip)
    }

    pub(crate) fn intersects(&self, [left, top, right, bottom]: Bounds) -> bool {
        let [x, y] = self.center;
        let dx = x - x.clamp(left, right);
        let dy = y - y.clamp(top, bottom);
        dx * dx + dy * dy < self.radius * self.radius
            && self.grid.as_ref().is_none_or(|grid| {
                circle_triangles(grid).any(|(p, uv)| intersects_triangle(p, uv, [left, top, right, bottom]))
            })
    }
}

// Clip the projected triangle to the query, carrying its unit-disk coordinates.
// Every triangle lies in one quadrant, so the nearest point to the origin is
// on a clipped edge. A point query can leave an edge of length zero.
fn intersects_triangle(p: [[f64; 2]; 3], uv: [[f32; 2]; 3], bounds: Bounds) -> bool {
    let mut polygon = [[0.0f64; 4]; 7];
    for i in 0..3 {
        polygon[i] = [p[i][0], p[i][1], uv[i][0] as f64, uv[i][1] as f64];
    }
    let mut len = 3usize;
    let mut clipped = [[0.0f64; 4]; 7];
    for (i, edge) in bounds.into_iter().enumerate() {
        let axis = i % 2;
        let inside = |v: [f64; 4]| if i < 2 { v[axis] >= edge } else { v[axis] <= edge };
        if len == 0 {
            return false;
        }
        let mut a = polygon[len - 1];
        let mut clen = 0usize;
        for &b in &polygon[..len] {
            if inside(a) != inside(b) {
                let t = (edge - a[axis]) / (b[axis] - a[axis]);
                clipped[clen] = std::array::from_fn(|k| a[k] + t * (b[k] - a[k]));
                clen += 1;
            }
            if inside(b) {
                clipped[clen] = b;
                clen += 1;
            }
            a = b;
        }
        polygon = clipped;
        len = clen;
    }
    let poly = &polygon[..len];
    poly.iter().zip(poly.iter().cycle().skip(1)).any(|(a, b)| {
        let (u, v) = (a[2], a[3]);
        let (du, dv) = (b[2] - u, b[3] - v);
        let len2 = du * du + dv * dv;
        let t = if len2 == 0. { 0. } else { (-(u * du + v * dv) / len2).clamp(0., 1.) };
        (u + t * du).powi(2) + (v + t * dv).powi(2) < 1.
    })
}
