//! Plain C-ABI exports for wasm32-unknown-unknown (no wasm-bindgen).
//!
//! Byte results (needs list, RGBA, PNG, error messages) go to a read-only output buffer accessed via
//! `out_ptr`/`out_len`; it stays valid until `clear_out` or the next call that writes to it. Inputs are copied in via `alloc`.

#[cfg(feature = "font-faces")]
mod local;

use ml2drender::{
    CompiledStyle, FrameOutput, GlyphCache, Projection, Renderer, ScreenCamera, ScreenProjection, SpriteCache, View,
    reproject::{ProjectedView, TileMatrixSet},
};
use std::cell::RefCell;

thread_local! {
    // Handles are local to one instance and never recycled. Renderer::from_style
    // clones the Arcs it needs, so eviction cannot invalidate a live renderer.
    static STYLES: RefCell<Handles<CompiledStyle>> = const { RefCell::new(Handles::new()) };
    static GLYPHS: RefCell<Handles<GlyphCache>> = const { RefCell::new(Handles::new()) };
    static SPRITES: RefCell<Handles<SpriteCache>> = const { RefCell::new(Handles::new()) };
    static INDEXES: RefCell<Handles<(*mut Renderer, Box<ml2drender::FeatureIndex>)>> = const { RefCell::new(Handles::new()) };
    static OUT: RefCell<FrameOutput> = const { RefCell::new(FrameOutput::Owned(Vec::new())) };
    /// Numeric results of point, camera and tile matrix queries, read via `xy_ptr`.
    static XY: RefCell<[f64; 6]> = const { RefCell::new([0.0; 6]) };
    static LAST_TILE_MATRIX: RefCell<Option<(String, String, TileMatrixSet)>> = const { RefCell::new(None) };
}

struct Handles<T> {
    last: u32,
    entries: Vec<(u32, T)>,
}

impl<T> Handles<T> {
    const fn new() -> Self {
        Self { last: 0, entries: Vec::new() }
    }

    fn insert(&mut self, value: T) -> u32 {
        let Some(handle) = self.last.checked_add(1) else {
            set_out(b"Handles exhausted".to_vec());
            return 0;
        };
        self.last = handle;
        self.entries.push((handle, value));
        handle
    }

    fn free(&mut self, handle: u32) {
        if let Some(i) = self.entries.iter().position(|(id, _)| *id == handle) {
            self.entries.swap_remove(i);
        }
    }
}

/// Create a glyph cache of about `limit` bytes to share between renderers.
#[unsafe(no_mangle)]
pub extern "C" fn glyph_cache_new(limit: usize) -> u32 {
    GLYPHS.with_borrow_mut(|caches| caches.insert(GlyphCache::new(limit)))
}

fn code_points(bytes: &[u8]) -> Vec<u32> {
    bytes.as_chunks::<4>().0.iter().map(|&chunk| u32::from_le_bytes(chunk)).collect()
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
///
/// # Safety
/// Each pointer must be valid for reads of its length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn glyph_cache_preload(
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
    let url = String::from_utf8_lossy(unsafe { bytes(url_ptr, url_len) });
    let font = String::from_utf8_lossy(unsafe { bytes(font_ptr, font_len) });
    let cps = code_points(unsafe { bytes(cps_ptr, cps_len) });
    GLYPHS.with_borrow(|caches| {
        let cache = caches.entries.iter().find(|(id, _)| *id == handle);
        cache.is_some_and(|(_, c)| c.preload(&url, &font, &cps, unsafe { bytes(data_ptr, data_len) })) as u32
    })
}

/// Release the handle. Renderers that use the cache keep it alive.
#[unsafe(no_mangle)]
pub extern "C" fn glyph_cache_free(handle: u32) {
    GLYPHS.with_borrow_mut(|caches| caches.free(handle));
}

/// Share the glyphs of a cache with a renderer that has not listed its needs yet.
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_glyph_cache(r: *mut Renderer, handle: u32) {
    GLYPHS.with_borrow(|caches| {
        if let Some((_, cache)) = caches.entries.iter().find(|(id, _)| *id == handle) {
            unsafe { &mut *r }.set_glyph_cache(cache);
        }
    });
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
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_sprite_cache(r: *mut Renderer, handle: u32) {
    SPRITES.with_borrow(|caches| {
        if let Some((_, cache)) = caches.entries.iter().find(|(id, _)| *id == handle) {
            unsafe { &mut *r }.set_sprite_cache(cache);
        }
    });
}

/// Release the style handle. Renderers created from it remain valid.
#[unsafe(no_mangle)]
pub extern "C" fn style_free(handle: u32) {
    STYLES.with_borrow_mut(|styles| styles.free(handle));
}

/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_enable_feature_queries(r: *mut Renderer) {
    let r = unsafe { &mut *r };
    r.enable_feature_queries();
    r.defer_feature_hits();
}

/// Detach the index without disturbing the last render's RGBA output.
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_take_feature_index(r: *mut Renderer) -> u32 {
    let Some(index) = unsafe { &mut *r }.take_feature_index() else { return 0 };
    INDEXES.with_borrow_mut(|indexes| indexes.insert((r, index)))
}

#[unsafe(no_mangle)]
pub extern "C" fn feature_index_free(handle: u32) {
    INDEXES.with_borrow_mut(|indexes| indexes.free(handle));
}

/// # Safety
/// `ptr` and `len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feature_index_query(handle: u32, ptr: *const u8, len: usize) -> u32 {
    let request = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    let result = INDEXES.with_borrow_mut(|indexes| {
        let (_, (renderer, index)) = indexes
            .entries
            .iter_mut()
            .find(|(id, _)| *id == handle)
            .ok_or_else(|| ml2drender::Error::Unsupported("feature index expired".into()))?;
        if index.awaits_hits() {
            // `renderer_free` settles them, so the renderer is still alive.
            unsafe { &mut **renderer }.settle_hits();
        }
        index.complete();
        index.query_json(&request)
    });
    let ok = result.is_ok();
    set_out(result.unwrap_or_else(|error| error.to_string()).into_bytes());
    ok as u32
}

fn set_out(bytes: Vec<u8>) {
    OUT.with(|o| *o.borrow_mut() = FrameOutput::Owned(bytes));
}

/// Release `OUT` before allocating new work, unless the caller passed a slice inside `OUT` itself.
fn clear_out_unless_aliased(ptr: *const u8, len: usize) {
    OUT.with(|o| {
        let mut out = o.borrow_mut();
        if len == 0 || out.as_bytes().is_empty() {
            *out = FrameOutput::Owned(Vec::new());
            return;
        }
        let range = out.as_bytes().as_ptr_range();
        let start = ptr as usize;
        let end = start.saturating_add(len);
        if end <= range.start as usize || start >= range.end as usize {
            *out = FrameOutput::Owned(Vec::new());
        }
    });
}

/// Release the shared output buffer once the host has copied its bytes.
#[unsafe(no_mangle)]
pub extern "C" fn clear_out() {
    set_out(Vec::new());
}

unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(ptr, len) } }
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

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `ptr`/`len` must come from `alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    drop(unsafe { Vec::from_raw_parts(ptr, 0, len) });
}

/// Check a session overlay before publishing the composed style.
///
/// # Safety
/// `ptr` and `len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn validate_overlay(ptr: *const u8, len: usize) -> u32 {
    checked(CompiledStyle::validate_overlay(&String::from_utf8_lossy(unsafe { bytes(ptr, len) })))
}

/// Check a session's base style before publishing it.
///
/// # Safety
/// `ptr` and `len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn validate_style(ptr: *const u8, len: usize) -> u32 {
    checked(CompiledStyle::validate(&String::from_utf8_lossy(unsafe { bytes(ptr, len) })))
}

fn checked(result: Result<(), ml2drender::Error>) -> u32 {
    match result {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Return a new instance-local style handle, or zero on error.
///
/// # Safety
/// `ptr` and `len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn style_compile(ptr: *const u8, len: usize) -> u32 {
    clear_out_unless_aliased(ptr, len);
    let json = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    match CompiledStyle::compile(&json) {
        Ok(style) => STYLES.with_borrow_mut(|styles| styles.insert(style)),
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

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
) -> *mut Renderer {
    clear_out();
    let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
    STYLES.with_borrow(|styles| match styles.entries.iter().find(|(id, _)| *id == handle) {
        Some((_, style)) => Box::into_raw(Box::new(Renderer::from_style(style, view))),
        None => {
            set_out(b"No compiled style".to_vec());
            std::ptr::null_mut()
        }
    })
}

/// Returns a renderer handle, or null with the error message in the output buffer.
///
/// # Safety
/// `style_ptr`/`style_len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_new(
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
) -> *mut Renderer {
    let style = String::from_utf8_lossy(unsafe { bytes(style_ptr, style_len) });
    clear_out_unless_aliased(style_ptr, style_len);
    let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
    renderer_result(Renderer::new(&style, view))
}

/// Create the first session core only after checking the original base declaration.
///
/// # Safety
/// `style_ptr` and `style_len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_new_checked(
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
) -> *mut Renderer {
    let style = String::from_utf8_lossy(unsafe { bytes(style_ptr, style_len) });
    clear_out_unless_aliased(style_ptr, style_len);
    let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
    renderer_result(Renderer::new_checked(&style, view))
}

fn renderer_result(result: Result<Renderer, ml2drender::Error>) -> *mut Renderer {
    match result {
        Ok(r) => Box::into_raw(Box::new(r)),
        Err(e) => {
            set_out(e.to_string().into_bytes());
            std::ptr::null_mut()
        }
    }
}

/// Moves the camera of a live renderer, keeping its fetched and decoded resources. `tiled != 0`:
/// the view is a tile of a grid (`View::tiled`).
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_view(
    r: *mut Renderer,
    lng: f64,
    lat: f64,
    zoom: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    margin: u32,
    tiled: u32,
) {
    let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
    unsafe { &mut *r }.set_view(view);
}

/// The map option `maxZoom` (see `Renderer::set_max_zoom`).
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_max_zoom(r: *mut Renderer, max_zoom: f64) {
    unsafe { &mut *r }.set_max_zoom(max_zoom);
}

/// Experimental physical-pixel navigation for the continuous browser view.
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_pixel_pan(
    r: *mut Renderer,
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
) {
    let view = View { center: [lng, lat], zoom, bearing: 0., width, height, pixel_ratio, margin: 0, tiled: false };
    unsafe { &mut *r }.set_pixel_pan(view, [origin_lng, origin_lat], [dx, dy]);
}

/// Share small projection meshes across interleaved requests.
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_reuse_projected_views(r: *mut Renderer, enabled: u32) {
    unsafe { &mut *r }.reuse_projected_views(enabled != 0);
}

/// Renders a box of a projected CRS instead of a Mercator camera (see
/// `Renderer::set_projected_view`). Returns 1, or 0 with an error message in the output buffer.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`; `projjson_ptr`/`projjson_len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_projected_view(
    r: *mut Renderer,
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
    let projjson = String::from_utf8_lossy(unsafe { bytes(projjson_ptr, projjson_len) }).into_owned();
    let bbox = [min_x, min_y, max_x, max_y];
    let view = ProjectedView { projjson, bbox, bearing, width, height, pixel_ratio, margin, tiled: tiled != 0 };
    match unsafe { &mut *r }.set_projected_view(&view) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// See `Renderer::trim_tiles`.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_trim_tiles(r: *mut Renderer, keep_parent: u32) {
    unsafe { &mut *r }.trim_tiles(keep_parent != 0);
}

/// See `Renderer::set_keep_buckets`.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_keep_buckets(r: *mut Renderer, keep: u32) {
    unsafe { &mut *r }.set_keep_buckets(keep != 0);
}

/// Tiles needed or provided from now on are kept for render `ticket` (see
/// `Renderer::set_ticket`); a JS number, an integer below 2^53.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_ticket(r: *mut Renderer, ticket: f64) {
    unsafe { &mut *r }.set_ticket(ticket as u64);
}

/// Supply glyph PBFs by font stack and code points (`renderer_glyph_needs` /
/// `renderer_provide_glyphs`) instead of range URLs through `renderer_needs` / `renderer_provide`.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_external_glyphs(r: *mut Renderer, enabled: u32) {
    unsafe { &mut *r }.set_external_glyphs(enabled != 0);
}

fn write_urls(needs: &[ml2drender::Resource], previews: &[String]) -> usize {
    let urls = needs.iter().map(|n| n.url.as_str()).chain(previews.iter().map(String::as_str));
    set_out(urls.collect::<Vec<_>>().join("\n").into_bytes());
    needs.len()
}

/// Writes the needed URLs, newline-separated, to the output buffer; returns their count.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_needs(r: *mut Renderer) -> usize {
    clear_out();
    write_urls(&unsafe { &*r }.needs(), &[])
}

/// Writes the same URL list and count as `renderer_needs`, followed in
/// the output buffer by preview URLs to keep watching (excluded from the count).
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_progressive_needs(r: *mut Renderer) -> usize {
    clear_out();
    let (needs, previews) = unsafe { &*r }.progressive_needs();
    write_urls(&needs, &previews)
}

/// Prepare the base of a static tile waiting on glyphs.
///
/// # Safety
/// `r` must be a live, exclusively borrowed renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_prepare_base(r: *mut Renderer) -> u32 {
    unsafe { &mut *r }.prepare_base() as u32
}

/// Release only the pixels prepared by the failed or cancelled ticket.
///
/// # Safety
/// `r` must be a live, exclusively borrowed renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_discard_base(r: *mut Renderer, ticket: f64) {
    unsafe { &mut *r }.discard_base(ticket as u64);
}

/// Whether tiles or documents that may add labels are still missing.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_labels_pending(r: *mut Renderer) -> u32 {
    unsafe { &*r }.labels_pending() as u32
}

/// Writes missing glyphs by font stack to the output buffer; returns the font stack count.
/// Format: repeated `(font_len: u32le, font_utf8, cp_count: u32le, codepoints: [u32le])`.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_glyph_needs(r: *mut Renderer) -> usize {
    clear_out();
    write_glyph_needs(&unsafe { &*r }.glyph_needs())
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
///
/// # Safety
/// `r` must be a live handle; pointers must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_provide_glyphs(
    r: *mut Renderer,
    font_ptr: *const u8,
    font_len: usize,
    cps_ptr: *const u8,
    cps_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    found: u32,
) {
    let font = String::from_utf8_lossy(unsafe { bytes(font_ptr, font_len) });
    let cps = code_points(unsafe { bytes(cps_ptr, cps_len) });
    let data = (found != 0).then(|| unsafe { bytes(data_ptr, data_len) });
    unsafe { &mut *r }.provide_glyphs(&font, &cps, data);
}

/// Break labels into lines like GL JS (1) or by UAX #14 (0, the default).
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_gl_js_line_breaks(r: *mut Renderer, enabled: u32) {
    let mode = if enabled != 0 { ml2drender::LineBreaking::GlJs } else { ml2drender::LineBreaking::Unicode };
    unsafe { &mut *r }.set_line_breaking(mode);
}

/// Let the host draw ideographs (`renderer_local_glyph_needs` / `renderer_provide_local_glyphs`).
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_local_ideographs(r: *mut Renderer, enabled: u32) {
    unsafe { &mut *r }.set_local_ideographs(enabled != 0);
}

/// Writes the ideographs to draw to the output buffer, in the format of `renderer_glyph_needs`;
/// returns the font stack count.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_local_glyph_needs(r: *mut Renderer) -> usize {
    clear_out();
    write_glyph_needs(&unsafe { &*r }.local_glyph_needs())
}

/// Provide ideographs of `font` drawn by the host. Format: repeated `(codepoint: u32le, sdf_len: u32le,
/// width, height, left, top, advance: f64le, sdf)`. Returns 0 if the data is malformed.
///
/// # Safety
/// `r` must be a live handle; pointers must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_provide_local_glyphs(
    r: *mut Renderer,
    font_ptr: *const u8,
    font_len: usize,
    data_ptr: *const u8,
    data_len: usize,
) -> u32 {
    let font = String::from_utf8_lossy(unsafe { bytes(font_ptr, font_len) });
    let Some(glyphs) = local_glyphs(unsafe { bytes(data_ptr, data_len) }) else { return 0 };
    unsafe { &mut *r }.provide_local_glyphs(&font, &glyphs);
    1
}

fn local_glyphs(mut data: &[u8]) -> Option<Vec<ml2drender::LocalGlyph<'_>>> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let mut word = || Some(u32::from_le_bytes(data.split_off(..4)?.try_into().ok()?));
        let (codepoint, len) = (word()?, word()? as usize);
        let mut metric = || Some(f64::from_le_bytes(data.split_off(..8)?.try_into().ok()?));
        let (width, height, left, top, advance) = (metric()?, metric()?, metric()?, metric()?, metric()?);
        let sdf = data.split_off(..len)?;
        out.push(ml2drender::LocalGlyph { codepoint, width, height, left, top, advance, sdf });
    }
    Some(out)
}

/// Mark downloaded tiles, images and source documents as out of date, but keep drawing them.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_expire(r: *mut Renderer) {
    unsafe { &mut *r }.expire();
}

/// Like `renderer_needs`, for the expired resources of the current view.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_stale(r: *mut Renderer) -> usize {
    clear_out();
    write_urls(&unsafe { &*r }.stale(), &[])
}

/// `found == 0` means the host could not fetch the URL.
///
/// # Safety
/// `r` must be a live handle; pointers must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_provide(
    r: *mut Renderer,
    url_ptr: *const u8,
    url_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    found: u32,
) {
    let url = String::from_utf8_lossy(unsafe { bytes(url_ptr, url_len) });
    let data = (found != 0).then(|| unsafe { bytes(data_ptr, data_len) });
    unsafe { &mut *r }.provide(&url, data);
}

/// Bitmask of host-decoded pixel demand for `url`: bit 0 = raster tile or image source
/// (`Renderer::wants_pixels`), bit 1 = elevation tile (`Renderer::wants_dem_pixels`, simple
/// lossless `VP8L` WebP only).
///
/// # Safety
/// `r` must be a live handle; `url_ptr` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_wants_pixels(r: *mut Renderer, url_ptr: *const u8, url_len: usize) -> u32 {
    let url = String::from_utf8_lossy(unsafe { bytes(url_ptr, url_len) });
    let r = unsafe { &*r };
    u32::from(r.wants_pixels(&url)) | (u32::from(r.wants_dem_pixels(&url)) << 1)
}

/// Provide a resource with the straight RGBA8 that the host decoded from it.
/// See `Renderer::provide_decoded`.
///
/// # Safety
/// `r` must be a live handle; pointers must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_provide_decoded(
    r: *mut Renderer,
    url_ptr: *const u8,
    url_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    rgba_ptr: *const u8,
    rgba_len: usize,
    width: usize,
    height: usize,
) {
    let url = String::from_utf8_lossy(unsafe { bytes(url_ptr, url_len) });
    let (data, rgba) = unsafe { (bytes(data_ptr, data_len), bytes(rgba_ptr, rgba_len)) };
    unsafe { &mut *r }.provide_decoded(&url, data, width, height, rgba);
}

/// One part of a resource of `total` bytes. See `Renderer::provide_part`.
///
/// # Safety
/// `r` must be a live handle; pointers must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_provide_part(
    r: *mut Renderer,
    url_ptr: *const u8,
    url_len: usize,
    data_ptr: *const u8,
    data_len: usize,
    total: usize,
) {
    let url = String::from_utf8_lossy(unsafe { bytes(url_ptr, url_len) });
    unsafe { &mut *r }.provide_part(&url, unsafe { bytes(data_ptr, data_len) }, total);
}

/// Returns 1 with RGBA in the output buffer, or 0 with an error message. Keeps the tiles of
/// tickets `oldest` and later (see `renderer_set_ticket`).
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_render(r: *mut Renderer, oldest: f64) -> u32 {
    clear_out();
    frame_output(unsafe { &mut *r }.render_output(oldest as u64).map(|rgba| (rgba, false)))
}

/// Render with symbol time measured in fade durations. A non-finite time disables fades.
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_render_frame(r: *mut Renderer, oldest: f64, time: f64) -> u32 {
    clear_out();
    frame_output(unsafe { &mut *r }.render_frame_output(oldest as u64, Some(time)))
}

/// Like renderer_render, returning 2 when another animation frame is needed.
/// `now_ms` is a monotonic timestamp in milliseconds (non-finite disables all fades);
/// `symbol_fade_duration` is in milliseconds (`<= 0` or non-finite disables symbol fades
/// while still allowing raster fades via `raster-fade-duration`).
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_render_frame_ms(
    r: *mut Renderer,
    oldest: f64,
    now_ms: f64,
    symbol_fade_duration: f64,
) -> u32 {
    clear_out();
    frame_output(unsafe { &mut *r }.render_frame_ms_output(oldest as u64, Some(now_ms), symbol_fade_duration))
}

/// Like renderer_render_frame_ms, with a host poll between phases and layers.
/// Status 3 means the host cancelled the draw and there is no output.
///
/// # Safety
/// `r` must be live. The import must not reenter Wasm or throw.
#[cfg(all(feature = "interruptible", target_arch = "wasm32"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_render_interruptible(
    r: *mut Renderer,
    oldest: f64,
    now_ms: f64,
    symbol_fade_duration: f64,
) -> u32 {
    #[link(wasm_import_module = "ml2drender")]
    unsafe extern "C" {
        fn interrupted() -> u32;
    }
    clear_out();
    let poll = || unsafe { interrupted() != 0 };
    match unsafe { &mut *r }.render_frame_ms_until(oldest as u64, Some(now_ms), symbol_fade_duration, Some(&poll)) {
        Ok(Some(frame)) => frame_output(Ok(frame)),
        Ok(None) => 3,
        Err(e) => frame_output(Err(e)),
    }
}

fn frame_output(result: Result<(FrameOutput, bool), ml2drender::Error>) -> u32 {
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
///
/// # Safety
/// `r` must be a live handle; `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_export_source(r: *mut Renderer, ptr: *const u8, len: usize) -> u32 {
    let source = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    match unsafe { &mut *r }.set_export_source(Some(&*source).filter(|s| !s.is_empty())) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// See `Renderer::set_global_state_json`; empty input restores style defaults. Returns 1, or 0
/// with an error message in the output buffer.
///
/// # Safety
/// `r` must be a live handle; `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_global_state(r: *mut Renderer, ptr: *const u8, len: usize) -> u32 {
    let json = (len != 0).then(|| String::from_utf8_lossy(unsafe { bytes(ptr, len) }));
    match unsafe { &mut *r }.set_global_state_json(json.as_deref()) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// See `Renderer::set_feature_states_json`; empty input clears feature states. Returns 1, or 0
/// with an error message in the output buffer.
///
/// # Safety
/// `r` must be a live handle; `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_feature_states(r: *mut Renderer, ptr: *const u8, len: usize) -> u32 {
    let json = (len != 0).then(|| String::from_utf8_lossy(unsafe { bytes(ptr, len) }));
    match unsafe { &mut *r }.set_feature_states_json(json.as_deref()) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Returns the new feature state revision, zero for a stale base or -1 for invalid input.
///
/// # Safety
/// `r` must be a live handle and `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_sync_feature_states(r: *mut Renderer, base: u32, ptr: *const u8, len: usize) -> i32 {
    let json = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    match unsafe { &mut *r }.sync_feature_states_json(base, &json) {
        Ok(revision) => revision as i32,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            -1
        }
    }
}

/// Replaces the style of a live renderer while keeping compatible fetched resources.
/// Returns 1, or 0 with an error message in the output buffer.
///
/// # Safety
/// `r` must be a live handle; `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_set_style(r: *mut Renderer, ptr: *const u8, len: usize) -> u32 {
    let json = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    clear_out_unless_aliased(ptr, len);
    match unsafe { &mut *r }.set_style(&json) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Apply runtime image updates (see `Renderer::sync_images_json`).
/// Returns the new revision, zero on a stale base or -1 on error.
///
/// # Safety
/// `r` must be a live renderer. Both pointer and length pairs must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_sync_images(
    r: *mut Renderer,
    base: u32,
    ptr: *const u8,
    len: usize,
    data_ptr: *const u8,
    data_len: usize,
) -> i32 {
    let json = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    let data = unsafe { bytes(data_ptr, data_len) };
    match unsafe { &mut *r }.sync_images_json(base, &json, data) {
        Ok(revision) => revision as i32,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            -1
        }
    }
}

/// Applies a JSON array of layer edits atomically (see `Renderer::apply_layer_edits_json`).
/// Returns 1, or 0 with an error message in the output buffer.
///
/// # Safety
/// `r` must be a live handle; `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_apply_layer_edits(r: *mut Renderer, ptr: *const u8, len: usize) -> u32 {
    let json = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    clear_out_unless_aliased(ptr, len);
    match unsafe { &mut *r }.apply_layer_edits_json(&json) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Registers `width` x `height` straight-alpha RGBA pixels as an image, with the JSON options of a sprite
/// index entry (see `Renderer::add_image_rgba`). Returns 1, or 0 with an error message in the output buffer.
///
/// # Safety
/// `r` must be a live handle; pointers must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_add_image(
    r: *mut Renderer,
    name_ptr: *const u8,
    name_len: usize,
    rgba_ptr: *const u8,
    rgba_len: usize,
    width: u32,
    height: u32,
    options_ptr: *const u8,
    options_len: usize,
) -> u32 {
    let name = String::from_utf8_lossy(unsafe { bytes(name_ptr, name_len) });
    let options = String::from_utf8_lossy(unsafe { bytes(options_ptr, options_len) });
    let rgba = unsafe { bytes(rgba_ptr, rgba_len) };
    match unsafe { &mut *r }.add_image_rgba(&name, rgba, [width as usize, height as usize], &options) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Removes an image registered with `renderer_add_image`. Returns 1, or 0 with an error message in the
/// output buffer.
///
/// # Safety
/// `r` must be a live handle; `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_remove_image(r: *mut Renderer, ptr: *const u8, len: usize) -> u32 {
    let name = String::from_utf8_lossy(unsafe { bytes(ptr, len) });
    match unsafe { &mut *r }.remove_image(&name) {
        Ok(()) => 1,
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Returns 1 with the export source's tile in the output buffer (see `Renderer::export_tile`), or 0
/// with an error message.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_export_tile(r: *mut Renderer, oldest: f64) -> u32 {
    clear_out();
    match unsafe { &mut *r }.export_tile(oldest as u64) {
        Ok(tile) => {
            set_out(tile);
            1
        }
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Encodes RGBA8 pixels; returns 1 with PNG in the output buffer, or 0 with an error message.
///
/// # Safety
/// `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn encode_png(ptr: *const u8, len: usize, width: u32, height: u32) -> u32 {
    clear_out_unless_aliased(ptr, len);
    match ml2drender::encode_png(unsafe { bytes(ptr, len) }, width, height) {
        Ok(png) => {
            set_out(png);
            1
        }
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Encodes RGBA8 pixels; returns 1 with lossless WebP in the output buffer, or 0 with an error message.
///
/// # Safety
/// `ptr`/`len` must describe readable memory.
#[cfg(feature = "extra-encoders")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn encode_webp(ptr: *const u8, len: usize, width: u32, height: u32) -> u32 {
    clear_out_unless_aliased(ptr, len);
    match ml2drender::encode_webp(unsafe { bytes(ptr, len) }, width, height) {
        Ok(webp) => {
            set_out(webp);
            1
        }
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Encodes RGBA8 pixels; returns 1 with a JPEG (flattened over black) in the output buffer, or 0 with an error message.
///
/// # Safety
/// `ptr`/`len` must describe readable memory.
#[cfg(feature = "extra-encoders")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn encode_jpeg(ptr: *const u8, len: usize, width: u32, height: u32, quality: u32) -> u32 {
    clear_out_unless_aliased(ptr, len);
    match ml2drender::encode_jpeg(unsafe { bytes(ptr, len) }, width, height, quality.min(100) as u8) {
        Ok(jpeg) => {
            set_out(jpeg);
            1
        }
        Err(e) => {
            set_out(e.to_string().into_bytes());
            0
        }
    }
}

/// Pointer to `r`'s settled straight-RGBA pixels when clean and matching `width`×`height`,
/// or null otherwise. Valid only while no mutating call runs on `r`.
///
/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_retained_rgba(r: *const Renderer, width: u32, height: u32) -> *const u8 {
    match unsafe { &*r }.retained_rgba() {
        Some((bytes, w, h)) if w == width && h == height => bytes.as_ptr(),
        _ => std::ptr::null(),
    }
}

/// Returns a projection handle for a PROJJSON CRS, or null with the error message in
/// the output buffer.
///
/// # Safety
/// `ptr`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn projection_new(ptr: *const u8, len: usize) -> *mut Projection {
    match Projection::parse(&String::from_utf8_lossy(unsafe { bytes(ptr, len) })) {
        Ok(p) => Box::into_raw(Box::new(p)),
        Err(e) => {
            set_out(e.to_string().into_bytes());
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn xy_ptr() -> *const f64 {
    XY.with(|xy| xy.as_ptr() as *const f64)
}

// Copy out the camera immediately on the host, before the next use of xy_ptr.
fn set_camera(view: Option<ml2drender::MercatorCamera>) -> u32 {
    let Some(v) = view else { return 0 };
    XY.with_borrow_mut(|xy| {
        *xy = [v.lng, v.y, v.zoom, v.width.into(), v.height.into(), 0.0];
    });
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn tile_camera(z: u32, x: u32, y: u32, size: u32) -> u32 {
    set_camera(ml2drender::MercatorCamera::checked_tile(z, x, y, size))
}

#[unsafe(no_mangle)]
pub extern "C" fn fit_lng_lat(west: f64, south: f64, east: f64, north: f64, size: u32) -> u32 {
    set_camera(ml2drender::MercatorCamera::fit_lng_lat([west, south, east, north], size))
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
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_take_failures(r: *mut Renderer) -> u32 {
    let Some(json) = unsafe { &mut *r }.take_failures_json() else { return 0 };
    let len = json.len() as u32;
    set_out(json.into_bytes());
    len
}

/// Current source attributions as JSON in the output buffer. Returns the byte length (0 when empty,
/// leaving the output buffer untouched).
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_attributions(r: *const Renderer) -> u32 {
    let json = unsafe { &*r }.attributions_json();
    if json == "[]" {
        return 0;
    }
    let len = json.len() as u32;
    set_out(json.into_bytes());
    len
}

/// The two values resolved by the renderer for the submitted view, at
/// `xy_ptr`: clamped zoom and globe weight (0 for Mercator, -1 for identity).
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_screen_camera(r: *const Renderer) -> u32 {
    let Some(camera) = (unsafe { &*r }).screen_camera() else { return 0 };
    let weight = match camera.projection {
        ScreenProjection::Identity => -1.0,
        ScreenProjection::Mercator => 0.0,
        ScreenProjection::Globe(weight) => weight,
    };
    set_xy([camera.view.zoom, weight])
}

/// Effective center in degrees at `xy_ptr`, including any accepted pixel pan.
///
/// # Safety
/// `r` must be a live renderer handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_screen_center(r: *const Renderer) -> u32 {
    let Some(camera) = (unsafe { &*r }).screen_camera() else { return 0 };
    set_xy(camera.view.center)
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
    let camera = ScreenCamera { view, projection };
    let point = if inverse != 0 { camera.unproject([x, y]) } else { camera.project([x, y]) };
    set_xy(point.unwrap_or([f64::NAN; 2]))
}

/// Degrees → CRS units at `xy_ptr`; returns 0 where the CRS has no point (e.g. the far side of a
/// geostationary view).
///
/// # Safety
/// `p` must be a live handle from `projection_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn projection_forward(p: *const Projection, lng: f64, lat: f64) -> u32 {
    set_xy(unsafe { &*p }.forward(lng, lat))
}

/// CRS units → degrees `[lng, lat]` at `xy_ptr`; returns 0 where the inverse has no point.
///
/// # Safety
/// `p` must be a live handle from `projection_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn projection_inverse(p: *const Projection, x: f64, y: f64) -> u32 {
    set_xy(unsafe { &*p }.inverse([x, y]).unwrap_or([f64::NAN, f64::NAN]))
}

/// Tile `z/x/y` of the grid `grid` (JSON, see `TileMatrixSet::parse`) of the CRS `projjson` at `xy_ptr`:
/// its box (min x, min y, max x, max y), its height over its width, and the grid's CRS units per CSS pixel
/// of a camera at zoom 0. Returns 0 with the error message in the output buffer for a grid it does not
/// read or a tile not of it.
///
/// # Safety
/// `projjson`/`projjson_len` and `grid`/`grid_len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tile_matrix(
    projjson: *const u8,
    projjson_len: usize,
    grid: *const u8,
    grid_len: usize,
    z: u32,
    x: u32,
    y: u32,
) -> u32 {
    let projjson = String::from_utf8_lossy(unsafe { bytes(projjson, projjson_len) });
    let grid = String::from_utf8_lossy(unsafe { bytes(grid, grid_len) });
    let tile = LAST_TILE_MATRIX.with_borrow_mut(|last| {
        if last.as_ref().is_none_or(|(p, g, _)| p != projjson.as_ref() || g != grid.as_ref()) {
            let parsed = TileMatrixSet::parse(&grid, &projjson)?;
            *last = Some((projjson.into_owned(), grid.into_owned(), parsed));
        }
        let g = &last.as_ref().unwrap().2;
        Ok::<_, ml2drender::Error>((g.tile(z, x, y)?, g.unit_at_zoom0()))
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
}

/// # Safety
/// `p` must be a live handle from `projection_new`; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn projection_free(p: *mut Projection) {
    drop(unsafe { Box::from_raw(p) });
}

/// # Safety
/// `r` must be a live handle from `renderer_new` or `renderer_from_style`; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_free(r: *mut Renderer) {
    // The host has copied the last result. Release it before the next renderer allocates its style.
    set_out(Vec::new());
    unsafe { renderer_free_keep_output(r) };
}

/// Release a disposable renderer before encoding the pixels owned by OUT.
///
/// # Safety
/// Same as `renderer_free`. The host must consume or clear OUT afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn renderer_free_keep_output(r: *mut Renderer) {
    let mut renderer = unsafe { Box::from_raw(r) };
    // An index may outlive the renderer, so finish its hits first.
    renderer.settle_hits();
    drop(renderer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_matrix_cache_reuses_and_switches_grids() {
        let proj = r#"{"type":"GeographicCRS","name":"WGS 84","datum":{"type":"GeodeticReferenceFrame","name":"WGS 84","ellipsoid":{"name":"WGS 84","semi_major_axis":6378137,"inverse_flattening":298.257223563}},"coordinate_system":{"subtype":"ellipsoidal","axis":[{"name":"Longitude","abbreviation":"lon","direction":"east","unit":"degree"},{"name":"Latitude","abbreviation":"lat","direction":"north","unit":"degree"}]}}"#;
        let grid_a = r#"{"origin":[-180,90],"extentAtZoom0":360}"#;
        let grid_b = r#"{"origin":[-90,45],"extentAtZoom0":180}"#;
        let bad = b"{}";

        assert_eq!(unsafe { tile_matrix(proj.as_ptr(), proj.len(), grid_a.as_ptr(), grid_a.len(), 1, 0, 0) }, 1);
        assert_eq!(XY.with(|xy| xy.borrow()[..4].to_vec()), vec![-180.0, -90.0, 0.0, 90.0]);
        assert_eq!(unsafe { tile_matrix(proj.as_ptr(), proj.len(), grid_a.as_ptr(), grid_a.len(), 1, 1, 0) }, 1);
        assert_eq!(XY.with(|xy| xy.borrow()[..4].to_vec()), vec![0.0, -90.0, 180.0, 90.0]);
        assert_eq!(unsafe { tile_matrix(proj.as_ptr(), proj.len(), bad.as_ptr(), bad.len(), 0, 0, 0) }, 0);
        assert_eq!(unsafe { tile_matrix(proj.as_ptr(), proj.len(), grid_b.as_ptr(), grid_b.len(), 0, 0, 0) }, 1);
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
        // SAFETY: r is live throughout and out_ptr is read only while OUT owns it.
        unsafe {
            assert_eq!(renderer_render(&mut r, 0.0), 1);
            OUT.with_borrow(|out| {
                let FrameOutput::Retained(pixels, None) = out else { panic!("expected a retained frame") };
                assert_eq!(std::rc::Rc::strong_count(pixels), 2);
            });
            let ptr = out_ptr();
            let before = bytes(ptr, out_len()).to_vec();
            // A pan scrolls the retained image immediately, before another render.
            r.set_view(view(8.0));
            assert_eq!(out_ptr(), ptr);
            assert_eq!(bytes(ptr, out_len()), before);
            assert_eq!(encode_png(ptr, out_len(), 64, 64), 1);
            assert_eq!(bytes(out_ptr(), out_len()), ml2drender::encode_png(&before, 64, 64).unwrap());

            assert_eq!(renderer_render_frame(&mut r, 0.0, f64::NAN), 1);
            let moved = bytes(out_ptr(), out_len()).to_vec();
            assert_ne!(moved, before);
            assert_eq!(moved, Renderer::new(style, view(8.0)).unwrap().render().unwrap());
            let reused = out_ptr();
            clear_out();
            assert_eq!(renderer_render_frame_ms(&mut r, 0.0, f64::NAN, 0.0), 1);
            assert_eq!(out_ptr(), reused);
            assert_eq!(bytes(out_ptr(), out_len()), moved);
            renderer_free_keep_output(Box::into_raw(Box::new(r)));
            assert_eq!(encode_png(reused, out_len(), 64, 64), 1);
            assert_eq!(bytes(out_ptr(), out_len()), ml2drender::encode_png(&moved, 64, 64).unwrap());
            clear_out();
        }
    }
}
