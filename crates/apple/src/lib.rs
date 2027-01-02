//! C-ABI of the `ml2drender` renderer for Apple platforms (a static library in an XCFramework,
//! see `scripts/build-apple.sh`; the header is `include/ml2drender.h`). The same sans-IO API as
//! `crates/napi` and `crates/python`'s `_native`; the Swift package (`swift/`, a port of the
//! JavaScript packages' `api.ts`) checks view arguments and drives it.
//!
//! A renderer is used from one thread at a time. Byte results are owned `Ml2dBytes` the caller
//! frees with `ml2d_bytes_free`; a null `ptr` (or a false return) is an error, whose message
//! `ml2d_last_error` returns. Panics are caught and reported as errors (an app must not abort on
//! one bad tile); a renderer that reported one may be inconsistent and should be freed.

use ml2d_render::{
    CompiledStyle, IsolatedRenderer, Projection, View, reproject::ProjectedView, reproject::TileMatrixSet,
};
use std::{
    borrow::Cow,
    cell::RefCell,
    ffi::{CString, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
};

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
    static LAST_TILE_MATRIX: RefCell<Option<(String, String, TileMatrixSet)>> = const { RefCell::new(None) };
    static LAST_PROJECTION: RefCell<Option<(String, Projection)>> = const { RefCell::new(None) };
}

#[repr(C)]
pub struct Ml2dBytes {
    pub ptr: *mut u8,
    pub len: usize,
}

fn set_error(message: String) {
    let message = CString::new(message.replace('\0', " ")).unwrap_or_default();
    LAST_ERROR.with(|e| *e.borrow_mut() = message);
}

/// Runs `f`, turning a panic into an error.
fn guard<T>(f: impl FnOnce() -> Result<T, ml2d_render::Error>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(panic) => {
            let message = panic.downcast_ref::<&str>().copied().or(panic.downcast_ref::<String>().map(|s| s.as_str()));
            Err(format!("panic: {}", message.unwrap_or("?")))
        }
    }
}

fn bytes_result(f: impl FnOnce() -> Result<Vec<u8>, ml2d_render::Error>) -> Ml2dBytes {
    match guard(f) {
        Ok(bytes) => {
            let len = bytes.len();
            Ml2dBytes { ptr: Box::into_raw(bytes.into_boxed_slice()) as *mut u8, len }
        }
        Err(e) => {
            set_error(e);
            Ml2dBytes { ptr: std::ptr::null_mut(), len: 0 }
        }
    }
}

fn bool_result(f: impl FnOnce() -> Result<(), ml2d_render::Error>) -> bool {
    guard(f).map_err(set_error).is_ok()
}

unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(ptr, len) } }
}

// Swift supplies UTF-8. Borrow it for this call, preserving lossy decoding for other C callers.
// The input must remain readable and immutable for 'a.
unsafe fn text<'a>(ptr: *const u8, len: usize) -> Cow<'a, str> {
    String::from_utf8_lossy(unsafe { bytes(ptr, len) })
}

/// The message of the last error on this thread; valid until the next error on it.
#[unsafe(no_mangle)]
pub extern "C" fn ml2d_last_error() -> *const c_char {
    LAST_ERROR.with(|e| e.borrow().as_ptr())
}

/// # Safety
/// `b` must come from this library and not be freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_bytes_free(b: Ml2dBytes) {
    if !b.ptr.is_null() {
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(b.ptr, b.len)) });
    }
}

/// Offline PROJJSON for one EPSG code.
#[unsafe(no_mangle)]
pub extern "C" fn ml2d_epsg(code: u32) -> Ml2dBytes {
    bytes_result(|| {
        ml2d_epsg::epsg(code)
            .map(String::into_bytes)
            .ok_or_else(|| ml2d_render::Error::Unsupported(format!("EPSG:{code} is not in the offline catalog")))
    })
}

#[repr(C)]
pub struct Ml2dEpsgCodes {
    pub ptr: *const u32,
    pub len: usize,
}

/// The sorted code list is borrowed for the lifetime of the library.
#[unsafe(no_mangle)]
pub extern "C" fn ml2d_epsg_codes() -> Ml2dEpsgCodes {
    let codes = ml2d_epsg::EPSG_CODES;
    Ml2dEpsgCodes { ptr: codes.as_ptr(), len: codes.len() }
}

/// A parsed and compiled style (JSON text), immutable and safe to share across threads, or null on error.
///
/// # Safety
/// `style`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_style_compile(style: *const u8, len: usize) -> *mut CompiledStyle {
    let style = unsafe { text(style, len) };
    match guard(|| CompiledStyle::compile_fixed(&style)) {
        Ok(compiled) => Box::into_raw(Box::new(compiled)),
        Err(e) => {
            set_error(e);
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `s` must be a live compiled style (or null); it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_style_free(s: *mut CompiledStyle) {
    if !s.is_null() {
        drop(unsafe { Box::from_raw(s) });
    }
}

/// A renderer of the style (JSON text), or null on error. Set a view before `needs`.
///
/// # Safety
/// `style`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_new(style: *const u8, len: usize) -> *mut IsolatedRenderer {
    let style = unsafe { text(style, len) };
    match guard(|| IsolatedRenderer::new_fixed(&style)) {
        Ok(r) => Box::into_raw(Box::new(r)),
        Err(e) => {
            set_error(e);
            std::ptr::null_mut()
        }
    }
}

/// A renderer initialized from a shared compiled style, or null on error. The renderer may outlive `s`.
///
/// # Safety
/// `s` must be a live compiled style; concurrent shared reads are safe.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_from_style(s: *const CompiledStyle) -> *mut IsolatedRenderer {
    match guard(|| Ok(IsolatedRenderer::from_style(unsafe { &*s }))) {
        Ok(r) => Box::into_raw(Box::new(r)),
        Err(e) => {
            set_error(e);
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// `r` must be a live renderer; it is invalid afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_free(r: *mut IsolatedRenderer) {
    drop(unsafe { Box::from_raw(r) });
}

/// Set the camera tilt before resolving the resources of a view.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_pitch(r: *mut IsolatedRenderer, pitch: f64) -> bool {
    unsafe { &mut *r }.set_pitch(pitch)
}

/// A Web Mercator camera (`ml2d_render::View`), keeping the resources the renderer has; `tiled`
/// for a tile of the grid.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_view(
    r: *mut IsolatedRenderer,
    lng: f64,
    lat: f64,
    zoom: f64,
    bearing: f64,
    width: u32,
    height: u32,
    pixel_ratio: f64,
    margin: u32,
    tiled: bool,
) {
    let view = View { center: [lng, lat], zoom, bearing, width, height, pixel_ratio, margin, tiled };
    unsafe { &mut *r }.set_view(view);
}

/// A box of the CRS `projjson` (PROJJSON text) turned around its center by `bearing`
/// (`ml2d_render::reproject::ProjectedView`). Returns false on error.
///
/// # Safety
/// `r` must be a live renderer; `projjson`/`projjson_len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_projected_view(
    r: *mut IsolatedRenderer,
    projjson: *const u8,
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
    tiled: bool,
) -> bool {
    let projjson = unsafe { text(projjson, projjson_len) }.into_owned();
    let bbox = [min_x, min_y, max_x, max_y];
    let view = ProjectedView { projjson, bbox, bearing, width, height, pixel_ratio, margin, tiled };
    let r = unsafe { &mut *r };
    bool_result(|| r.set_projected_view(&view))
}

/// The source `ml2d_renderer_export_tile` returns (`Renderer::set_export_source`); empty for none.
/// Returns false on error.
///
/// # Safety
/// `r` must be a live renderer; `source`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_export_source(
    r: *mut IsolatedRenderer,
    source: *const u8,
    len: usize,
) -> bool {
    let source = unsafe { text(source, len) };
    let r = unsafe { &mut *r };
    bool_result(|| r.set_export_source(Some(&*source).filter(|s| !s.is_empty())))
}

/// See `Renderer::set_keep_buckets`.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_keep_buckets(r: *mut IsolatedRenderer, keep: bool) {
    unsafe { &mut *r }.set_keep_buckets(keep);
}

/// Break labels into lines like GL JS instead of by UAX #14.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_gl_js_line_breaks(r: *mut IsolatedRenderer, enabled: bool) {
    let mode = if enabled { ml2d_render::LineBreaking::GlJs } else { ml2d_render::LineBreaking::Unicode };
    unsafe { &mut *r }.set_line_breaking(mode);
}

/// See `Renderer::trim_tiles`.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_trim_tiles(r: *mut IsolatedRenderer, keep_parent: bool) {
    unsafe { &mut *r }.trim_tiles(keep_parent);
}

/// For overlapping renders (see `Renderer::set_ticket`): tiles needed or provided from now on are
/// kept for render `ticket`.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_ticket(r: *mut IsolatedRenderer, ticket: u64) {
    unsafe { &mut *r }.set_ticket(ticket);
}

/// The render of `ticket` is over: tiles only it needed may go (see `Renderer::end_ticket`).
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_end_ticket(r: *mut IsolatedRenderer, ticket: u64) {
    unsafe { &mut *r }.end_ticket(ticket);
}

/// Current source attributions as JSON.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_attributions(r: *const IsolatedRenderer) -> Ml2dBytes {
    bytes_result(|| Ok(unsafe { &*r }.attributions_json().into_bytes()))
}

/// The URLs still needed, newline-separated; empty when the renderer is ready.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_needs(r: *mut IsolatedRenderer) -> Ml2dBytes {
    let r = unsafe { &mut *r };
    bytes_result(|| Ok(r.needs().iter().map(|n| n.url.as_str()).collect::<Vec<_>>().join("\n").into_bytes()))
}

/// The bytes of a URL `needs` returned; `found == false` for a missing resource (like HTTP 404).
///
/// # Safety
/// `r` must be a live renderer; pointers must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_provide(
    r: *mut IsolatedRenderer,
    url: *const u8,
    url_len: usize,
    data: *const u8,
    data_len: usize,
    found: bool,
) {
    let r = unsafe { &mut *r };
    let url = unsafe { text(url, url_len) };
    let data = found.then(|| unsafe { bytes(data, data_len) });
    // A panic here surfaces again from `render`; nothing to report it to.
    let _ = catch_unwind(AssertUnwindSafe(|| r.provide(&url, data)));
}

/// Provided resources that could not be read since the last call, as a JSON array of objects with
/// `url`, `kind` and `message`; empty when there are none.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_take_failures(r: *mut IsolatedRenderer) -> Ml2dBytes {
    let r = unsafe { &mut *r };
    bytes_result(|| Ok(r.take_failures_json().unwrap_or_default().into_bytes()))
}

/// RGBA8 pixels (straight alpha), row by row, keeping the tiles of renders with tickets from
/// `oldest` on (0: none). Call when `needs` is empty.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_render(r: *mut IsolatedRenderer, oldest: u64) -> Ml2dBytes {
    let r = unsafe { &mut *r };
    bytes_result(|| r.render_retaining(oldest))
}

/// The export source's tile (`Renderer::export_tile`), keeping the tiles of renders with tickets
/// from `oldest` on. Call when `needs` is empty.
///
/// # Safety
/// `r` must be a live renderer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_export_tile(r: *mut IsolatedRenderer, oldest: u64) -> Ml2dBytes {
    let r = unsafe { &mut *r };
    bytes_result(|| r.export_tile(oldest))
}

/// Static camera with longitude in degrees and normalized Mercator y. Zero width marks an invalid input.
#[repr(C)]
#[derive(Default)]
pub struct Ml2dCamera {
    lng: f64,
    y: f64,
    zoom: f64,
    width: u32,
    height: u32,
}

fn camera(v: ml2d_render::MercatorCamera) -> Ml2dCamera {
    Ml2dCamera { lng: v.lng, y: v.y, zoom: v.zoom, width: v.width, height: v.height }
}

#[unsafe(no_mangle)]
pub extern "C" fn ml2d_tile_camera(z: u32, x: u32, y: u32, size: u32) -> Ml2dCamera {
    ml2d_render::MercatorCamera::checked_tile(z, x, y, size).map(camera).unwrap_or_default()
}

#[unsafe(no_mangle)]
pub extern "C" fn ml2d_fit_lng_lat(west: f64, south: f64, east: f64, north: f64, size: u32) -> Ml2dCamera {
    ml2d_render::MercatorCamera::fit_lng_lat([west, south, east, north], size).map(camera).unwrap_or_default()
}

/// # Safety
/// `out` must hold two uint32 values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_fit_size(dx: f64, dy: f64, size: u32, out: *mut u32) {
    unsafe { out.cast::<[u32; 2]>().write(ProjectedView::fit_size(dx, dy, size)) };
}

/// # Safety
/// `out` must hold four doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_camera_bbox(
    x: f64,
    y: f64,
    zoom: f64,
    unit: f64,
    width: u32,
    height: u32,
    out: *mut f64,
) {
    unsafe { out.cast::<[f64; 4]>().write(ProjectedView::camera_bbox([x, y], zoom, unit, width, height)) };
}

/// Tile `z/x/y` of the grid `grid` (JSON text, see `TileMatrixSet::parse`) of the CRS `projjson`
/// (PROJJSON text) into `out`: its box (min x, min y, max x, max y), its height over its width,
/// and the grid's CRS units per CSS pixel of a camera at zoom 0. Returns false on error.
///
/// # Safety
/// Pointers must describe readable memory; `out` must hold 6 doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_tile_matrix(
    projjson: *const u8,
    projjson_len: usize,
    grid: *const u8,
    grid_len: usize,
    z: u32,
    x: u32,
    y: u32,
    out: *mut f64,
) -> bool {
    let (projjson, grid) = unsafe { (text(projjson, projjson_len), text(grid, grid_len)) };
    bool_result(|| {
        LAST_TILE_MATRIX.with_borrow_mut(|last| {
            if last.as_ref().is_none_or(|(p, g, _)| p != projjson.as_ref() || g != grid.as_ref()) {
                let parsed = TileMatrixSet::parse(&grid, &projjson)?;
                *last = Some((projjson.into_owned(), grid.into_owned(), parsed));
            }
            let parsed = &last.as_ref().unwrap().2;
            let (b, aspect) = parsed.tile(z, x, y)?;
            let out = unsafe { std::slice::from_raw_parts_mut(out, 6) };
            out.copy_from_slice(&[b[0], b[1], b[2], b[3], aspect, parsed.unit_at_zoom0()]);
            Ok(())
        })
    })
}

/// (lng, lat) in degrees in the CRS `projjson` (PROJJSON text) into `out`; NaN where the CRS has
/// no point. Returns false for a CRS the core does not support.
///
/// # Safety
/// `projjson`/`len` must describe readable memory; `out` must hold 2 doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_project(projjson: *const u8, len: usize, lng: f64, lat: f64, out: *mut f64) -> bool {
    let def = unsafe { text(projjson, len) };
    bool_result(|| {
        let point = convert(def, |p| p.forward(lng, lat))?;
        unsafe { out.cast::<[f64; 2]>().write(point) };
        Ok(())
    })
}

/// CRS coordinates to degrees. Undefined inverses return a pair of NaNs.
///
/// # Safety
/// `projjson`/`len` must describe readable memory and `out` must hold two doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_unproject(projjson: *const u8, len: usize, x: f64, y: f64, out: *mut f64) -> bool {
    let def = unsafe { text(projjson, len) };
    bool_result(|| {
        let point = convert(def, |p| p.inverse([x, y]).unwrap_or([f64::NAN; 2]))?;
        unsafe { out.cast::<[f64; 2]>().write(point) };
        Ok(())
    })
}

fn convert(def: Cow<'_, str>, f: impl FnOnce(&Projection) -> [f64; 2]) -> Result<[f64; 2], ml2d_render::Error> {
    LAST_PROJECTION.with_borrow_mut(|last| {
        if last.as_ref().is_none_or(|(key, _)| key != def.as_ref()) {
            let projection = Projection::parse(&def)?;
            *last = Some((def.into_owned(), projection));
        }
        Ok(f(&last.as_ref().unwrap().1))
    })
}

/// Replace one draw's global and feature state. Empty inputs restore defaults.
///
/// # Safety
/// `r` must be exclusively borrowed for this call. Both inputs must be readable for their lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_renderer_set_state(
    r: *mut IsolatedRenderer,
    global: *const u8,
    global_len: usize,
    features: *const u8,
    features_len: usize,
) -> bool {
    bool_result(|| {
        let renderer = unsafe { &mut *r };
        let global = (global_len > 0).then(|| unsafe { text(global, global_len) });
        let features = (features_len > 0).then(|| unsafe { text(features, features_len) });
        renderer.set_global_state_json(global.as_deref())?;
        renderer.set_feature_states_json(features.as_deref())
    })
}

/// Lossless PNG of RGBA8 pixels.
///
/// # Safety
/// `rgba`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_encode_png(rgba: *const u8, len: usize, width: u32, height: u32) -> Ml2dBytes {
    let rgba = unsafe { bytes(rgba, len) };
    bytes_result(|| ml2d_render::encode_png(rgba, width, height))
}

/// Lossless WebP of RGBA8 pixels.
///
/// # Safety
/// `rgba`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_encode_webp(rgba: *const u8, len: usize, width: u32, height: u32) -> Ml2dBytes {
    let rgba = unsafe { bytes(rgba, len) };
    bytes_result(|| ml2d_render::encode_webp(rgba, width, height))
}

/// Lossy WebP of RGBA8 pixels at `quality` (0–100), preserving alpha.
///
/// # Safety
/// `rgba`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_encode_webp_lossy(
    rgba: *const u8,
    len: usize,
    width: u32,
    height: u32,
    quality: u8,
) -> Ml2dBytes {
    let rgba = unsafe { bytes(rgba, len) };
    bytes_result(|| ml2d_render::encode_webp_lossy(rgba, width, height, quality))
}

/// JPEG of RGBA8 pixels at `quality` (1–100), flattened over black.
///
/// # Safety
/// `rgba`/`len` must describe readable memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ml2d_encode_jpeg(
    rgba: *const u8,
    len: usize,
    width: u32,
    height: u32,
    quality: u8,
) -> Ml2dBytes {
    let rgba = unsafe { bytes(rgba, len) };
    bytes_result(|| ml2d_render::encode_jpeg(rgba, width, height, quality))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_renderer_round_trips_through_c_abi() {
        fn assert_send<T: Send>() {}
        assert_send::<IsolatedRenderer>();

        let style = br##"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#102030"}}]}"##;
        let r = unsafe { ml2d_renderer_new(style.as_ptr(), style.len()) };
        assert!(!r.is_null());

        unsafe { ml2d_renderer_set_view(r, 0.0, 0.0, 0.0, 0.0, 4, 4, 1.0, 0, false) };
        let needs = unsafe { ml2d_renderer_needs(r) };
        assert_eq!(needs.len, 0);
        unsafe { ml2d_bytes_free(needs) };

        let attrs = unsafe { ml2d_renderer_attributions(r) };
        assert_eq!(unsafe { bytes(attrs.ptr, attrs.len) }, b"[]");
        unsafe { ml2d_bytes_free(attrs) };

        let rgba = unsafe { ml2d_renderer_render(r, 0) };
        assert!(!rgba.ptr.is_null());
        let px = unsafe { bytes(rgba.ptr, rgba.len) };
        assert_eq!(px.len(), 4 * 4 * 4);
        assert_eq!(&px[..4], &[0x10, 0x20, 0x30, 0xff]);
        unsafe {
            ml2d_bytes_free(rgba);
            ml2d_renderer_free(r);
        }
    }

    #[test]
    fn compiled_style_c_abi_shares_across_threads_and_outlives_handle() {
        let style = br##"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background","paint":{"background-color":"#224466"}}]}"##;
        let compiled = unsafe { ml2d_style_compile(style.as_ptr(), style.len()) };
        assert!(!compiled.is_null());

        let addr = compiled as usize;
        let expected: Vec<u8> = [0x22u8, 0x44, 0x66, 0xff].repeat(16);
        std::thread::scope(|s| {
            for _ in 0..4 {
                let expected = &expected;
                s.spawn(move || {
                    let r = unsafe { ml2d_renderer_from_style(addr as *const CompiledStyle) };
                    assert!(!r.is_null());
                    unsafe { ml2d_renderer_set_view(r, 0.0, 0.0, 0.0, 0.0, 4, 4, 1.0, 0, false) };
                    let needs = unsafe { ml2d_renderer_needs(r) };
                    assert_eq!(needs.len, 0);
                    unsafe { ml2d_bytes_free(needs) };
                    let rgba = unsafe { ml2d_renderer_render(r, 0) };
                    assert_eq!(unsafe { bytes(rgba.ptr, rgba.len) }, expected.as_slice());
                    unsafe {
                        ml2d_bytes_free(rgba);
                        ml2d_renderer_free(r);
                    }
                });
            }
        });

        // A renderer created from the compiled style remains valid after the style handle is freed.
        let r = unsafe { ml2d_renderer_from_style(compiled) };
        unsafe { ml2d_style_free(compiled) };
        unsafe { ml2d_renderer_set_view(r, 0.0, 0.0, 0.0, 0.0, 4, 4, 1.0, 0, false) };
        let needs = unsafe { ml2d_renderer_needs(r) };
        assert_eq!(needs.len, 0);
        unsafe { ml2d_bytes_free(needs) };
        let rgba = unsafe { ml2d_renderer_render(r, 0) };
        assert_eq!(unsafe { bytes(rgba.ptr, rgba.len) }, expected.as_slice());
        unsafe {
            ml2d_bytes_free(rgba);
            ml2d_renderer_free(r);
        }
    }

    #[test]
    fn cached_tile_matrix_and_projection_switch_and_reject_invalid_inputs() {
        let proj = r#"{"type":"GeographicCRS","name":"WGS 84","datum":{"type":"GeodeticReferenceFrame","name":"WGS 84","ellipsoid":{"name":"WGS 84","semi_major_axis":6378137,"inverse_flattening":298.257223563}},"coordinate_system":{"subtype":"ellipsoidal","axis":[{"name":"Longitude","abbreviation":"lon","direction":"east","unit":"degree"},{"name":"Latitude","abbreviation":"lat","direction":"north","unit":"degree"}]}}"#;
        let grid_a = r#"{"origin":[-180,90],"extentAtZoom0":360}"#;
        let grid_b = r#"{"origin":[-90,45],"extentAtZoom0":180}"#;

        let mut out = [0.0; 6];
        assert!(unsafe {
            ml2d_tile_matrix(proj.as_ptr(), proj.len(), grid_a.as_ptr(), grid_a.len(), 1, 0, 0, out.as_mut_ptr())
        });
        assert_eq!(out[..4], [-180.0, -90.0, 0.0, 90.0]);
        // Second call on the same (proj, grid) hits the cache and computes tile 1/1/0.
        assert!(unsafe {
            ml2d_tile_matrix(proj.as_ptr(), proj.len(), grid_a.as_ptr(), grid_a.len(), 1, 1, 0, out.as_mut_ptr())
        });
        assert_eq!(out[..4], [0.0, -90.0, 180.0, 90.0]);
        // Invalid grid returns false without poisoning the cache.
        let bad = b"{}";
        assert!(!unsafe {
            ml2d_tile_matrix(proj.as_ptr(), proj.len(), bad.as_ptr(), bad.len(), 0, 0, 0, out.as_mut_ptr())
        });
        // Switching grid updates the cache.
        assert!(unsafe {
            ml2d_tile_matrix(proj.as_ptr(), proj.len(), grid_b.as_ptr(), grid_b.len(), 0, 0, 0, out.as_mut_ptr())
        });
        assert_eq!(out[..4], [-90.0, -135.0, 90.0, 45.0]);

        let mut pt = [0.0; 2];
        assert!(unsafe { ml2d_project(proj.as_ptr(), proj.len(), 139.7, 35.7, pt.as_mut_ptr()) });
        assert!((pt[0] - 139.7).abs() < 1e-12 && (pt[1] - 35.7).abs() < 1e-12);
        assert!(unsafe { ml2d_project(proj.as_ptr(), proj.len(), -74.0, 40.7, pt.as_mut_ptr()) });
        assert!((pt[0] + 74.0).abs() < 1e-12 && (pt[1] - 40.7).abs() < 1e-12);
        assert!(!unsafe { ml2d_project(bad.as_ptr(), bad.len(), 0.0, 0.0, pt.as_mut_ptr()) });
    }

    #[test]
    fn text_borrows_utf8_and_replaces_invalid_bytes() {
        let url = "test://東京/🗺".as_bytes();
        let value = unsafe { text(url.as_ptr(), url.len()) };
        assert_eq!(value.as_ptr(), url.as_ptr());
        assert_eq!(unsafe { text(std::ptr::null(), 0) }, "");
        let invalid = [0xff, b'a'];
        assert_eq!(unsafe { text(invalid.as_ptr(), invalid.len()) }, "�a");
    }
}
