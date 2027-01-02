//! Whole-pixel flat-Mercator scroll-blit eligibility and border-strip planning.

use super::{DirtyFeatures, RetainedFrame, Scroll, coalesce_within_budget};
use crate::{Data, LayerType, Rc, Renderer, SourceKind, TileId, Transform, query, render};

impl Renderer {
    /// How many layers can move with a whole-pixel pan. After the first
    /// symbol, only more symbols are allowed so a later opaque pass cannot
    /// bake pixels into the background. `direct` pans are anchored to a gesture.
    pub(crate) fn scrollable_layers(&self, zoom: f64, direct: bool) -> Option<usize> {
        let vis_ctx = self.eval_context(zoom);
        let progressive = self.fades.is_some() || self.raster_fades.is_some();
        let mut stop = self.style.layers.len();
        let mut geometry = false;
        for (i, layer) in self.style.layers.iter().enumerate() {
            let symbol = layer.layer_type() == &LayerType::Symbol;
            if layer.is_hidden(&vis_ctx) {
                // The labels of a symbol layer hidden at this zoom may still be fading out.
                let fading = symbol
                    && self.fades.as_ref().is_some_and(|fades| fades.has_labels(layer.layout_zoom_group_index()));
                if !fading {
                    continue;
                }
            }
            if symbol {
                stop = stop.min(i);
                continue;
            }
            if i >= stop {
                return None;
            }
            geometry |= layer.layer_type() != &LayerType::Background;
            match layer.layer_type() {
                LayerType::Background if !render::background::has_pattern(layer) => {}
                LayerType::Circle => {}
                LayerType::Fill if render::fill::can_scroll(layer, &vis_ctx, direct, progressive) => {}
                LayerType::Line if render::line::can_scroll(layer, direct, progressive) => {}
                _ => return None,
            }
        }
        (geometry || stop == self.style.layers.len()).then_some(stop)
    }

    /// How far circles paint outside the tiles of a source, in physical pixels, if that is known.
    fn circle_reach(&self, source: &str) -> Option<f64> {
        let t = &self.transform;
        let ctx = self.ctx_for(t);
        let vis = self.eval_context(t.zoom);
        let mut reach = 0_f64;
        for layer in &self.style.layers {
            if layer.layer_type() != &LayerType::Circle || layer.source() != Some(source) || layer.is_hidden(&vis) {
                continue;
            }
            let (pad, tr) = render::constant_layer_paint_extent(
                layer,
                &ctx,
                &render::dummy_tile(),
                self.paint_transitions.has_layer(layer.index),
            )?;
            reach = reach.max(pad + tr[0].abs().max(tr[1].abs()) * t.pixel_ratio);
        }
        Some(reach)
    }

    /// The pixels that tiles delivered during a drag can change below the symbols, or `None` to draw
    /// everything. A tile replaces resident data that was cut to the same area.
    pub(crate) fn arrived_rects(&self, arrived: &[(String, TileId)], w: usize, h: usize) -> Option<Vec<[usize; 4]>> {
        let t = &self.transform;
        let mut rects = Vec::new();
        for (name, tile) in arrived {
            let Data::Tiled(tj) = &self.sources.get(name.as_str())?.data else { return None };
            let z = t.covering_zoom(tj.tile_size, false);
            // Data of another zoom can stand in for several tiles.
            if i32::from(tile.z) != z.min(i32::from(tj.maxzoom)) {
                return None;
            }
            let pad = self.circle_reach(name)? + 1.;
            let [x0, y0, x1, y1] = t.tile_bounds(tile.z.into(), Self::viewport_box(t, z), [0.; 2])?;
            if !(y0..=y1).contains(&i64::from(tile.y)) {
                continue;
            }
            let size = t.world_size / (1u64 << tile.z) as f64;
            for x in (x0..=x1).filter(|x| x.rem_euclid(1 << tile.z) == i64::from(tile.x)) {
                let [left, top] = t.world_to_screen([x as f64 * size, tile.y as f64 * size]);
                let [right, bottom] = t.world_to_screen([(x + 1) as f64 * size, (tile.y + 1) as f64 * size]);
                let low = |v: f64, max: usize| (v - pad).floor().clamp(0., max as f64) as usize;
                let high = |v: f64, max: usize| (v + pad).ceil().clamp(0., max as f64) as usize;
                let rect = [low(left, w), low(top, h), high(right, w), high(bottom, h)];
                if rect[0] < rect[2] && rect[1] < rect[3] {
                    rects.push(rect);
                }
            }
        }
        coalesce_within_budget(&mut rects, w, h).then_some(rects)
    }

    pub(crate) fn pan_scroll(&self, old: &Transform, (sx, sy): (isize, isize)) -> Option<Scroll> {
        // Reprojecting a snapped camera from lon/lat can leave a few billionths
        // of a pixel. Even that can change rounding on the rim of a circle.
        let new = &self.transform;
        if old.pan.is_none() && new.pan.is_none() && self.fades.is_none() && self.raster_fades.is_none() {
            return Some(Scroll::new((sx, sy)));
        }
        let exact = match (old.pan, new.pan) {
            (Some(a), Some(b)) => {
                a.origin == b.origin
                    && a.offset[0] as i64 - b.offset[0] as i64 == sx as i64
                    && a.offset[1] as i64 - b.offset[1] as i64 == sy as i64
            }
            (None, None) => {
                (old.center[0] - new.center[0]) * new.pixel_ratio == sx as f64
                    && (old.center[1] - new.center[1]) * new.pixel_ratio == sy as f64
            }
            _ => false,
        };
        if new.bearing_deg != 0.0 || !exact {
            return None;
        }
        let mut scroll = Scroll::new((sx, sy));
        let mut extra = [0usize; 4];
        for (id, src) in &self.sources {
            let size = match &src.data {
                Data::Tiled(tj) if src.kind == SourceKind::Vector => tj.tile_size,
                Data::GeoJson { .. } => 512.0,
                _ => continue,
            };
            let z = old.covering_zoom(size, false);
            let viewport = Self::viewport_box(old, z);
            let a = old.tile_bounds(z, viewport, [0.; 2])?;
            let b = new.tile_bounds(z, viewport, [0.; 2])?;
            if a == b {
                continue;
            }
            // Missing children can expose an entire fallback parent. Only
            // cross boundaries on the fixed grid with ordinary tile masks.
            if new.pan.is_none() || src.tiles().is_some_and(|tiles| tiles.values().any(Option::is_none)) {
                return None;
            }
            // Fills and lines are clipped to their unshifted tile masks,
            // regardless of width or translation. Circle centers belong to
            // a tile but their paint can extend across its boundary.
            let reach = self.circle_reach(id)?;
            // A changing tile lies outside the old or new viewport on
            // this side. Include the cover epsilon and output size rounding.
            let pad = (reach + viewport[0] + 0.5).ceil() as usize;
            for edge in 0..4 {
                if a[edge] != b[edge] {
                    extra[edge] = extra[edge].max(pad);
                }
            }
        }
        if extra != [0; 4] {
            for (edge, pad) in scroll.edges.iter_mut().zip(extra) {
                *edge = edge.checked_add(pad)?;
            }
            let [l, t, r, b] = scroll.edges;
            let w = (new.width * new.pixel_ratio).round() as usize;
            let h = (new.height * new.pixel_ratio).round() as usize;
            let overlap = w.checked_sub(l)?.checked_sub(r)? * h.checked_sub(t)?.checked_sub(b)?;
            if w * h - overlap > w * h / 2 {
                return None;
            }
        }
        Some(scroll)
    }

    // Check overlap before paying to retain the first frame of a pan.
    pub(crate) fn scroll_blit_shift(&self, old_t: &Transform) -> Option<(isize, isize)> {
        let new_t = &self.transform;
        if old_t.zoom != new_t.zoom
            || old_t.bearing_deg != new_t.bearing_deg
            || old_t.pixel_ratio != new_t.pixel_ratio
            || old_t.width != new_t.width
            || old_t.height != new_t.height
            || old_t.identity != new_t.identity
        {
            return None;
        }
        let old_s = old_t.world_to_screen(old_t.center);
        let new_s = new_t.world_to_screen(old_t.center);
        let dx_f = new_s[0] - old_s[0];
        let dy_f = new_s[1] - old_s[1];
        if !(dx_f.is_finite() && dy_f.is_finite()) {
            return None;
        }
        let dx = dx_f.round();
        let dy = dy_f.round();
        if (dx_f - dx).abs() > 1e-4 || (dy_f - dy).abs() > 1e-4 {
            return None;
        }
        let (sx, sy) = (dx as isize, dy as isize);
        if sx == 0 && sy == 0 {
            return None;
        }
        let w = (new_t.width * new_t.pixel_ratio).round() as usize;
        let h = (new_t.height * new_t.pixel_ratio).round() as usize;
        let area = w.checked_mul(h)?;
        let (ax, ay) = (sx.unsigned_abs(), sy.unsigned_abs());
        if ax >= w || ay >= h {
            return None;
        }
        let overlap = (w - ax) * (h - ay);
        if area - overlap > area / 2 {
            return None;
        }
        Some((sx, sy))
    }

    /// Attempt to preserve a clean retained frame across a pure flat-Mercator integer-pixel pan
    /// by shifting `rf.pixels` in place and marking exposed or affected border strips as
    /// dirty rectangles. Returns `false` if any exactness precondition fails (dropping `rf` cleanly).
    pub(crate) fn try_scroll_blit(&mut self, mut rf: Box<RetainedFrame>, scroll: Scroll) -> bool {
        if rf.dirty.is_some()
            || !rf.dirty_sources.is_empty()
            || !rf.dirty_query_layers.is_empty()
            // A progressive host creates both clocks even for solid vector layers.
            // Only scroll when neither clock has any history to advance.
            || self.fades.as_ref().is_some_and(|f| f.has_history())
            || self.raster_fades.as_ref().is_some_and(|f| f.pending || !f.rendered.is_empty() || !f.active.is_empty())
            || !self.can_record_dirty_on(&rf)
        {
            return false;
        }
        let new_t = &self.transform;
        let (w, h) = (rf.w, rf.h);
        rf.shift = scroll.delta.into();
        let rects = scroll.apply(Rc::make_mut(&mut rf.pixels).as_mut_slice(), w, h);
        rf.tile_id_indexes.clear();
        // Another set of tiles is in view, with other borders.
        rf.dems.clear();
        // Newly exposed tiles may contain features larger than previously observed data-driven sizes.
        rf.layer_max_pad.fill(f64::INFINITY);
        if self.queries_enabled {
            let vis_ctx = self.eval_context(new_t.zoom);
            for (i, layer) in self.style.layers.iter().enumerate() {
                if !layer.is_hidden(&vis_ctx) && query::supports_layer(layer.layer_type()) {
                    rf.dirty_query_layers.insert(i, DirtyFeatures::All);
                }
            }
        }
        self.finish_dirty_rects(rf, rects)
    }
}

#[cfg(test)]
mod tests {
    use crate::{LayerEdit, Renderer, View};
    use serde_json::json;

    #[test]
    fn circles_that_still_grow_have_no_known_reach_after_another_layer_moves() {
        let circles = |id: &str| json!({"id":id,"type":"circle","source":id,"paint":{"circle-radius":4}});
        let source = json!({"type":"geojson","data":{"type":"Point","coordinates":[0,0]}});
        let style = json!({"version":8,"transition":{"duration":300},"sources":{"a":source,"b":source},
            "layers":[circles("a"),circles("b")]});
        let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 256)).unwrap();
        r.render_frame_ms(0, Some(0.), 0.).unwrap();
        r.set_paint_property("a", "circle-radius", json!(40)).unwrap();
        for before in [None, Some("b")] {
            r.apply_layer_edits([LayerEdit::move_layer("a", before)]).unwrap();
            assert_eq!(r.circle_reach("a"), None);
            assert!(r.circle_reach("b").is_some());
        }
    }
}
