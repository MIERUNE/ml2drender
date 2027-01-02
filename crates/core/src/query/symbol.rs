//! Hit the collision geometry accepted by placement, including ignored-grid entries.
use super::{Bounds, Ctx, FeatureIndex, Point, QueryBox, Rc, Shape, TileFeatures, crosses, tile::overlaps};
use crate::{
    RenderTile, mvt,
    render::raster::Mask,
    symbol::{
        draw::{screen_scale, sort_bucket_indices},
        layout::{BucketSymbol, SymbolBucket},
        placement::{QueryBoxes, sorted_symbol_indexes},
    },
};

impl QueryBox {
    pub(super) fn intersects(&self, query: Bounds) -> bool {
        if !overlaps(self.bounds, query) {
            return false;
        }
        let [l, t, r, b] = self.bounds;
        let [x0, y0, x1, y1] = query;
        // GridIndex first rejects the empty corners of line-label circles.
        // Normalize each axis separately for rounded output dimensions.
        if self.circle {
            let x = (l + r) * 0.5;
            let y = (t + b) * 0.5;
            let dx = (x - x.clamp(x0, x1)) / (x - l);
            let dy = (y - y.clamp(y0, y1)) / (y - t);
            if dx * dx + dy * dy > 1. {
                return false;
            }
        }
        // queryRenderedSymbols uses an open four-corner ring for the box
        // and a closed ring for the query. Edge direction matters at tangencies.
        let contains = |[l, t, r, b]: Bounds, [x, y]: Point| l <= x && x < r && t <= y && y < b;
        if x0 == x1 && y0 == y1 {
            return contains(self.bounds, [x0, y0]);
        }
        let corners = [[l, t], [r, t], [r, b], [l, b]];
        let ring = [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
        corners.iter().any(|&p| contains(query, p))
            || ring.iter().any(|&p| contains(self.bounds, p))
            || ring.array_windows().any(|&[a, b]| corners.array_windows().any(|&[c, d]| crosses(a, b, c, d)))
    }
}

struct Hit<'a> {
    tile: RenderTile,
    layer: Option<&'a mvt::Layer>,
    feature: &'a BucketSymbol,
    rank: usize,
    shape: QueryBox,
    /// `LayerIndex::stands`.
    #[cfg(feature = "gpu-prototype")]
    stands: ([f64; 2], f64),
}

// Share the sort implementations across full and partial redraws with different source accessors.
fn sort_by_rank(hits: &mut [Hit<'_>]) {
    crate::sort_cold_by(hits, |a, b| a.rank.cmp(&b.rank));
}

fn sort_by_key(hits: &mut [Hit<'_>]) {
    let key = |h: &Hit| h.feature.sort_key().unwrap_or_default();
    crate::sort_cold_by(hits, |a, b| key(a).total_cmp(&key(b)));
}

impl FeatureIndex {
    pub(crate) fn symbols<'a>(
        &mut self,
        (layer, ctx): (&crate::style::Layer, &Ctx),
        (width, height): (usize, usize),
        buckets: &[Rc<SymbolBucket>],
        boxes: &[QueryBoxes],
        batch: Option<&crate::batch::Batch>,
        source: &dyn Fn(usize) -> Option<&'a mvt::Layer>,
    ) {
        #[cfg(not(feature = "gpu-prototype"))]
        let _ = layer;
        #[cfg(feature = "gpu-prototype")]
        let resolved = buckets.first().map(|first| crate::symbol::layout::Resolved::for_view(layer, ctx, &first.tile));
        let [sx, sy] = screen_scale(ctx.transform, width, height);
        let x = |v: f64| width as f64 * 0.5 + v * sx;
        let y = |v: f64| height as f64 * 0.5 + v * sy;
        // Only current buckets have boxes. Fades can append old buckets for drawing.
        let mut order: Vec<_> = (0..boxes.len()).filter(|&i| !boxes[i].is_empty()).collect();
        sort_bucket_indices(&mut order, buckets, ctx.transform);
        let mut hits = Vec::new();
        let mut by_key = false;
        for bi in order {
            let bucket = &buckets[bi];
            let layer = source(bi);
            if layer.is_none() && batch.is_none() {
                continue;
            }
            let mut rank = Vec::new();
            if bucket.sort_features_by_y {
                rank.resize(bucket.instances.len(), 0);
                for (n, i) in sorted_symbol_indexes(bucket, ctx.transform.heading_rad()).iter().copied().enumerate() {
                    rank[i] = n;
                }
            }
            let start = hits.len();
            for &(i, mut hit) in &boxes[bi] {
                let [l, t, r, b] = hit.bounds;
                hit.bounds = [x(l), y(t), x(r), y(b)];
                let [l, t, r, b] = hit.bounds;
                if l < r && t < b && overlaps(hit.bounds, self.clip) {
                    let feature = &bucket.features[bucket.instances[i].feature];
                    by_key |= bucket.can_overlap && feature.sort_key().is_some();
                    #[cfg(feature = "gpu-prototype")]
                    let stands = if self.hides_marks {
                        let world = ctx.tile_to_world(&bucket.tile)(bucket.instances[i].anchor);
                        // What lies on terrain is painted over by all buildings.
                        let lies = hit.lies && ctx.transform.warp().is_some_and(|warp| warp.relief().is_some());
                        let (height_m, absolute) = resolved.as_ref().map_or((0.0, false), |res| {
                            (res.height_offset(bucket, bucket.instances[i].feature), res.height_anchor_absolute)
                        });
                        if !bucket.screen_points && (height_m != 0.0 || absolute) {
                            let (screen, dr, ..) = ctx.transform.world_to_screen_elevated(world, height_m, absolute);
                            (screen, if lies { f64::INFINITY } else { dr })
                        } else {
                            let scale = if lies { f64::INFINITY } else { ctx.scale_at(world) };
                            (ctx.transform.world_to_screen(world), scale)
                        }
                    } else {
                        ([0.; 2], 1.)
                    };
                    hits.push(Hit {
                        tile: bucket.tile,
                        layer,
                        feature,
                        rank: rank.get(i).copied().unwrap_or(i),
                        shape: hit,
                        #[cfg(feature = "gpu-prototype")]
                        stands,
                    });
                }
            }
            sort_by_rank(&mut hits[start..]);
        }
        if by_key {
            sort_by_key(&mut hits);
        }
        // One record covers the icon, text and any repeated anchors. Return
        // the original tile feature even when layout merged adjacent lines.
        let mask = Mask::empty();
        for group in hits.chunk_by(|a, b| a.tile == b.tile && a.feature.f.index == b.feature.f.index) {
            let Hit { tile, layer, feature, .. } = group[0];
            for hit in group {
                self.active().shapes.push(Shape::Symbol(hit.shape));
                #[cfg(feature = "gpu-prototype")]
                {
                    self.scale_there = hit.stands.1;
                    self.stand(hit.stands.0);
                }
            }
            if let Some(batch) = batch {
                let f = &feature.f;
                self.finish_record(|shapes| super::Record {
                    tile,
                    index: f.index,
                    id: f.id.clone(),
                    feature: f.feature.clone(),
                    shape: super::RecordShape::Projected(batch.rows.get(f.index).clone()),
                    shapes,
                });
            } else if let Some(layer) = layer {
                let tf = TileFeatures { tile, layer, mask: &mask, buckets: None };
                self.finish_feature(&tf, &feature.f);
            }
        }
    }
}
