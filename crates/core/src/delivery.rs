//! Sans-IO resource demand (`needs`/`stale`), glyph planning and `provide` delivery on [`Renderer`].

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

#[cfg(any(target_arch = "wasm32", test))]
use crate::LIVE_RENDERERS;
use crate::expression::analysis::PropertyKeys;
use crate::expression::style::LayerType;
use crate::hash::HashMap;
use crate::source::{Data, DrawZoom, Source, SourceKind, TileData, TileJson, stamp};
use crate::tile::{RenderTile, TileId};
use crate::{
    FrameNeeds, FrameTiles, GlyphCache, LocalGlyph, Partial, Renderer, Resource, SpriteCache, image, mvt, render,
    style, symbol, tile,
};

/// Decoded glyph store paired with the pending URL map and label plan derived from the current
/// style and tiles. Grouping these ensures style or SDF-mode changes cannot leave stale requests
/// or label plans behind.
pub(crate) struct GlyphDelivery {
    pub(crate) store: symbol::glyphs::Glyphs,
    /// Glyph range URLs returned by `needs()`, with the code points to keep from each, so
    /// `provide()` need not re-evaluate text.
    urls: std::cell::RefCell<HashMap<String, symbol::glyphs::RangeNeed>>,
    /// Prepared labels and code points by font stack. They depend on source data and camera, not
    /// on downloaded glyphs.
    plan: std::cell::RefCell<Option<symbol::layout::GlyphPlan>>,
}

impl GlyphDelivery {
    pub(crate) fn from_style(style: &style::Style) -> Self {
        Self { store: symbol::glyphs::Glyphs::from_style(style), urls: Default::default(), plan: Default::default() }
    }

    pub(crate) fn update_style(&mut self, style: &style::Style) {
        self.store.update_style(style);
        self.clear_requests();
    }

    pub(crate) fn set_linear_sdf(&mut self, linear: bool) -> bool {
        if self.store.set_linear_sdf(linear) {
            self.invalidate_plan();
            true
        } else {
            false
        }
    }

    pub(crate) fn invalidate_plan(&mut self) {
        *self.plan.get_mut() = None;
    }

    pub(crate) fn clear_urls(&mut self) {
        self.urls.get_mut().clear();
    }

    pub(crate) fn clear_requests(&mut self) {
        self.clear_urls();
        self.invalidate_plan();
    }

    pub(crate) fn take_url(&mut self, url: &str) -> Option<symbol::glyphs::RangeNeed> {
        self.urls.get_mut().remove(url)
    }

    pub(crate) fn record_urls(&self, glyphs: Vec<(String, symbol::glyphs::RangeNeed)>) {
        let mut urls = self.urls.borrow_mut();
        for (url, (key, cps)) in glyphs {
            urls.entry(url).or_insert_with(|| (key, BTreeSet::new())).1.extend(cps);
        }
    }

    pub(crate) fn plan(&self) -> std::cell::Ref<'_, Option<symbol::layout::GlyphPlan>> {
        self.plan.borrow()
    }

    pub(crate) fn plan_mut(&self) -> std::cell::RefMut<'_, Option<symbol::layout::GlyphPlan>> {
        self.plan.borrow_mut()
    }

    pub(crate) fn reserve_planned(&mut self) {
        if let Some(plan) = self.plan.get_mut().as_ref() {
            self.store.reserve(&plan.dependencies);
        }
    }

    #[cfg(test)]
    pub(crate) fn urls_empty(&self) -> bool {
        self.urls.borrow().is_empty()
    }
}

pub(crate) fn is_simple_lossless_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 16 && &bytes[..4] == b"RIFF" && &bytes[8..16] == b"WEBPVP8L"
}

impl Renderer {
    pub fn set_glyph_cache(&mut self, cache: &GlyphCache) {
        self.glyphs.store.set_cache(cache.clone());
    }

    /// Take sprite sheets from `cache`, and add those decoded here to it. Call this before the first
    /// [`needs`](Self::needs).
    pub fn set_sprite_cache(&mut self, cache: &SpriteCache) {
        self.sprites.set_cache(Some(cache.clone()));
    }

    /// Supply glyph PBFs by font stack and code points (`glyph_needs` / `provide_glyphs`) instead
    /// of range URLs through `needs` / `provide`.
    pub fn set_external_glyphs(&mut self, enabled: bool) {
        if self.glyphs.store.external() != enabled {
            self.glyphs.store.set_external(enabled);
            self.glyph_source_changed();
        }
    }

    /// Let the host draw ideographs, kana and Hangul with the device's fonts, as GL JS does by default
    /// (`local_glyph_needs` / `provide_local_glyphs`), instead of listing them for download.
    pub fn set_local_ideographs(&mut self, enabled: bool) {
        if self.glyphs.store.local_ideographs() != enabled {
            self.glyphs.store.set_local_ideographs(enabled);
            self.glyph_source_changed();
        }
    }

    /// Missing ideographs by font stack that the host should draw. Empty unless
    /// `set_local_ideographs(true)`. May grow as tiles arrive, like `needs`.
    pub fn local_glyph_needs(&self) -> Vec<(String, Vec<u32>)> {
        if !self.glyphs.store.local_ideographs()
            || !self.glyphs.store.enabled()
            || self.export.is_some()
            || self.active_warp().is_some_and(|w| w.is_empty())
        {
            return vec![];
        }
        self.ensure_glyph_plan();
        self.glyphs.store.local_requests(&self.glyphs.plan().as_ref().unwrap().dependencies)
    }

    /// Hand over ideographs of `font` drawn by the host.
    pub fn provide_local_glyphs(&mut self, font: &str, glyphs: &[LocalGlyph]) {
        self.glyphs_arrived();
        self.glyphs.store.provide_local(font, glyphs);
    }

    /// Resources still required before `render` can run. May grow after `provide`
    /// (tiles → glyph ranges → ...), so call it again after every round of `provide`.
    pub fn needs(&self) -> Vec<Resource> {
        self.frame_needs().resources
    }

    /// Like `needs`, plus outstanding URLs that may fill a gap at another zoom.
    /// The host keeps listening for these without requesting them again.
    #[doc(hidden)]
    pub fn progressive_needs(&self) -> (Vec<Resource>, Vec<String>) {
        let needs = self.needs();
        let requested = self.requested.borrow();
        // frame_needs emits sorted URLs. Direct requests already get a listener.
        let mut previous =
            requested.iter().filter(|(url, _)| needs.binary_search_by(|n| n.url.cmp(url)).is_err()).peekable();
        if needs.is_empty() || previous.peek().is_none() {
            return (needs, Vec::new());
        }

        // Resolve URLs through the same canonical targets as provide(). One URL
        // may serve several tiles, including tiles from different sources.
        let mut gaps = HashMap::<(&str, bool), Vec<TileId>>::default();
        for resource in &needs {
            if let Some(targets) = requested.get(&resource.url) {
                for (id, tile, dense) in targets {
                    gaps.entry((id.as_str(), *dense)).or_default().push(*tile);
                }
            }
        }
        let overlaps = |id: &str, tile: TileId, dense: bool| {
            gaps.get(&(id, dense)).is_some_and(|tiles| {
                tiles.iter().any(|gap| {
                    let z = gap.z.min(tile.z);
                    gap.parent_at(z) == tile.parent_at(z)
                })
            })
        };
        let mut previews = Vec::new();
        for (url, targets) in previous {
            if targets.iter().any(|(id, tile, dense)| overlaps(id, *tile, *dense)) {
                previews.push(url.clone());
            }
        }
        (needs, previews)
    }

    /// Missing glyph code points grouped by font stack when external glyph loading is enabled
    /// (`set_external_glyphs(true)`).
    pub fn glyph_needs(&self) -> Vec<(String, Vec<u32>)> {
        if !self.glyphs.store.external()
            || !self.uses_glyphs()
            || self.export.is_some()
            || self.active_warp().is_some_and(|w| w.is_empty())
        {
            return vec![];
        }
        self.ensure_glyph_plan();
        let mut ignored = BTreeSet::new();
        self.glyphs.store.requests_by_font(&self.glyphs.plan().as_ref().unwrap().dependencies, &mut ignored)
    }

    /// Whether sources of visible symbol layers are still loading, so that more characters may follow.
    pub fn labels_pending(&self) -> bool {
        if self.active_warp().is_some_and(|w| w.is_empty()) {
            return false;
        }
        let ctx = self.eval_context(self.transform.zoom);
        self.style.symbols.iter().any(|&(index, _)| {
            let layer = &self.style.layers[index];
            !layer.is_hidden(&ctx)
                && layer.source().and_then(|id| self.sources.get(id)).is_some_and(|src| match &src.data {
                    Data::Pending(..) => true,
                    Data::Tiled(tj) => !tj.tiles.is_empty() && !self.resolve(src).1.is_empty(),
                    _ => false,
                })
        })
    }

    /// Hand over fetched glyph PBF bytes for `font` covering `codepoints` (which may span
    /// multiple 256-codepoint ranges). `None` means the fetch failed.
    pub fn provide_glyphs(&mut self, font: &str, codepoints: &[u32], bytes: Option<&[u8]>) {
        self.glyphs_arrived();
        self.glyphs.store.provide_codepoints(font, codepoints, bytes);
    }

    /// Mark every downloaded tile, image and source document as out of date. Renders keep using
    /// them, so nothing disappears. `stale()` lists those to download again, and `provide()`
    /// replaces them. Sprites and glyphs do not expire.
    pub fn expire(&mut self) {
        for src in self.sources.values_mut() {
            src.stale = match &src.data {
                Data::Pending(..) => false,
                Data::Image { url, texture, .. } => !url.is_empty() && texture.is_some(),
                _ => src.origin.is_some(),
            };
            src.expire_tiles();
        }
    }

    /// Expired resources the current view uses. Unlike those of `needs()`, a render does not wait
    /// for them. Tiles follow once their source document is up to date.
    pub fn stale(&self) -> Vec<Resource> {
        let mut out = BTreeSet::new();
        if self.export.is_some() || self.active_warp().is_some_and(|w| w.is_empty()) {
            return vec![];
        }
        for id in self.used_sources() {
            let Some(src) = self.sources.get(id) else { continue };
            if src.stale {
                match (&src.data, &src.origin) {
                    (Data::Image { url, .. }, _) | (_, Some((url, _))) => out.insert(url.clone()),
                    _ => false,
                };
                continue;
            }
            let Data::Tiled(tj) = &src.data else { continue };
            let Some(tiled) = src.tiled() else { continue };
            if tiled.stale_tiles.is_empty() || tj.tiles.is_empty() {
                continue;
            }
            // Also include tiles known to be missing, up to the ancestor drawn instead.
            let mut used: BTreeSet<_> = self.resolve(src).0.into_iter().map(|(_, id)| id).collect();
            for t in self.covering(src) {
                let mut id = Self::data_tile(tj, t.canonical);
                while let Some(None) = tiled.tiles.get(&id) {
                    used.insert(id);
                    if id.z <= tj.minzoom {
                        break;
                    }
                    id = id.parent_at(id.z - 1);
                }
            }
            for t in used {
                if tiled.stale_tiles.contains(&t) && tiled.tiles.contains_key(&t) {
                    out.insert(self.request_tile(id, tj, t));
                }
            }
        }
        out.into_iter().map(|url| Resource { url }).collect()
    }

    /// The URL of a tile, recorded for `provide()`.
    fn request_tile(&self, id: &str, tj: &TileJson, t: TileId) -> String {
        let hidpi = tj.uses_ratio && self.view.pixel_ratio > 1.0;
        let url = if self.transform.identity {
            tile::tile_url_in(&tj.tiles, t, tj.tms, hidpi, true)
        } else {
            tile::tile_url(&tj.tiles, t, tj.tms, hidpi)
        };
        let mut requested = self.requested.borrow_mut();
        let targets = requested.entry(url.clone()).or_default();
        if !targets.iter().any(|(s, u, dense)| s == id && *u == t && *dense == hidpi) {
            targets.push((id.to_string(), t, hidpi));
        }
        url
    }

    // Slicing a cached parent or decoding a fresh tile can fragment the
    // space released by the previous RGBA image. Claim it first, without
    // clearing it until we know the background.
    fn reserve_output(&self) {
        if self.export.is_some() {
            return;
        }
        #[cfg(any(target_arch = "wasm32", test))]
        if LIVE_RENDERERS.get() > 1 {
            return;
        }
        self.output_space.reserve(self.output_len());
    }

    /// The pixels of the current view's picture.
    pub(crate) fn output_len(&self) -> usize {
        match self.active_warp() {
            Some(warp) => (warp.size[0] - 2 * warp.margin).saturating_mul(warp.size[1] - 2 * warp.margin),
            None => crate::output_len([self.view.width, self.view.height], self.view.pixel_ratio),
        }
    }

    /// Keeps the memory the last picture left for the next one, if its size in device pixels is the
    /// same, until that is drawn. Setting a view does this, and a host that passes other data to Wasm
    /// first calls it before that: a small allocation can split the block, and Wasm memory, which
    /// never shrinks, then grows by another picture.
    pub fn claim_output(&mut self, width: u32, height: u32, pixel_ratio: f64) {
        let len = crate::output_len([width, height], pixel_ratio);
        if len != self.output_space.handed_over || self.export.is_some() {
            return;
        }
        #[cfg(any(target_arch = "wasm32", test))]
        if LIVE_RENDERERS.get() > 1 {
            return;
        }
        self.output_space.claim(len);
    }

    // The flag means only glyph ranges are outstanding. Check before
    // merging URLs so a sprite/tile URL alias cannot hide a dependency.
    pub(crate) fn frame_needs(&self) -> FrameNeeds {
        if self.active_warp().is_some_and(|w| w.is_empty()) {
            return FrameNeeds::default();
        }
        // Claim the previous tile's output before fetching its neighbors. Even
        // the host's input buffer can split that block before decoding starts.
        self.reserve_output();
        let mut out: BTreeSet<String> = match self.export {
            Some(_) => BTreeSet::new(),
            None => self.sprites.needs().into_iter().collect(),
        };
        for id in self.used_sources() {
            let Some(src) = self.sources.get(id) else { continue };
            match &src.data {
                Data::Pending(url, _) => {
                    out.insert(url.clone());
                }
                Data::Tiled(tj) if !tj.tiles.is_empty() => {
                    let missing = self.resolve(src).1;
                    self.note_draw_zoom(src, &missing);
                    for t in missing {
                        out.insert(self.request_tile(id, tj, t));
                    }
                }
                Data::Image { url, texture: None, .. } if !url.is_empty() => {
                    out.insert(url.clone());
                }
                _ => {}
            }
        }
        #[cfg(feature = "custom-layers")]
        if self.export.is_none() {
            self.custom_layer_needs(&mut out);
        }
        let only_fonts = out.is_empty();
        if self.export.is_none() && self.glyphs.store.external() {
            let mut glyphs = self.collect_glyph_needs_by_font(&mut out);
            glyphs.extend(self.local_glyph_needs());
            let glyph_only = only_fonts && (!out.is_empty() || !glyphs.is_empty());
            return FrameNeeds { resources: out.into_iter().map(|url| Resource { url }).collect(), glyphs, glyph_only };
        }
        let glyphs = if self.export.is_some() { vec![] } else { self.collect_glyph_needs(&mut out) };
        let local = self.local_glyph_needs();
        let glyph_only = only_fonts && (!out.is_empty() || !glyphs.is_empty() || !local.is_empty());
        out.extend(glyphs.iter().map(|(url, _)| url.clone()));
        self.glyphs.record_urls(glyphs);
        FrameNeeds { resources: out.into_iter().map(|url| Resource { url }).collect(), glyphs: local, glyph_only }
    }

    pub(crate) fn uses_glyphs(&self) -> bool {
        #[cfg(feature = "scene-capture")]
        if self.active_cells().is_some() {
            return false;
        }
        self.glyphs.store.enabled()
    }

    /// Glyph ranges still to fetch for the text of the loaded tiles. Text is only known once
    /// its tiles are decoded, so this grows as tiles arrive.
    pub(crate) fn ensure_glyph_plan(&self) {
        if self.glyphs.plan().is_some() {
            return;
        }
        let ctx = self.ctx();
        let eval_ctx = self.eval_context(self.transform.zoom);
        let mut plan = symbol::layout::GlyphPlan::default();
        let mut frame = FrameTiles::default();
        let no_mask = render::raster::Mask::empty();
        // Match `place_symbols`: layers sharing a layout zoom group reuse the first visible
        // layer's bucket, so only the group leader computes glyph dependencies and prepared labels.
        let mut seen_groups = vec![false; self.style.layers.len()];
        for &(index, group) in &self.style.symbols {
            let layer = &self.style.layers[index];
            if layer.is_hidden(&eval_ctx) {
                continue;
            }
            let Some((name, src)) = layer.source().and_then(|s| self.sources.get_key_value(s)) else { continue };
            if seen_groups[group] {
                continue;
            }
            seen_groups[group] = true;
            let mut scan = symbol::layout::GlyphScan::new(layer, &ctx);
            if let Some(batch) = src.batch() {
                let key = crate::batch::Batch::label_key(ctx.transform.zoom);
                let labels = scan.batch(batch, &key, &mut plan.dependencies);
                plan.labels.insert((index, key), labels);
                continue;
            }
            for (rt, tl, buckets) in &frame.get(self, name, src).layers {
                let rt = *rt;
                let Some(l) = self.source_layer(src, layer, tl.as_ref()) else { continue };
                // Layout reads the tile zoom and immutable style/feature inputs. A complete
                // frame records which layer finished glyph lookup (including failed ranges).
                // Export can build a bucket without requesting glyphs, so a hit alone is insufficient.
                let key = self.symbol_key(layer, rt, tl.as_ref());
                // Vector export may reload tile data under the same tile ID.
                let reuse = !src.all_layers();
                #[cfg(test)]
                let reuse = reuse && !self.probe.recheck_labels;
                let tf = render::TileFeatures { tile: rt, mask: &no_mask, layer: l, buckets: None };
                if reuse
                    && let Some(bucket) = buckets.borrow().get(&key)
                    && let Some(bucket) = bucket.downcast_ref::<symbol::layout::SymbolBucket>()
                    && bucket.glyph_layer == Some(index)
                {
                    // Drawing replaces the labels of edited features.
                    if bucket.edits.is_stale() {
                        scan.collect(&tf, Some(&bucket.edits.stale()), &mut plan.dependencies);
                    }
                    continue;
                }
                if let Some(labels) = scan.collect(&tf, None, &mut plan.dependencies) {
                    #[cfg(test)]
                    self.probe.labels(buckets.borrow().contains_key(&key), labels.len());
                    plan.labels.insert((index, rt), labels);
                }
            }
        }
        *self.glyphs.plan_mut() = Some(plan);
    }

    fn collect_glyph_needs(&self, urls: &mut BTreeSet<String>) -> Vec<(String, symbol::glyphs::RangeNeed)> {
        if !self.uses_glyphs() {
            return vec![];
        }
        self.ensure_glyph_plan();
        self.glyphs.store.requests(&self.glyphs.plan().as_ref().unwrap().dependencies, urls)
    }

    fn collect_glyph_needs_by_font(&self, urls: &mut BTreeSet<String>) -> Vec<(String, Vec<u32>)> {
        if !self.uses_glyphs() {
            return vec![];
        }
        self.ensure_glyph_plan();
        self.glyphs.store.requests_by_font(&self.glyphs.plan().as_ref().unwrap().dependencies, urls)
    }

    /// Hand over the fetched bytes of `url` in order, in parts that add up to
    /// `total` bytes. The call that completes them has the effect of
    /// [`provide`](Self::provide) with all bytes. A declared font file
    /// (`font-faces`) decodes as its parts arrive, so its whole file is never
    /// held when the WOFF2 tables are untransformed, as in CFF fonts. A URL that
    /// is a pending font is treated only as a font. Other resources are
    /// collected first. Parts beyond `total` fail the resource. Until the
    /// last part, `needs()` still lists the URL. End an interrupted transfer
    /// with `provide(url, None)` or replace it with the full response.
    pub fn provide_part(&mut self, url: &str, part: &[u8], total: usize) {
        let partial = self.parts.entry(url.to_owned()).or_insert_with(|| {
            let stream_font = cfg_select! {
                feature = "font-faces" => self.glyphs.store.pending_font(url),
                _ => false,
            };
            Partial { received: 0, bytes: (!stream_font).then(|| Vec::with_capacity(total.min(1 << 26))) }
        });
        partial.received = partial.received.saturating_add(part.len());
        if partial.received > total {
            self.parts.remove(url);
            self.provide(url, None);
            return;
        }
        let last = partial.received == total;
        match &mut partial.bytes {
            Some(bytes) => bytes.extend_from_slice(part),
            #[cfg(feature = "font-faces")]
            None => {
                self.glyphs.store.provide_font_part(url, part, last);
                if last {
                    self.parts.remove(url);
                    self.invalidate_frame();
                }
                return;
            }
            #[cfg(not(feature = "font-faces"))]
            None => {}
        }
        if last && let Some(Partial { bytes: Some(bytes), .. }) = self.parts.remove(url) {
            self.provide(url, Some(&bytes));
        }
    }

    /// Hand over fetched bytes for `url` (as returned by `needs()`). `None` means the host could
    /// not fetch it (e.g. 404). Raster and sparse vector sources try an ancestor.
    /// Other vector tiles are empty. Missing glyph ranges leave their glyphs unavailable.
    pub fn provide(&mut self, url: &str, bytes: Option<&[u8]>) {
        self.provide_resource(url, bytes, None);
    }

    /// Whether [`Renderer::provide_decoded`] would use pixels for `url`: a requested raster tile or
    /// image source. Sprites are always decoded from their bytes.
    pub fn wants_pixels(&self, url: &str) -> bool {
        self.requested.borrow().get(url).is_some_and(|targets| {
            targets.iter().any(|(id, _, _)| self.sources.get(id).is_some_and(|src| src.kind == SourceKind::Raster))
        }) || self.sources.values().any(|src| {
            matches!(&src.data, Data::Image { url: u, texture, .. } if u == url && (texture.is_none() || src.stale))
        })
    }

    /// Whether [`Renderer::provide_decoded`] would use host-decoded pixels for a requested
    /// elevation (`raster-dem`) tile at `url`. Only simple lossless WebP (`VP8L`) bytes accept
    /// host pixels, to preserve exact elevation channel bits.
    pub fn wants_dem_pixels(&self, url: &str) -> bool {
        self.requested.borrow().get(url).is_some_and(|targets| {
            targets.iter().any(|(id, _, _)| self.sources.get(id).is_some_and(|src| src.kind == SourceKind::RasterDem))
        })
    }

    /// Like [`Renderer::provide`], with `bytes` already decoded by the host to `w`×`h` straight RGBA8.
    /// Raster tiles, image sources, and simple lossless WebP (`VP8L`) elevation tiles take the
    /// pixels. Anything else the URL serves, and pixels of the wrong length, fall back to `bytes`.
    pub fn provide_decoded(&mut self, url: &str, bytes: &[u8], w: usize, h: usize, rgba: &[u8]) {
        self.provide_resource(url, Some(bytes), image::Decoded::new(w, h, rgba));
    }

    fn provide_resource(&mut self, url: &str, bytes: Option<&[u8]>, pixels: Option<image::Decoded<'_>>) {
        #[cfg(feature = "custom-layers")]
        if self.provide_custom_layer(url, bytes) {
            return;
        }
        // A complete response (including a failed download) supersedes the
        // prefix. A later request for the same URL starts at byte zero.
        self.parts.remove(url);
        // A range can change metrics and collision outcomes. Drop the
        // placement before decoding, but keep an eligible preview background.
        let glyph_key = self.glyphs.take_url(url);
        // During a drag, new vector tiles only change their own area of the background.
        let mut pan = if glyph_key.is_none() { self.kept.take_drag(&self.transform) } else { None };
        let mut arrived = Vec::new();
        if glyph_key.is_some() {
            self.glyphs_arrived();
        } else {
            self.invalidate_frame();
        }
        if self.sprites.uses(url) {
            self.settle_hits();
        }
        let mut changed = self.sprites.provide(url, bytes);
        if changed {
            pan = None;
        }
        // Why `bytes` cannot be used. A missing resource is not a failure.
        let failures = &mut self.failures;
        let mut fail = |kind, reason: &str| {
            if let Some(bytes) = bytes {
                failures.add(url, kind, reason, bytes);
            }
        };
        if self.sprites.take_unreadable() {
            fail("sprite", "it is not a valid index or image");
        }
        // Glyph ranges are recognized from the last `needs()` (evaluating text is costly).
        #[cfg(feature = "font-faces")]
        self.glyphs.store.provide_font(url, bytes);
        if let Some((key, wanted)) = glyph_key {
            self.glyphs.store.provide(key, &wanted, bytes);
            if bytes.is_some_and(|b| !symbol::glyphs::is_complete(b)) {
                fail("glyphs", "it is not a valid or complete glyph file");
            }
        }
        let requested = self.requested.get_mut().remove(url).unwrap_or_default();
        for (id, src) in self.sources.iter_mut() {
            if src.stale
                && let Some((_, config)) = src.origin.as_ref().filter(|(u, _)| u == url)
            {
                let (next, problem) = config.load(bytes, self.style.script_check(), &mut src.attribution);
                if let Some(problem) = problem {
                    fail(config.kind(), problem);
                }
                src.refresh(next);
                changed = true;
                pan = None;
                continue;
            }
            match &mut src.data {
                Data::Pending(u, config) if u == url => {
                    changed = true;
                    pan = None;
                    let (data, problem) = config.load(bytes, self.style.script_check(), &mut src.attribution);
                    if let Some(problem) = problem {
                        fail(config.kind(), problem);
                    }
                    src.data = data;
                }
                Data::Tiled(tj) => {
                    let (uses_ratio, sparse, encoding) = (tj.uses_ratio, tj.sparse, tj.encoding);
                    for &(_, t, hidpi) in requested.iter().filter(|(s, _, _)| s == id) {
                        // Concurrent renders can switch density while the host fetches this URL.
                        let use_other = hidpi != (self.view.pixel_ratio > 1.0) && uses_ratio;
                        let Some(tiled) = src.tiled_mut() else { continue };
                        if tiled.stale_tiles.remove(&t) {
                            // Drop what was built from the expired tile, in either density.
                            if use_other { &mut tiled.tiles } else { &mut tiled.other_density }.remove(&t);
                            src.invalidate_tile_derived(t);
                            pan = None;
                        } else if (if use_other { &tiled.other_density } else { &tiled.tiles }).contains_key(&t) {
                            continue;
                        }
                        changed = true;
                        // A missing non-sparse vector tile is empty. A missing raster
                        // tile lets a parent show through, while an empty raster response
                        // (HTTP 204) is a transparent tile.
                        // A DEM tile that fails to decode also lets a parent show through.
                        let raster = src.kind.is_raster();
                        let decoded = match (src.kind, bytes) {
                            (_, Some([])) if raster => Some(TileData::Raster(Arc::new(image::Texture::new(
                                &image::Image { w: 1, h: 1, data: vec![0; 4] },
                                true,
                            )))),
                            (SourceKind::Raster, Some(b)) => pixels
                                .map(|p| image::Texture::from_decoded(p, true))
                                .or_else(|| image::Texture::decode_tile(b))
                                .map(|t| TileData::Raster(Arc::new(t))),
                            (SourceKind::RasterDem, Some(b)) => {
                                let factors = src.dem_factors();
                                pixels
                                    .filter(|_| is_simple_lossless_webp(b))
                                    .and_then(|p| render::dem::Dem::from_decoded(p, encoding.as_str(), factors))
                                    .or_else(|| {
                                        image::Image::decode(b)
                                            .and_then(|i| render::dem::Dem::new(&i, encoding.as_str(), factors))
                                    })
                                    .map(|d| TileData::Dem(Rc::new(render::dem::SharedDem::new(d))))
                            }
                            (SourceKind::Vector, None) if sparse => None,
                            _ if raster => None,
                            _ => {
                                let all_layers = src.all_layers();
                                let requirements = src.requirements();
                                let used = |name: &str| {
                                    if all_layers {
                                        Some(&PropertyKeys::All)
                                    } else {
                                        requirements.and_then(|r| r.get(name)).map(|req| &req.keys)
                                    }
                                };
                                let layers = bytes.map(|b| mvt::decode_selected(b, used));
                                if let Some(None) = layers {
                                    fail("vector", "it is not a valid vector tile");
                                }
                                Some(TileData::Vector(Arc::new(layers.flatten().unwrap_or_default().into())))
                            }
                        };
                        if raster && decoded.is_none() {
                            let kind = if src.kind == SourceKind::RasterDem { "raster-dem" } else { "raster" };
                            fail(kind, "it is not a valid or supported image");
                        }
                        if raster || decoded.is_none() {
                            pan = None;
                        } else {
                            arrived.push((id.to_string(), t));
                        }
                        if let Some(tiled) = src.tiled_mut() {
                            (if use_other { &mut tiled.other_density } else { &mut tiled.tiles }).insert(t, decoded);
                            stamp(tiled.last_used.get_mut(), t, self.clock);
                        }
                    }
                }
                Data::Image { url: u, texture, .. } if u == url && (texture.is_none() || src.stale) => {
                    changed = true;
                    pan = None;
                    src.stale = false;
                    // Image sources are uploaded without mipmaps.
                    let decode = |b| image::Texture::decode(b, false);
                    let next = pixels.map(|p| image::Texture::from_decoded(p, false)).or_else(|| decode(bytes?));
                    if next.is_none() {
                        fail("image", "it is not a valid or supported image");
                    }
                    *texture = Some(next.map(Arc::new));
                }
                _ => {}
            }
        }
        // A URL can also satisfy a tile or sprite request. In that case
        // the background must be dropped even if it was a glyph URL.
        if changed {
            self.invalidate_frame();
            self.glyphs.invalidate_plan();
        }
        self.drop_undrawn(&arrived);
        if let Some(mut pan) = pan {
            if changed {
                pan.pan_hits = None;
            }
            pan.arrived.extend(arrived);
            self.kept.keep_pan(pan);
        }
    }

    /// Remember the zoom at which this draw needs the `missing` tiles of a source.
    fn note_draw_zoom(&self, src: &Source, missing: &BTreeSet<TileId>) {
        if self.keep_buckets || missing.is_empty() || src.kind != SourceKind::Vector {
            return;
        }
        let Some(tiled) = src.tiled() else { return };
        let mut only_zoom = tiled.only_zoom.borrow_mut();
        for (t, zoom) in self.draw_zooms(src, missing.iter().copied()) {
            let known = only_zoom.entry(t).or_insert(Some(zoom));
            *known = known.filter(|z| *z == zoom);
        }
    }

    /// The zooms at which the view draws each of some data tiles.
    fn draw_zooms(&self, src: &Source, tiles: impl Iterator<Item = TileId>) -> Vec<(TileId, DrawZoom)> {
        let (covering, view) = (self.covering(src), self.transform.zoom);
        let uses = |t: TileId| {
            let reads = move |rt: &&RenderTile| rt.canonical.z >= t.z && rt.canonical.parent_at(t.z) == t;
            covering.iter().filter(reads).map(move |rt| (t, DrawZoom { view, overscaled: rt.overscaled_z }))
        };
        tiles.flat_map(uses).collect()
    }

    /// Of the tiles that just arrived, keep only the features that a visible layer draws, if the host draws a
    /// tile once. Most features of an OpenMapTiles tile are POIs for closer zooms.
    fn drop_undrawn(&mut self, arrived: &[(String, TileId)]) {
        if self.keep_buckets || self.queries_enabled {
            return;
        }
        for (id, t) in arrived {
            let src = &self.sources[id.as_str()];
            let zoom = src.tiled().and_then(|c| c.only_zoom.borrow().get(t).copied().flatten());
            let Some(zoom) = zoom.filter(|_| !src.all_layers()) else { continue };
            let Some(Some(TileData::Vector(data))) = src.tile(t) else { continue };
            let tile = RenderTile { overscaled_z: zoom.overscaled, wrap: 0, canonical: *t };
            let (ctx, view) = (self.ctx(), self.eval_context(zoom.view));
            let visible: Vec<_> = (self.style.layers.iter())
                .filter(|l| l.source() == Some(id) && crate::layer_traits::traits(l.layer_type()).drawn)
                .filter(|l| !l.is_hidden(&view))
                .collect();
            let passing = |data: &mvt::Layer| {
                let readers: Vec<_> =
                    visible.iter().copied().filter(|l| l.source_layer() == Some(&data.name)).collect();
                // Fills and lines leave out few features, not worth evaluating their filters twice.
                let labels = |l: &&style::Layer| matches!(l.layer_type(), LayerType::Symbol | LayerType::Circle);
                if !readers.iter().all(labels) {
                    return None;
                }
                ctx.passing_features(&readers, zoom.view, &tile, data).filter(|p| p.contains(&false))
            };
            let passing: Vec<_> = data.iter().map(passing).collect();
            let Some(tiled) = self.sources.get_mut(id.as_str()).and_then(Source::tiled_mut) else { continue };
            // Nothing else holds a tile that just arrived.
            let Some(Some(TileData::Vector(data))) = tiled.tiles.get_mut(t) else { continue };
            let Some(data) = Arc::get_mut(data) else { continue };
            if passing.iter().all(Option::is_none) {
                // Complete for any other zoom as well.
                tiled.only_zoom.get_mut().insert(*t, None);
                continue;
            }
            for (layer, passing) in data.layers_mut().iter_mut().zip(passing) {
                if let Some(passing) = passing {
                    layer.retain(&passing);
                }
            }
        }
    }

    /// After a change of the view: keep the tiles whole that it draws at another zoom than earlier draws.
    pub(crate) fn recheck_draw_zooms(&mut self) {
        let mut shared = Vec::new();
        for (id, src) in &self.sources {
            let Some(tiled) = src.tiled() else { continue };
            let only_zoom = tiled.only_zoom.borrow();
            if only_zoom.values().all(Option::is_none) {
                continue;
            }
            let uses = self.draw_zooms(src, only_zoom.keys().copied());
            let other = uses.into_iter().filter(|(t, zoom)| only_zoom[t].is_some_and(|z| z != *zoom));
            shared.extend(other.map(|(t, _)| (id.clone(), t)));
        }
        self.keep_whole(shared);
    }

    /// Before a change of what the layers draw.
    pub(crate) fn forget_draw_zooms(&mut self) {
        let mut all = Vec::new();
        for (id, src) in &self.sources {
            let Some(tiled) = src.tiled() else { continue };
            let only_zoom = tiled.only_zoom.borrow();
            all.extend(only_zoom.iter().filter(|(_, zoom)| zoom.is_some()).map(|(t, _)| (id.clone(), *t)));
        }
        self.keep_whole(all);
    }

    /// Request these tiles again if they have arrived, and keep all their features from now on.
    fn keep_whole(&mut self, tiles: Vec<(String, TileId)>) {
        let mut changed = false;
        for (id, t) in tiles {
            let Some(src) = self.sources.get_mut(&id) else { continue };
            let Some(tiled) = src.tiled_mut() else { continue };
            tiled.only_zoom.get_mut().insert(t, None);
            let arrived = [tiled.tiles.remove(&t), tiled.other_density.remove(&t)];
            if arrived.iter().any(Option::is_some) {
                src.invalidate_tile_derived(t);
                changed = true;
            }
        }
        if changed {
            self.invalidate_frame();
            self.glyphs.invalidate_plan();
        }
    }
}
