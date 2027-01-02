//! Plain C-ABI exports for wasm32-unknown-unknown (no wasm-bindgen).
//!
//! Byte results (needs list, RGBA, PNG, error messages) go to a read-only output buffer accessed via
//! `out_ptr`/`out_len`; it stays valid until `clear_out` or the next call that writes to it. Inputs are copied in via `alloc`.
//! Check for zero before writing an input. Renderer and projection handles are
//! opaque numbers. They are never addresses and expire when freed.

#[cfg(feature = "font-faces")]
mod local;

use ml2d_render::{
    CompiledStyle, FrameOutput, GlyphCache, Projection, Renderer, ScreenCamera, ScreenProjection, SpriteCache, View,
    reproject::{ProjectedView, TileMatrixSet},
};
#[cfg(feature = "cpu")]
use ml2d_render::{RowFormat, Still};
use std::cell::{Cell, RefCell};

mod memory;
#[cfg(target_arch = "wasm32")]
mod words;
use memory::{Failure, encode_input, fail, with_inputs};
pub use memory::{alloc, dealloc};

thread_local! {
    // Handles are local to one instance and never recycled. Renderer::from_style
    // clones the Arcs it needs, so eviction cannot invalidate a live renderer.
    static LAST_HANDLE: Cell<u32> = const { Cell::new(0) };
    static RENDERERS: RefCell<Handles<Renderer>> = const { RefCell::new(Handles::new()) };
    static PROJECTIONS: RefCell<Handles<Projection>> = const { RefCell::new(Handles::new()) };
    static STYLES: RefCell<Handles<CompiledStyle>> = const { RefCell::new(Handles::new()) };
    static GLYPHS: RefCell<Handles<GlyphCache>> = const { RefCell::new(Handles::new()) };
    static SPRITES: RefCell<Handles<SpriteCache>> = const { RefCell::new(Handles::new()) };
    static INDEXES: RefCell<Handles<(u32, Box<ml2d_render::FeatureIndex>)>> = const { RefCell::new(Handles::new()) };
    static OUT: RefCell<FrameOutput> = const { RefCell::new(FrameOutput::Owned(Vec::new())) };
    /// The frame whose pieces OUT lists.
    #[cfg(feature = "gpu-prototype")]
    static GPU_FRAME: RefCell<Option<ml2d_render::GpuFrame>> = const { RefCell::new(None) };
    /// The file whose pieces OUT lists.
    static FILE: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
    /// Numeric results of point, camera and tile matrix queries, read via `xy_ptr`.
    static XY: RefCell<[f64; 6]> = const { RefCell::new([0.0; 6]) };
    static LAST_TILE_MATRIX: RefCell<Option<(String, String, TileMatrixSet)>> = const { RefCell::new(None) };
}

struct Handles<T> {
    entries: Vec<(u32, T)>,
}

impl<T> Handles<T> {
    const fn new() -> Self {
        Self { entries: Vec::new() }
    }

    fn insert(&mut self, value: T) -> u32 {
        let Some(handle) = LAST_HANDLE.get().checked_add(1) else {
            return fail(b"Handles exhausted");
        };
        if self.entries.try_reserve(1).is_err() {
            return fail(b"Cannot allocate a Wasm handle");
        }
        LAST_HANDLE.set(handle);
        self.entries.push((handle, value));
        handle
    }

    fn free(&mut self, handle: u32) {
        if let Some(i) = self.entries.iter().position(|(id, _)| *id == handle) {
            self.entries.swap_remove(i);
        }
    }
}

fn with_renderer<T: Failure>(id: u32, call: impl FnOnce(&mut Renderer) -> T) -> T {
    RENDERERS.with(|cell| {
        let Ok(mut renderers) = cell.try_borrow_mut() else { return fail(b"Renderer is in use") };
        let Some((_, renderer)) = renderers.entries.iter_mut().find(|(key, _)| *key == id) else {
            return fail(b"Invalid renderer handle");
        };
        call(renderer)
    })
}

fn with_projection(id: u32, call: impl FnOnce(&Projection) -> u32) -> u32 {
    PROJECTIONS
        .with_borrow(|projections| projections.entries.iter().find(|(key, _)| *key == id).map_or(0, |(_, p)| call(p)))
}

/// Create a glyph cache of about `limit` bytes to share between renderers.
#[unsafe(no_mangle)]
pub extern "C" fn glyph_cache_new(limit: usize) -> u32 {
    GLYPHS.with_borrow_mut(|caches| caches.insert(GlyphCache::new(limit)))
}

fn code_points(bytes: &[u8]) -> Option<Vec<u32>> {
    let (chunks, []) = bytes.as_chunks::<4>() else { return None };
    let mut points = Vec::new();
    points.try_reserve_exact(chunks.len()).ok()?;
    points.extend(chunks.iter().map(|&chunk| u32::from_le_bytes(chunk)));
    Some(points)
}

/// Forget the cached glyphs. Renderers keep those they have used.
#[unsafe(no_mangle)]
pub extern "C" fn glyph_cache_clear(handle: u32) {
    GLYPHS.with_borrow(|caches| {
        if let Some((_, cache)) = caches.entries.iter().find(|(id, _)| *id == handle) {
            cache.clear();
        }
    });
}

/// Estimated size of the cached glyphs in bytes.
#[unsafe(no_mangle)]
pub extern "C" fn glyph_cache_size(handle: u32) -> usize {
    GLYPHS.with_borrow(|caches| caches.entries.iter().find(|(id, _)| *id == handle).map_or(0, |(_, c)| c.size()))
}

/// Add a PBF that answers a request for the little-endian `u32` code points in `cps`, for a style's
/// `glyphs` URL and font stack. Returns 0 if some did not fit.
#[unsafe(no_mangle)]
pub extern "C" fn glyph_cache_preload(
    handle: u32,
    url_ptr: *const u8,
    url_len: usize,
    font_ptr: *const u8,
    font_len: usize,
    cps_ptr: *const u8,
    cps_len: usize,
    data_ptr: *const u8,
    data_len: usize,
) -> u32 {
    with_inputs(
        [(url_ptr, url_len), (font_ptr, font_len), (cps_ptr, cps_len), (data_ptr, data_len)],
        |[url_bytes, font_bytes, cps_bytes, data_bytes]| {
            let url = String::from_utf8_lossy(url_bytes);
            let font = String::from_utf8_lossy(font_bytes);
            let Some(cps) = code_points(cps_bytes) else { return fail(b"Invalid or oversized code point list") };
            GLYPHS.with_borrow(|caches| {
                let cache = caches.entries.iter().find(|(id, _)| *id == handle);
                cache.is_some_and(|(_, c)| c.preload(&url, &font, &cps, data_bytes)) as u32
            })
        },
    )
}

/// Release the handle. Renderers that use the cache keep it alive.
#[unsafe(no_mangle)]
pub extern "C" fn glyph_cache_free(handle: u32) {
    GLYPHS.with_borrow_mut(|caches| caches.free(handle));
}

/// Share the glyphs of a cache with a renderer that has not listed its needs yet.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_glyph_cache(r: u32, handle: u32) {
    with_renderer(r, |renderer| {
        GLYPHS.with_borrow(|caches| {
            if let Some((_, cache)) = caches.entries.iter().find(|(id, _)| *id == handle) {
                renderer.set_glyph_cache(cache);
            }
        });
    })
}

/// Create a sprite cache of about `limit` bytes to share between renderers.
#[unsafe(no_mangle)]
pub extern "C" fn sprite_cache_new(limit: usize) -> u32 {
    SPRITES.with_borrow_mut(|caches| caches.insert(SpriteCache::new(limit)))
}

/// Estimated size of the cached sprite sheets in bytes.
#[unsafe(no_mangle)]
pub extern "C" fn sprite_cache_size(handle: u32) -> usize {
    SPRITES.with_borrow(|caches| caches.entries.iter().find(|(id, _)| *id == handle).map_or(0, |(_, c)| c.size()))
}

/// Release the handle. Renderers that use the cache keep it alive.
#[unsafe(no_mangle)]
pub extern "C" fn sprite_cache_free(handle: u32) {
    SPRITES.with_borrow_mut(|caches| caches.free(handle));
}

/// Share the sprite sheets of a cache with a renderer that has not listed its needs yet.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_sprite_cache(r: u32, handle: u32) {
    with_renderer(r, |renderer| {
        SPRITES.with_borrow(|caches| {
            if let Some((_, cache)) = caches.entries.iter().find(|(id, _)| *id == handle) {
                renderer.set_sprite_cache(cache);
            }
        });
    })
}

/// Release the style handle. Renderers created from it remain valid.
#[unsafe(no_mangle)]
pub extern "C" fn style_free(handle: u32) {
    STYLES.with_borrow_mut(|styles| styles.free(handle));
}

#[unsafe(no_mangle)]
pub extern "C" fn renderer_enable_feature_queries(r: u32) {
    with_renderer(r, |renderer| {
        renderer.enable_feature_queries();
        renderer.defer_feature_hits();
    })
}

/// Detach the index without disturbing the last render's RGBA output.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_take_feature_index(r: u32) -> u32 {
    with_renderer(r, |renderer| {
        let Some(index) = renderer.take_feature_index() else { return 0 };
        INDEXES.with_borrow_mut(|indexes| indexes.insert((r, index)))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn feature_index_free(handle: u32) {
    INDEXES.with_borrow_mut(|indexes| indexes.free(handle));
}

#[unsafe(no_mangle)]
pub extern "C" fn feature_index_query(handle: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        let request = String::from_utf8_lossy(input);
        let result = INDEXES.with_borrow_mut(|indexes| {
            let (_, (renderer, index)) = indexes
                .entries
                .iter_mut()
                .find(|(id, _)| *id == handle)
                .ok_or_else(|| ml2d_render::Error::Unsupported("feature index expired".into()))?;
            if index.awaits_hits() {
                // `renderer_free` settles them, so the renderer is still alive.
                with_renderer(*renderer, |r| r.settle_hits());
            }
            index.complete();
            index.query_json(&request)
        });
        let ok = result.is_ok();
        set_out(result.unwrap_or_else(|error| error.to_string()).into_bytes());
        ok as u32
    })
}

fn set_out(bytes: Vec<u8>) {
    #[cfg(feature = "gpu-prototype")]
    GPU_FRAME.with(|f| *f.borrow_mut() = None);
    FILE.take();
    OUT.with(|o| *o.borrow_mut() = FrameOutput::Owned(bytes));
}

/// Release the shared output buffer once the host has copied its bytes.
#[unsafe(no_mangle)]
pub extern "C" fn clear_out() {
    set_out(Vec::new());
}

#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> *const u8 {
    OUT.with(|o| o.borrow().as_bytes().as_ptr())
}

/// Optional update for the current image. Null means no retained frame.
/// The four words are dx, dy, rectangle count (-1 for a new base), and a
/// pointer to [x0, y0, x1, y1] rectangles. Valid only until OUT is released.
#[unsafe(no_mangle)]
pub extern "C" fn out_update() -> *const isize {
    thread_local! {
        static HEADER: RefCell<[isize; 4]> = const { RefCell::new([0; 4]) };
    }
    OUT.with_borrow(|output| {
        let FrameOutput::Retained(_, update) = output else { return std::ptr::null() };
        HEADER.with_borrow_mut(|header| {
            *header = match update {
                None => [0, 0, -1, 0],
                Some(u) => [u.shift[0], u.shift[1], u.rects.len() as isize, u.rects.as_ptr() as isize],
            };
            header.as_ptr()
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn out_len() -> usize {
    OUT.with(|o| o.borrow().as_bytes().len())
}

/// Check a session overlay before publishing the composed style.
#[unsafe(no_mangle)]
pub extern "C" fn validate_overlay(ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| checked(CompiledStyle::validate_overlay(&String::from_utf8_lossy(input))))
}

/// Check a session's base style before publishing it.
#[unsafe(no_mangle)]
pub extern "C" fn validate_style(ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| checked(CompiledStyle::validate(&String::from_utf8_lossy(input))))
}

fn checked(result: Result<(), ml2d_render::Error>) -> u32 {
    match result {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Return a new instance-local style handle, or zero on error. Renderers of a `fixed` style
/// reject layer edits. Callers that omit the argument pass zero.
#[unsafe(no_mangle)]
pub extern "C" fn style_compile(ptr: *const u8, len: usize, fixed: u32) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        clear_out();
        let json = String::from_utf8_lossy(input);
        let compile = if fixed != 0 { CompiledStyle::compile_fixed } else { CompiledStyle::compile };
        match compile(&json) {
            Ok(style) => STYLES.with_borrow_mut(|styles| styles.insert(style)),
            Err(e) => {
                set_out(e.to_string().into_bytes());
                0
            }
        }
    })
}

// A single RGBA frame may occupy at most half the instance.
// Use device pixels including the padding that a heatmap may need.
fn fits_frame(width: u32, height: u32, pixel_ratio: f64, margin: u32) -> bool {
    let padding = 2.0 * (f64::from(margin) * pixel_ratio).round();
    let [w, h] = [width, height].map(|n| (f64::from(n) * pixel_ratio).round());
    w >= 1.0 && h >= 1.0 && (w + padding) * (h + padding) <= (memory::input_limit() / 4) as f64
}

fn valid_view(view: &View) -> bool {
    view.center.into_iter().all(f64::is_finite)
        && view.zoom.is_finite()
        && view.bearing.is_finite()
        && fits_frame(view.width, view.height, view.pixel_ratio, view.margin)
}

const BAD_VIEW: &[u8] = b"Invalid view or frame exceeds the Wasm memory budget";

/// Create a fresh renderer from a live style handle, with no fetched resources.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_from_style(
    handle: u32,
    lng: f64,
    lat: f64,
    zoom: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    margin: u32,
    tiled: u32,
) -> u32 {
    clear_out();
    let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
    if !valid_view(&view) {
        return fail(BAD_VIEW);
    }
    STYLES.with_borrow(|styles| match styles.entries.iter().find(|(id, _)| *id == handle) {
        Some((_, style)) => renderer_result(Ok(Renderer::from_style(style, view))),
        None => {
            set_out(b"No compiled style".to_vec());
            0
        }
    })
}

/// Returns a renderer handle, or zero with the error message in the output buffer.
/// `fixed` is as for `style_compile`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_new(
    style_ptr: *const u8,
    style_len: usize,
    lng: f64,
    lat: f64,
    zoom: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    margin: u32,
    tiled: u32,
    fixed: u32,
) -> u32 {
    with_inputs([(style_ptr, style_len)], |[style_bytes]| {
        let style = String::from_utf8_lossy(style_bytes);
        clear_out();
        let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
        if !valid_view(&view) {
            return fail(BAD_VIEW);
        }
        let new = if fixed != 0 { Renderer::new_fixed } else { Renderer::new };
        renderer_result(new(&style, view))
    })
}

/// Create the first session core only after checking the original base declaration.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_new_checked(
    style_ptr: *const u8,
    style_len: usize,
    lng: f64,
    lat: f64,
    zoom: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    margin: u32,
    tiled: u32,
) -> u32 {
    with_inputs([(style_ptr, style_len)], |[style_bytes]| {
        let style = String::from_utf8_lossy(style_bytes);
        clear_out();
        let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
        if !valid_view(&view) {
            return fail(BAD_VIEW);
        }
        renderer_result(Renderer::new_checked(&style, view))
    })
}

fn renderer_result(result: Result<Renderer, ml2d_render::Error>) -> u32 {
    match result {
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        Ok(mut r) => RENDERERS.with(|cell| {
            #[cfg(target_arch = "wasm32")]
            r.set_word_breaker(Some(words::breaker));
            let Ok(mut renderers) = cell.try_borrow_mut() else { return fail(b"Renderer is in use") };
            renderers.insert(r)
        }),
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Moves the camera of a live renderer, keeping its fetched and decoded resources. `tiled != 0`:
/// the view is a tile of a grid (`View::tiled`).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_view(
    r: u32,
    lng: f64,
    lat: f64,
    zoom: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    margin: u32,
    tiled: u32,
) -> u32 {
    with_renderer(r, |renderer| {
        let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
        if !valid_view(&view) {
            return fail(BAD_VIEW);
        }
        renderer.set_view(view);
        1
    })
}

/// Turn the screen after the tilt, before asking for needs (see `Renderer::set_roll`).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_roll(r: u32, roll: f64) -> u32 {
    with_renderer(r, |renderer| renderer.set_roll(roll).into())
}

/// Tilt the camera before asking for its needs (see `Renderer::set_pitch`).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_pitch(r: u32, pitch: f64) -> u32 {
    with_renderer(r, |renderer| renderer.set_pitch(pitch).into())
}

/// The map option `maxZoom` (see `Renderer::set_max_zoom`).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_max_zoom(r: u32, max_zoom: f64) {
    with_renderer(r, |renderer| {
        renderer.set_max_zoom(max_zoom);
    })
}

/// Experimental physical-pixel navigation for the continuous browser view.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_pixel_pan(
    r: u32,
    lng: f64,
    lat: f64,
    zoom: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    origin_lng: f64,
    origin_lat: f64,
    dx: i32,
    dy: i32,
) -> u32 {
    with_renderer(r, |renderer| {
        let view = View { center: [lng, lat], zoom, bearing: 0., width, height, pixel_ratio, margin: 0, tiled: false };
        if !valid_view(&view) || !origin_lng.is_finite() || !origin_lat.is_finite() {
            return fail(BAD_VIEW);
        }
        renderer.set_pixel_pan(view, [origin_lng, origin_lat], [dx, dy]);
        1
    })
}

/// Share small projection meshes across interleaved requests.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_reuse_projected_views(r: u32, enabled: u32) {
    with_renderer(r, |renderer| {
        renderer.reuse_projected_views(enabled != 0);
    })
}

/// See `Renderer::claim_output`. Call it before allocating the PROJJSON of a projected view.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_claim_output(r: u32, width: u32, height: u32, pixel_ratio: f64) {
    with_renderer(r, |renderer| renderer.claim_output(width, height, pixel_ratio));
}

/// Renders a box of a projected CRS instead of a Mercator camera (see
/// `Renderer::set_projected_view`). Returns 1, or 0 with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_projected_view(
    r: u32,
    projjson_ptr: *const u8,
    projjson_len: usize,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    margin: u32,
    tiled: u32,
) -> u32 {
    with_inputs([(projjson_ptr, projjson_len)], |[projjson_bytes]| {
        with_renderer(r, |renderer| {
            if !fits_frame(width, height, pixel_ratio, margin) {
                return fail(BAD_VIEW);
            }
            let projjson = String::from_utf8_lossy(projjson_bytes).into_owned();
            let bbox = [min_x, min_y, max_x, max_y];
            let view = ProjectedView { projjson, bbox, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
            checked(renderer.set_projected_view(&view))
        })
    })
}

/// See `Renderer::trim_tiles`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_trim_tiles(r: u32, keep_parent: u32) {
    with_renderer(r, |renderer| {
        renderer.trim_tiles(keep_parent != 0);
    })
}

/// See `Renderer::set_keep_buckets`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_keep_buckets(r: u32, keep: u32) {
    with_renderer(r, |renderer| {
        renderer.set_keep_buckets(keep != 0);
    })
}

/// Tiles needed or provided from now on are kept for render `ticket` (see
/// `Renderer::set_ticket`); a JS number, an integer below 2^53.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_ticket(r: u32, ticket: f64) {
    with_renderer(r, |renderer| {
        renderer.set_ticket(ticket as u64);
    })
}

/// The render of `ticket` is over: tiles only it needed may go (see `Renderer::end_ticket`).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_end_ticket(r: u32, ticket: f64) {
    with_renderer(r, |renderer| {
        renderer.end_ticket(ticket as u64);
    })
}

/// Supply glyph PBFs by font stack and code points (`renderer_glyph_needs` /
/// `renderer_provide_glyphs`) instead of range URLs through `renderer_needs` / `renderer_provide`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_external_glyphs(r: u32, enabled: u32) {
    with_renderer(r, |renderer| {
        renderer.set_external_glyphs(enabled != 0);
    })
}

fn write_urls(needs: &[ml2d_render::Resource], previews: &[String]) -> usize {
    let urls = needs.iter().map(|n| n.url.as_str()).chain(previews.iter().map(String::as_str));
    set_out(urls.collect::<Vec<_>>().join("\n").into_bytes());
    needs.len()
}

/// Writes the needed URLs, newline-separated, to the output buffer; returns their count.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_needs(r: u32) -> usize {
    with_renderer(r, |renderer| {
        clear_out();
        #[cfg(feature = "gpu-prototype")]
        renderer.settle_gpu_ground();
        write_urls(&renderer.needs(), &[])
    })
}

/// Writes the same URL list and count as `renderer_needs`, followed in
/// the output buffer by preview URLs to keep watching (excluded from the count).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_progressive_needs(r: u32) -> usize {
    with_renderer(r, |renderer| {
        clear_out();
        #[cfg(feature = "gpu-prototype")]
        renderer.settle_gpu_ground();
        let (needs, previews) = renderer.progressive_needs();
        write_urls(&needs, &previews)
    })
}

/// Prepare the base of a static tile waiting on glyphs.
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_prepare_base(r: u32) -> u32 {
    with_renderer(r, |renderer| renderer.prepare_base() as u32)
}

/// Release only the pixels prepared by the failed or cancelled ticket.
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_discard_base(r: u32, ticket: f64) {
    with_renderer(r, |renderer| {
        renderer.discard_base(ticket as u64);
    })
}

/// Whether tiles or documents that may add labels are still missing.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_labels_pending(r: u32) -> u32 {
    with_renderer(r, |renderer| renderer.labels_pending() as u32)
}

/// Writes missing glyphs by font stack to the output buffer; returns the font stack count.
/// Format: repeated `(font_len: u32le, font_utf8, cp_count: u32le, codepoints: [u32le])`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_glyph_needs(r: u32) -> usize {
    with_renderer(r, |renderer| {
        clear_out();
        write_glyph_needs(&renderer.glyph_needs())
    })
}

fn write_glyph_needs(needs: &[(String, Vec<u32>)]) -> usize {
    if needs.is_empty() {
        return 0;
    }
    let mut out = Vec::new();
    for (font, cps) in needs {
        out.extend_from_slice(&(font.len() as u32).to_le_bytes());
        out.extend_from_slice(font.as_bytes());
        out.extend_from_slice(&(cps.len() as u32).to_le_bytes());
        for &cp in cps {
            out.extend_from_slice(&cp.to_le_bytes());
        }
    }
    set_out(out);
    needs.len()
}

/// Provide glyph PBF bytes for `font` covering the little-endian `u32` code points in `cps`.
/// `found == 0` means the host could not fetch them.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_provide_glyphs(
    r: u32,
    font_ptr: *const u8,
    font_len: usize,
    cps_ptr: *const u8,
    cps_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    found: u32,
) {
    with_inputs(
        [(font_ptr, font_len), (cps_ptr, cps_len), (data_ptr, data_len)],
        |[font_bytes, cps_bytes, data_bytes]| {
            with_renderer(r, |renderer| {
                let font = String::from_utf8_lossy(font_bytes);
                let Some(cps) = code_points(cps_bytes) else { return fail(b"Invalid or oversized code point list") };
                let data = (found != 0).then_some(data_bytes);
                renderer.provide_glyphs(&font, &cps, data);
            })
        },
    )
}

/// Break labels into lines like GL JS (1) or by UAX #14 (0, the default).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_gl_js_line_breaks(r: u32, enabled: u32) {
    let mode = if enabled != 0 { ml2d_render::LineBreaking::GlJs } else { ml2d_render::LineBreaking::Unicode };
    with_renderer(r, |renderer| renderer.set_line_breaking(mode))
}

/// Match GL JS rendering more closely (1) — including GL JS line breaking and variable tile zooms
/// past 60 degrees pitch — or use ml2d-render's defaults (0).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_gl_js_compat(r: u32, enabled: u32) {
    with_renderer(r, |renderer| renderer.set_gl_js_compat(enabled != 0))
}

/// Let the host draw ideographs (`renderer_local_glyph_needs` / `renderer_provide_local_glyphs`).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_local_ideographs(r: u32, enabled: u32) {
    with_renderer(r, |renderer| {
        renderer.set_local_ideographs(enabled != 0);
    })
}

/// Writes the ideographs to draw to the output buffer, in the format of `renderer_glyph_needs`;
/// returns the font stack count.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_local_glyph_needs(r: u32) -> usize {
    with_renderer(r, |renderer| {
        clear_out();
        write_glyph_needs(&renderer.local_glyph_needs())
    })
}

/// Provide ideographs of `font` drawn by the host. Format: repeated `(codepoint: u32le, sdf_len: u32le,
/// width, height, left, top, advance: f64le, sdf)`. Returns 0 if the data is malformed.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_provide_local_glyphs(
    r: u32,
    font_ptr: *const u8,
    font_len: usize,
    data_ptr: *const u8,
    data_len: usize,
) -> u32 {
    with_inputs([(font_ptr, font_len), (data_ptr, data_len)], |[font_bytes, data_bytes]| {
        with_renderer(r, |renderer| {
            let font = String::from_utf8_lossy(font_bytes);
            let Some(glyphs) = local_glyphs(data_bytes) else { return 0 };
            renderer.provide_local_glyphs(&font, &glyphs);
            1
        })
    })
}

fn local_glyphs(mut data: &[u8]) -> Option<Vec<ml2d_render::LocalGlyph<'_>>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let mut word = || Some(u32::from_le_bytes(data.split_off(..4)?.try_into().ok()?));
        let (codepoint, len) = (word()?, word()? as usize);
        let mut metric = || Some(f64::from_le_bytes(data.split_off(..8)?.try_into().ok()?));
        let (width, height, left, top, advance) = (metric()?, metric()?, metric()?, metric()?, metric()?);
        let sdf = data.split_off(..len)?;
        out.push(ml2d_render::LocalGlyph { codepoint, width, height, left, top, advance, sdf });
    }
    Some(out)
}

/// Mark downloaded tiles, images and source documents as out of date, but keep drawing them.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_expire(r: u32) {
    with_renderer(r, |renderer| {
        renderer.expire();
    })
}

/// Like `renderer_needs`, for the expired resources of the current view.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_stale(r: u32) -> usize {
    with_renderer(r, |renderer| {
        clear_out();
        write_urls(&renderer.stale(), &[])
    })
}

/// `found == 0` means the host could not fetch the URL.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_provide(
    r: u32,
    url_ptr: *const u8,
    url_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    found: u32,
) {
    with_inputs([(url_ptr, url_len), (data_ptr, data_len)], |[url_bytes, data_bytes]| {
        with_renderer(r, |renderer| {
            let url = String::from_utf8_lossy(url_bytes);
            let data = (found != 0).then_some(data_bytes);
            renderer.provide(&url, data);
        })
    })
}

/// Bitmask of host-decoded pixel demand for `url`: bit 0 = raster tile or image source
/// (`Renderer::wants_pixels`), bit 1 = elevation tile (`Renderer::wants_dem_pixels`, simple
/// lossless `VP8L` WebP only).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_wants_pixels(r: u32, url_ptr: *const u8, url_len: usize) -> u32 {
    with_inputs([(url_ptr, url_len)], |[url_bytes]| {
        with_renderer(r, |renderer| {
            let url = String::from_utf8_lossy(url_bytes);

            u32::from(renderer.wants_pixels(&url)) | (u32::from(renderer.wants_dem_pixels(&url)) << 1)
        })
    })
}

/// Provide a resource with the straight RGBA8 that the host decoded from it.
/// See `Renderer::provide_decoded`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_provide_decoded(
    r: u32,
    url_ptr: *const u8,
    url_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    rgba_ptr: *const u8,
    rgba_len: usize,
    width: usize,
    height: usize,
) {
    with_inputs(
        [(url_ptr, url_len), (data_ptr, data_len), (rgba_ptr, rgba_len)],
        |[url_bytes, data_bytes, rgba_bytes]| {
            with_renderer(r, |renderer| {
                let url = String::from_utf8_lossy(url_bytes);
                renderer.provide_decoded(&url, data_bytes, width, height, rgba_bytes);
            })
        },
    )
}

/// One part of a resource of `total` bytes. See `Renderer::provide_part`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_provide_part(
    r: u32,
    url_ptr: *const u8,
    url_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    total: usize,
) {
    with_inputs([(url_ptr, url_len), (data_ptr, data_len)], |[url_bytes, data_bytes]| {
        with_renderer(r, |renderer| {
            let url = String::from_utf8_lossy(url_bytes);
            if total > memory::input_limit() || data_bytes.len() > total {
                renderer.provide(&url, None);
                return;
            }
            renderer.provide_part(&url, data_bytes, total);
        })
    })
}

/// Returns 1 with RGBA in the output buffer, or 0 with an error message. Keeps the tiles of
/// tickets `oldest` and later (see `renderer_set_ticket`).
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_render(r: u32, oldest: f64) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        frame_output(renderer.render_output(oldest as u64).map(|rgba| (rgba, false)))
    })
}

/// Like `renderer_render`, for a PNG, or a lossy WebP if `quality` is at most 100. A large picture is encoded while it
/// is drawn, to never hold all of its pixels. Returns 1 with the addresses and lengths of the pieces of the file
/// in the output buffer, 2 with RGBA that is left to encode, or 0 with an error message.
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_render_still(r: u32, oldest: f64, quality: u32) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        let lossy = u8::try_from(quality).ok().filter(|&quality| quality <= 100);
        let still = match lossy {
            // The encoder of this build refuses the pixels like those of a small picture.
            Some(_) if cfg!(not(feature = "extra-encoders")) => {
                renderer.render_output(oldest as u64).map(Still::Pixels)
            }
            Some(quality) => renderer.render_still(oldest as u64, RowFormat::Webp(quality)),
            None => renderer.render_still(oldest as u64, RowFormat::Png),
        };
        match still {
            Ok(Still::Encoded(file)) => {
                set_out(
                    file.iter().flat_map(|p| [p.as_ptr() as u32, p.len() as u32]).flat_map(u32::to_le_bytes).collect(),
                );
                FILE.set(file);
                1
            }
            Ok(Still::Pixels(rgba)) => frame_output(Ok((rgba, true))),
            Err(e) => frame_output(Err(e)),
        }
    })
}

/// Render with symbol time measured in fade durations. A non-finite time disables fades.
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_render_frame(r: u32, oldest: f64, time: f64) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        frame_output(renderer.render_frame_output(oldest as u64, Some(time)))
    })
}

/// Like renderer_render, returning 2 when another animation frame is needed.
/// `now_ms` is a monotonic timestamp in milliseconds (non-finite disables all fades);
/// `symbol_fade_duration` is in milliseconds (`<= 0` or non-finite disables symbol fades
/// while still allowing raster fades via `raster-fade-duration`).
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_render_frame_ms(r: u32, oldest: f64, now_ms: f64, symbol_fade_duration: f64) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        frame_output(renderer.render_frame_ms_output(oldest as u64, Some(now_ms), symbol_fade_duration))
    })
}

/// Like renderer_render_frame_ms, with a host poll between phases and layers.
/// Status 3 means the host cancelled the draw and there is no output.
/// The imported interrupt poll must not reenter Wasm or throw.
#[cfg(all(feature = "interruptible", target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_render_interruptible(r: u32, oldest: f64, now_ms: f64, symbol_fade_duration: f64) -> u32 {
    with_renderer(r, |renderer| {
        #[link(wasm_import_module = "ml2drender")]
        unsafe extern "C" {
            fn interrupted() -> u32;
        }
        clear_out();
        let poll = || unsafe { interrupted() != 0 };
        match renderer.render_frame_ms_until(oldest as u64, Some(now_ms), symbol_fade_duration, Some(&poll)) {
            Ok(Some(frame)) => frame_output(Ok(frame)),
            Ok(None) => 3,
            Err(e) => frame_output(Err(e)),
        }
    })
}

#[cfg(feature = "cpu")]
fn frame_output(result: Result<(FrameOutput, bool), ml2d_render::Error>) -> u32 {
    match result {
        Ok((rgba, pending)) => {
            OUT.with(|o| *o.borrow_mut() = rgba);
            1 + u32::from(pending)
        }
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// See `Renderer::set_export_source`; an empty name is `None`. Returns 1, or 0 with an error
/// message in the output buffer.
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_export_source(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let source = String::from_utf8_lossy(input);
            checked(renderer.set_export_source(Some(&*source).filter(|s| !s.is_empty())))
        })
    })
}

/// See `Renderer::set_global_state_json`; empty input restores style defaults. Returns 1, or 0
/// with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_global_state(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let json = (len != 0).then(|| String::from_utf8_lossy(input));
            checked(renderer.set_global_state_json(json.as_deref()))
        })
    })
}

/// See `Renderer::set_feature_states_json`; empty input clears feature states. Returns 1, or 0
/// with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_feature_states(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let json = (len != 0).then(|| String::from_utf8_lossy(input));
            checked(renderer.set_feature_states_json(json.as_deref()))
        })
    })
}

/// Returns the new feature state revision, zero for a stale base or -1 for invalid input.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_sync_feature_states(r: u32, base: u32, ptr: *const u8, len: usize) -> i32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let json = String::from_utf8_lossy(input);
            match renderer.sync_feature_states_json(base, &json) {
                Ok(revision) => revision as i32,
                Err(e) => {
                    set_out(e.to_string().into_bytes());
                    -1
                }
            }
        })
    })
}

/// Replaces the style of a live renderer while keeping compatible fetched resources.
/// Returns 1, or 0 with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_style(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let json = String::from_utf8_lossy(input);
            clear_out();
            checked(renderer.set_style(&json))
        })
    })
}

/// Apply runtime image updates (see `Renderer::sync_images_json`).
/// Returns the new revision, zero on a stale base or -1 on error.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_sync_images(
    r: u32,
    base: u32,
    ptr: *const u8,
    len: usize,
    data_ptr: *const u8,
    data_len: usize,
) -> i32 {
    with_inputs([(ptr, len), (data_ptr, data_len)], |[input, data_bytes]| {
        with_renderer(r, |renderer| {
            let json = String::from_utf8_lossy(input);
            match renderer.sync_images_json(base, &json, data_bytes) {
                Ok(revision) => revision as i32,
                Err(e) => {
                    set_out(e.to_string().into_bytes());
                    -1
                }
            }
        })
    })
}

/// Applies a JSON array of layer edits atomically (see `Renderer::apply_layer_edits_json`).
/// Returns 1, or 0 with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_apply_layer_edits(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let json = String::from_utf8_lossy(input);
            clear_out();
            checked(renderer.apply_layer_edits_json(&json))
        })
    })
}

/// Return a frame without another copy of it: the output lists the address and length of each piece as
/// little-endian u32 pairs. They stay valid as long as the output.
#[cfg(feature = "gpu-prototype")]
fn gpu_frame(result: Result<ml2d_render::GpuFrame, ml2d_render::Error>) -> u32 {
    let frame = match result {
        Ok(frame) => frame,
        Err(error) => return encoded(Err(error)),
    };
    let list = frame
        .parts()
        .map(|part| match part {
            ml2d_render::GpuFramePart::Bytes(bytes) => (bytes.as_ptr() as usize, bytes.len()),
            ml2d_render::GpuFramePart::Words(words) => (words.as_ptr() as usize, size_of_val(words)),
        })
        .filter(|&(_, len)| len > 0)
        .flat_map(|(at, len)| [at as u32, len as u32])
        .flat_map(u32::to_le_bytes)
        .collect();
    set_out(list);
    GPU_FRAME.with(|f| *f.borrow_mut() = Some(frame));
    1
}

/// Features without tiles from JSON. A snapshot `{source, crs, features}` returns
/// a revision. Pass it as `base` in the next edit `{source, base, upsert, remove}`.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_batch(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[json]| {
        with_renderer(r, |renderer| encoded(renderer.apply_batch_json(json).map(|rev| rev.to_le_bytes().to_vec())))
    })
}

#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_batch(r: u32, ptr: *const u8, len: usize) -> u32 {
    renderer_batch(r, ptr, len)
}

/// Prepare a frame for the WebGPU prototype (see `Renderer::gpu_frame`), listed in pieces. On success, take
/// its hits with `renderer_take_feature_index`.
#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_frame(r: u32) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        gpu_frame(renderer.gpu_frame())
    })
}

/// Make the next frame complete (see `Renderer::reset_gpu`).
#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_reset(r: u32) {
    with_renderer(r, |renderer| renderer.reset_gpu());
}

/// See `Renderer::hide_marks_behind_buildings`.
#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_hide_marks(r: u32, hide: u32) {
    with_renderer(r, |renderer| renderer.hide_marks_behind_buildings(hide != 0));
}

/// Tilt a globe before asking for its needs (see `Renderer::set_gpu_pitch`).
#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_pitch(r: u32, pitch: f64) -> u32 {
    with_renderer(r, |renderer| renderer.set_gpu_pitch(pitch).into())
}

/// Prepare an interactive frame at a pitch in degrees.
#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_frame_pitched(r: u32, pitch: f64) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        gpu_frame(renderer.gpu_frame_at_pitch(pitch))
    })
}

/// Software camera sharing the grid installed by renderer_gpu_terrain.
#[cfg(all(feature = "gpu-prototype", feature = "cpu"))]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_render_pitched(r: u32, pitch: f64, now: f64, fade: f64, lighting: f64) -> u32 {
    with_renderer(r, |renderer| {
        renderer.set_ground_lighting(lighting);
        clear_out();
        if now.is_finite() {
            let result = renderer.render_at_pitch_ms(pitch, 0, now, fade);
            let pending = matches!(result, Ok((_, true)));
            let ok = encoded(result.map(|(pixels, _)| pixels));
            if pending && ok != 0 { 2 } else { ok }
        } else {
            encoded(renderer.render_at_pitch(pitch))
        }
    })
}

/// Prepare a frame of an animated view (see `Renderer::gpu_frame_ms`). A `now` that is not finite ends all fades.
#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_frame_ms(r: u32, pitch: f64, oldest: f64, now: f64, symbol_fade: f64) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        gpu_frame(renderer.gpu_frame_ms(pitch, oldest as u64, Some(now), symbol_fade))
    })
}

/// Set the WebGPU terrain grid from little-endian f32 meters, north row first.
#[cfg(feature = "gpu-prototype")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_gpu_terrain(
    r: u32,
    w: f64,
    s: f64,
    e: f64,
    n: f64,
    cols: u32,
    rows: u32,
    ptr: *const u8,
    len: usize,
) -> u32 {
    with_inputs([(ptr, len)], |[bytes]| {
        with_renderer(r, |renderer| {
            clear_out();
            if cols > 257 || rows > 257 || len != cols as usize * rows as usize * 4 {
                return fail(b"Invalid elevation grid dimensions");
            }
            let samples = bytes.as_chunks::<4>().0.iter().copied().map(f32::from_le_bytes).collect();
            encoded(renderer.set_gpu_terrain([w, s, e, n], [cols as usize, rows as usize], samples).map(|_| Vec::new()))
        })
    })
}

/// Registers `width` x `height` straight-alpha RGBA pixels as an image, with the JSON options of a sprite
/// index entry (see `Renderer::add_image_rgba`). Returns 1, or 0 with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_add_image(
    r: u32,
    name_ptr: *const u8,
    name_len: usize,
    rgba_ptr: *const u8,
    rgba_len: usize,
    width: u32,
    height: u32,
    options_ptr: *const u8,
    options_len: usize,
) -> u32 {
    with_inputs(
        [(name_ptr, name_len), (options_ptr, options_len), (rgba_ptr, rgba_len)],
        |[name_bytes, options_bytes, rgba_bytes]| {
            with_renderer(r, |renderer| {
                let name = String::from_utf8_lossy(name_bytes);
                let options = String::from_utf8_lossy(options_bytes);
                checked(renderer.add_image_rgba(&name, rgba_bytes, [width as usize, height as usize], &options))
            })
        },
    )
}

/// Registers or replaces `width` x `height` straight-alpha RGBA pixels as an image (including a
/// sprite image), with the JSON options of a sprite index entry (see `Renderer::set_image_rgba`).
/// Returns 1, or 0 with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_set_image(
    r: u32,
    name_ptr: *const u8,
    name_len: usize,
    rgba_ptr: *const u8,
    rgba_len: usize,
    width: u32,
    height: u32,
    options_ptr: *const u8,
    options_len: usize,
) -> u32 {
    with_inputs(
        [(name_ptr, name_len), (options_ptr, options_len), (rgba_ptr, rgba_len)],
        |[name_bytes, options_bytes, rgba_bytes]| {
            with_renderer(r, |renderer| {
                let name = String::from_utf8_lossy(name_bytes);
                let options = String::from_utf8_lossy(options_bytes);
                checked(renderer.set_image_rgba(&name, rgba_bytes, [width as usize, height as usize], &options))
            })
        },
    )
}

/// Removes an image registered with `renderer_add_image`. Returns 1, or 0 with an error message in the
/// output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_remove_image(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let name = String::from_utf8_lossy(input);
            checked(renderer.remove_image(&name))
        })
    })
}

/// Removes an image by name, whether added at runtime or loaded from a sprite sheet (see
/// `Renderer::delete_image`). Returns 1, or 0 with an error message in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_delete_image(r: u32, ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| {
        with_renderer(r, |renderer| {
            let name = String::from_utf8_lossy(input);
            checked(renderer.delete_image(&name))
        })
    })
}

/// Returns 1 with the export source's tile in the output buffer (see `Renderer::export_tile`), or 0
/// with an error message.
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_export_tile(r: u32, oldest: f64) -> u32 {
    with_renderer(r, |renderer| {
        clear_out();
        encoded(renderer.export_tile(oldest as u64))
    })
}

/// Encodes RGBA8 pixels; returns 1 with PNG in the output buffer, or 0 with an error message.
#[unsafe(no_mangle)]
pub extern "C" fn encode_png(ptr: *const u8, len: usize, width: u32, height: u32) -> u32 {
    encode_input(ptr, len, |data| ml2d_render::encode_png(data, width, height))
}

fn encoded(result: Result<Vec<u8>, ml2d_render::Error>) -> u32 {
    match result {
        Ok(data) => {
            set_out(data);
            1
        }
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Encodes RGBA8 pixels; returns 1 with lossless WebP in the output buffer, or 0 with an error message.
#[cfg(feature = "extra-encoders")]
#[unsafe(no_mangle)]
pub extern "C" fn encode_webp(ptr: *const u8, len: usize, width: u32, height: u32) -> u32 {
    encode_input(ptr, len, |data| ml2d_render::encode_webp(data, width, height))
}

/// Encode a VP8 still with lossless alpha at quality 0–100.
#[cfg(feature = "extra-encoders")]
#[unsafe(no_mangle)]
pub extern "C" fn encode_webp_lossy(ptr: *const u8, len: usize, width: u32, height: u32, quality: u32) -> u32 {
    encode_input(ptr, len, |data| ml2d_render::encode_webp_lossy(data, width, height, quality.min(100) as u8))
}

/// Encodes RGBA8 pixels; returns 1 with a JPEG (flattened over black) in the output buffer, or 0 with an error message.
#[cfg(feature = "extra-encoders")]
#[unsafe(no_mangle)]
pub extern "C" fn encode_jpeg(ptr: *const u8, len: usize, width: u32, height: u32, quality: u32) -> u32 {
    encode_input(ptr, len, |data| ml2d_render::encode_jpeg(data, width, height, quality.min(100) as u8))
}

/// Pointer to `r`'s settled straight-RGBA pixels when clean and matching `width`×`height`,
/// or null otherwise. Valid only while no mutating call runs on `r`.
#[cfg(feature = "cpu")]
#[unsafe(no_mangle)]
pub extern "C" fn renderer_retained_rgba(r: u32, width: u32, height: u32) -> *const u8 {
    with_renderer(r, |renderer| match renderer.retained_rgba() {
        Some((bytes, w, h)) if w == width && h == height => bytes.as_ptr(),
        _ => std::ptr::null(),
    })
}

/// Returns a projection handle for a PROJJSON CRS, or zero with the error message in
/// the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn projection_new(ptr: *const u8, len: usize) -> u32 {
    with_inputs([(ptr, len)], |[input]| match Projection::parse(&String::from_utf8_lossy(input)) {
        Ok(p) => PROJECTIONS.with_borrow_mut(|projections| projections.insert(p)),
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn xy_ptr() -> *const f64 {
    XY.with(|xy| xy.as_ptr() as *const f64)
}

// Copy out the camera immediately on the host, before the next use of xy_ptr.
fn set_camera(view: Option<ml2d_render::MercatorCamera>) -> u32 {
    let Some(v) = view else { return 0 };
    XY.with_borrow_mut(|xy| {
        *xy = [v.lng, v.y, v.zoom, v.width.into(), v.height.into(), 0.0];
    });
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn tile_camera(z: u32, x: u32, y: u32, size: u32) -> u32 {
    set_camera(ml2d_render::MercatorCamera::checked_tile(z, x, y, size))
}

#[unsafe(no_mangle)]
pub extern "C" fn fit_lng_lat(west: f64, south: f64, east: f64, north: f64, size: u32) -> u32 {
    set_camera(ml2d_render::MercatorCamera::fit_lng_lat([west, south, east, north], size))
}

#[unsafe(no_mangle)]
pub extern "C" fn fit_size(dx: f64, dy: f64, size: u32) {
    let [w, h] = ProjectedView::fit_size(dx, dy, size);
    set_xy([w.into(), h.into()]);
}

#[unsafe(no_mangle)]
pub extern "C" fn camera_bbox(x: f64, y: f64, zoom: f64, unit: f64, width: u32, height: u32) {
    let bbox = ProjectedView::camera_bbox([x, y], zoom, unit, width, height);
    XY.with_borrow_mut(|xy| xy[..4].copy_from_slice(&bbox));
}

fn set_xy(p: [f64; 2]) -> u32 {
    XY.with(|xy| xy.borrow_mut()[..2].copy_from_slice(&p));
    (p[0].is_finite() && p[1].is_finite()) as u32
}

/// Provided resources that could not be read since the last call, as JSON in the output buffer.
/// Returns the byte length (0 when there are none, leaving the output buffer untouched).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_take_failures(r: u32) -> u32 {
    with_renderer(r, |renderer| {
        let Some(json) = renderer.take_failures_json() else { return 0 };
        let len = json.len() as u32;
        set_out(json.into_bytes());
        len
    })
}

/// Current source attributions as JSON in the output buffer. Returns the byte length (0 when empty,
/// leaving the output buffer untouched).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_attributions(r: u32) -> u32 {
    with_renderer(r, |renderer| {
        let json = renderer.attributions_json();
        if json == "[]" {
            return 0;
        }
        let len = json.len() as u32;
        set_out(json.into_bytes());
        len
    })
}

/// The two values resolved by the renderer for the submitted view, at
/// `xy_ptr`: clamped zoom and globe weight (0 for Mercator, -1 for identity).
#[unsafe(no_mangle)]
pub extern "C" fn renderer_screen_camera(r: u32) -> u32 {
    with_renderer(r, |renderer| {
        let Some(camera) = renderer.screen_camera() else { return 0 };
        let weight = match camera.projection {
            ScreenProjection::Identity => -1.0,
            ScreenProjection::Mercator => 0.0,
            ScreenProjection::Globe(weight) => weight,
        };
        set_xy([camera.view.zoom, weight])
    })
}

/// Effective center in degrees at `xy_ptr`, including any accepted pixel pan.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_screen_center(r: u32) -> u32 {
    with_renderer(r, |renderer| {
        let Some(camera) = renderer.screen_camera() else { return 0 };
        set_xy(camera.view.center)
    })
}

/// Query a captured camera without keeping a renderer handle alive. The
/// input and output use CSS pixels and degrees. Returns 0 outside the domain.
#[unsafe(no_mangle)]
pub extern "C" fn screen_point(
    lng: f64,
    lat: f64,
    zoom: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    weight: f64,
    inverse: u32,
    x: f64,
    y: f64,
) -> u32 {
    let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin: 0, tiled: false };
    let projection = if weight < 0.0 {
        ScreenProjection::Identity
    } else if weight == 0.0 {
        ScreenProjection::Mercator
    } else {
        ScreenProjection::Globe(weight)
    };
    let camera = ScreenCamera { view, projection, pitch: 0., roll: 0. };
    let point = if inverse != 0 { camera.unproject([x, y]) } else { camera.project([x, y]) };
    set_xy(point.unwrap_or([f64::NAN; 2]))
}

/// Degrees → CRS units at `xy_ptr`; returns 0 where the CRS has no point (e.g. the far side of a
/// geostationary view).
#[unsafe(no_mangle)]
pub extern "C" fn projection_forward(p: u32, lng: f64, lat: f64) -> u32 {
    with_projection(p, |projection| set_xy(projection.forward(lng, lat)))
}

/// CRS units → degrees `[lng, lat]` at `xy_ptr`; returns 0 where the inverse has no point.
#[unsafe(no_mangle)]
pub extern "C" fn projection_inverse(p: u32, x: f64, y: f64) -> u32 {
    with_projection(p, |projection| set_xy(projection.inverse([x, y]).unwrap_or([f64::NAN, f64::NAN])))
}

/// Tile `z/x/y` of the grid `grid` (JSON, see `TileMatrixSet::parse`) of the CRS `projjson` at `xy_ptr`:
/// its box (min x, min y, max x, max y), its height over its width, and the grid's CRS units per CSS pixel
/// of a camera at zoom 0. Returns 0 with the error message in the output buffer for a grid it does not
/// read or a tile not of it.
#[unsafe(no_mangle)]
pub extern "C" fn tile_matrix(
    projjson: *const u8,
    projjson_len: usize,
    grid: *const u8,
    grid_len: usize,
    z: u32,
    x: u32,
    y: u32,
) -> u32 {
    with_inputs([(projjson, projjson_len), (grid, grid_len)], |[projjson_data, grid_data]| {
        let projjson = String::from_utf8_lossy(projjson_data);
        let grid = String::from_utf8_lossy(grid_data);
        let tile = LAST_TILE_MATRIX.with_borrow_mut(|last| {
            if last.as_ref().is_none_or(|(p, g, _)| p != projjson.as_ref() || g != grid.as_ref()) {
                let parsed = TileMatrixSet::parse(&grid, &projjson)?;
                *last = Some((projjson.into_owned(), grid.into_owned(), parsed));
            }
            let g = &last.as_ref().unwrap().2;
            Ok::<_, ml2d_render::Error>((g.tile(z, x, y)?, g.unit_at_zoom0()))
        });
        match tile {
            Ok(((b, aspect), unit)) => {
                XY.with(|xy| *xy.borrow_mut() = [b[0], b[1], b[2], b[3], aspect, unit]);
                1
            }
            Err(e) => {
                set_out(e.to_string().into_bytes());
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn projection_free(p: u32) {
    PROJECTIONS.with_borrow_mut(|projections| projections.free(p));
}

#[unsafe(no_mangle)]
pub extern "C" fn renderer_free(r: u32) {
    release_renderer(r, false);
}

/// Release a disposable renderer before encoding the pixels owned by OUT.
#[unsafe(no_mangle)]
pub extern "C" fn renderer_free_keep_output(r: u32) {
    release_renderer(r, true);
}

fn release_renderer(r: u32, keep_output: bool) {
    RENDERERS.with(|cell| {
        let Ok(mut renderers) = cell.try_borrow_mut() else { return };
        if let Some(i) = renderers.entries.iter().position(|(id, _)| *id == r) {
            if !keep_output {
                clear_out();
            }
            // An index may outlive the renderer, so finish its hits first.
            let (_, mut renderer) = renderers.entries.swap_remove(i);
            renderer.settle_hits();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory::input;

    const EMPTY: &[u8] = br#"{"version":8,"sources":{},"layers":[]}"#;

    fn new_renderer() -> u32 {
        let p = input(EMPTY);
        let handle = renderer_new(p, EMPTY.len(), 0., 0., 0., 0., 32, 32, 1., 0, 0, 0);
        dealloc(p, EMPTY.len());
        assert_ne!(handle, 0);
        handle
    }

    #[test]
    fn rejects_unowned_or_partial_inputs_before_reading_them() {
        let p = input(EMPTY);
        assert_eq!(validate_style(std::ptr::null(), EMPTY.len()), 0);
        assert_eq!(validate_style(p, usize::MAX), 0);
        assert_eq!(validate_style(p.wrapping_add(1), EMPTY.len()), 0);
        dealloc(p, EMPTY.len() + 1);
        dealloc(p.wrapping_add(1), EMPTY.len() - 1);
        assert_eq!(validate_style(p, EMPTY.len()), 1);
        dealloc(p, EMPTY.len());
        dealloc(p, EMPTY.len());
        assert_eq!(validate_style(p, EMPTY.len()), 0);
    }

    #[test]
    fn renderer_ids_expire_and_do_not_alias_other_kinds() {
        let renderer = new_renderer();
        let glyphs = glyph_cache_new(64);
        assert_ne!(renderer, glyphs);
        assert_eq!(renderer_render(glyphs, 0.), 0);
        assert_eq!(projection_forward(renderer, 0., 0.), 0);
        renderer_free(glyphs);
        assert_eq!(renderer_render(renderer, 0.), 1);
        renderer_free(renderer);
        renderer_free(renderer);
        let next = new_renderer();
        assert_ne!(renderer, next);
        assert_eq!(renderer_render(renderer, 0.), 0);
        assert_eq!(renderer_render(next, 0.), 1);
        renderer_free(next);
        glyph_cache_free(glyphs);
    }

    #[test]
    fn invalid_updates_preserve_the_previous_view_and_revision() {
        let id = new_renderer();
        for (width, ratio, margin) in [(u32::MAX, 1., 0), (1, f64::NAN, 0), (1, 1., u32::MAX)] {
            assert_eq!(renderer_set_view(id, 0., 0., 0., 0., width, 32, ratio, margin, 0), 0);
        }
        let p = input(b"{}");
        assert_eq!(renderer_sync_feature_states(id, 0, p, 3), -1);
        assert_eq!(renderer_sync_images(id, 0, p, 2, p, 3), -1);
        dealloc(p, 2);
        assert_eq!(renderer_render(id, 0.), 1);
        assert_eq!(out_len(), 32 * 32 * 4);
        renderer_free(id);
    }

    #[test]
    fn encoding_accepts_only_live_input_and_frame_slices() {
        let p = input(&[1, 2, 3, 4, 5]);
        assert_eq!(encode_png(p.wrapping_add(1), 4, 1, 1), 1);
        assert_eq!(encode_png(p.wrapping_add(2), 4, 1, 1), 0);
        dealloc(p, 5);
        assert_eq!(encode_png(p, 4, 1, 1), 0);
        set_out(vec![0, 0, 0, 255]);
        let output = out_ptr();
        clear_out();
        assert_eq!(encode_png(output, 4, 1, 1), 0);
    }

    #[test]
    fn tile_matrix_cache_reuses_and_switches_grids() {
        let proj = r#"{"type":"GeographicCRS","name":"WGS 84","datum":{"type":"GeodeticReferenceFrame","name":"WGS 84","ellipsoid":{"name":"WGS 84","semi_major_axis":6378137,"inverse_flattening":298.257223563}},"coordinate_system":{"subtype":"ellipsoidal","axis":[{"name":"Longitude","abbreviation":"lon","direction":"east","unit":"degree"},{"name":"Latitude","abbreviation":"lat","direction":"north","unit":"degree"}]}}"#;
        let grid_a = r#"{"origin":[-180,90],"extentAtZoom0":360}"#;
        let grid_b = r#"{"origin":[-90,45],"extentAtZoom0":180}"#;
        let bad = b"{}";

        let query = |grid: &[u8], z, x, y| {
            let p = input(proj.as_bytes());
            let g = input(grid);
            let result = tile_matrix(p, proj.len(), g, grid.len(), z, x, y);
            dealloc(p, proj.len());
            dealloc(g, grid.len());
            result
        };
        assert_eq!(query(grid_a.as_bytes(), 1, 0, 0), 1);
        assert_eq!(XY.with(|xy| xy.borrow()[..4].to_vec()), vec![-180.0, -90.0, 0.0, 90.0]);
        assert_eq!(query(grid_a.as_bytes(), 1, 1, 0), 1);
        assert_eq!(XY.with(|xy| xy.borrow()[..4].to_vec()), vec![0.0, -90.0, 180.0, 90.0]);
        assert_eq!(query(bad, 0, 0, 0), 0);
        assert_eq!(query(grid_b.as_bytes(), 0, 0, 0), 1);
        assert_eq!(XY.with(|xy| xy.borrow()[..4].to_vec()), vec![-90.0, -135.0, 90.0, 45.0]);
    }

    #[test]
    fn retained_output_survives_camera_changes_and_can_feed_an_encoder() {
        let style = r##"{
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"Point","coordinates":[0,0]}}},
            "layers":[{"id":"dot","type":"circle","source":"s","paint":{"circle-color":"#c33170"}}]
        }"##;
        let view = |dx: f64| View {
            center: [dx * 360.0 / 8192.0, 0.0],
            zoom: 4.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(style, view(0.0)).unwrap();
        r.set_view(view(1.0));
        let handle = renderer_result(Ok(r));
        let output = || OUT.with_borrow(|out| out.as_bytes().to_vec());
        assert_eq!(renderer_render(handle, 0.0), 1);
        OUT.with_borrow(|out| {
            let FrameOutput::Retained(pixels, None) = out else { panic!("expected a retained frame") };
            assert_eq!(std::rc::Rc::strong_count(pixels), 2);
        });
        let ptr = out_ptr();
        let before = output();
        // A pan scrolls the retained image immediately, before another render.
        with_renderer(handle, |r| r.set_view(view(8.0)));
        assert_eq!(out_ptr(), ptr);
        assert_eq!(output(), before);
        assert_eq!(encode_png(ptr, out_len(), 64, 64), 1);
        assert_eq!(output(), ml2d_render::encode_png(&before, 64, 64).unwrap());

        assert_eq!(renderer_render_frame(handle, 0.0, f64::NAN), 1);
        let moved = output();
        assert_ne!(moved, before);
        assert_eq!(moved, Renderer::new(style, view(8.0)).unwrap().render().unwrap());
        let reused = out_ptr();
        clear_out();
        assert_eq!(renderer_render_frame_ms(handle, 0.0, f64::NAN, 0.0), 1);
        assert_eq!(out_ptr(), reused);
        assert_eq!(output(), moved);
        let retained = renderer_retained_rgba(handle, 64, 64);
        assert!(!retained.is_null());
        clear_out();
        assert_eq!(encode_png(retained, moved.len(), 64, 64), 1);
        assert_eq!(output(), ml2d_render::encode_png(&moved, 64, 64).unwrap());
        assert_eq!(renderer_render(handle, 0.0), 1);
        let ptr = out_ptr();
        renderer_free_keep_output(handle);
        assert_eq!(encode_png(ptr, out_len(), 64, 64), 1);
        assert_eq!(output(), ml2d_render::encode_png(&moved, 64, 64).unwrap());
        assert_eq!(encode_png(retained, moved.len(), 64, 64), 0);
    }
}
