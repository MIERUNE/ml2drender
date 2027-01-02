//! Node-API bindings of the `ml2drender` renderer: the same sans-IO `Renderer` as the WASM
//! bindings (`crates/wasm`), for Node. The host loops `needs` → fetch → `provide` and then
//! `render`s. The work (deciding needs, decoding provided resources, drawing, encoding) runs on
//! libuv's thread pool, so the JavaScript thread stays free and renderers run in parallel.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use ml2d_render::IsolatedRenderer;
use napi::bindgen_prelude::*;
use napi_derive::napi;

/// A Web Mercator camera (see `ml2d_render::View`); `tiled` for a tile of the grid, whose labels are
/// placed so that the tiles join.
#[napi(object)]
pub struct View {
    pub lng: f64,
    pub lat: f64,
    pub zoom: f64,
    pub bearing: f64,
    pub pitch: Option<f64>,
    pub width: u32,
    pub height: u32,
    pub pixel_ratio: f64,
    pub margin: u32,
    pub tiled: bool,
}

impl From<View> for ml2d_render::View {
    fn from(v: View) -> Self {
        ml2d_render::View {
            center: [v.lng, v.lat],
            zoom: v.zoom,
            bearing: v.bearing,
            width: v.width,
            height: v.height,
            pixel_ratio: v.pixel_ratio,
            margin: v.margin,
            tiled: v.tiled,
        }
    }
}

/// A box of a CRS, given as PROJJSON text, turned around its center by `bearing` (see
/// `ml2d_render::reproject::ProjectedView`).
#[napi(object)]
pub struct ProjectedView {
    pub projjson: String,
    /// `[minX, minY, maxX, maxY]` in CRS units.
    pub bbox: Vec<f64>,
    pub bearing: f64,
    pub width: u32,
    pub height: u32,
    pub pixel_ratio: f64,
    pub margin: u32,
    pub tiled: bool,
}

thread_local! {
    static LAST_TILE_MATRIX: RefCell<Option<(String, String, ml2d_render::reproject::TileMatrixSet)>> =
        const { RefCell::new(None) };
    static LAST_PROJECTION: RefCell<Option<(String, ml2d_render::Projection)>> = const { RefCell::new(None) };
}

fn camera(v: ml2d_render::MercatorCamera) -> Vec<f64> {
    vec![v.lng, v.y, v.zoom, v.width.into(), v.height.into()]
}

#[napi]
pub fn tile_camera(z: u32, x: u32, y: u32, size: u32) -> Option<Vec<f64>> {
    ml2d_render::MercatorCamera::checked_tile(z, x, y, size).map(camera)
}

#[napi]
pub fn fit_lng_lat(west: f64, south: f64, east: f64, north: f64, size: u32) -> Option<Vec<f64>> {
    ml2d_render::MercatorCamera::fit_lng_lat([west, south, east, north], size).map(camera)
}

#[napi]
pub fn fit_size(dx: f64, dy: f64, size: u32) -> Vec<u32> {
    ml2d_render::reproject::ProjectedView::fit_size(dx, dy, size).into()
}

#[napi]
pub fn camera_bbox(x: f64, y: f64, zoom: f64, unit: f64, width: u32, height: u32) -> Vec<f64> {
    ml2d_render::reproject::ProjectedView::camera_bbox([x, y], zoom, unit, width, height).into()
}

/// Tile `z/x/y` of the grid `grid` (JSON text, see `ml2d_render::reproject::TileMatrixSet::parse`) of the CRS
/// `projjson` (PROJJSON text): its box (min x, min y, max x, max y), its height over its width, and the grid's CRS
/// units per CSS pixel of a camera at zoom 0. Throws for a grid it does not read or a tile not of it.
#[napi]
pub fn tile_matrix(projjson: String, grid: String, z: u32, x: u32, y: u32) -> Result<Vec<f64>> {
    LAST_TILE_MATRIX.with_borrow_mut(|last| {
        if last.as_ref().is_none_or(|(p, g, _)| *p != projjson || *g != grid) {
            let parsed = ml2d_render::reproject::TileMatrixSet::parse(&grid, &projjson).map_err(error)?;
            *last = Some((projjson, grid, parsed));
        }
        let parsed = &last.as_ref().unwrap().2;
        let (b, aspect) = parsed.tile(z, x, y).map_err(error)?;
        Ok(vec![b[0], b[1], b[2], b[3], aspect, parsed.unit_at_zoom0()])
    })
}

/// Hosts convert many points of one CRS in a row. Parse its definition once.
fn with_projection<T>(projjson: String, convert: impl FnOnce(&ml2d_render::Projection) -> T) -> Result<T> {
    LAST_PROJECTION.with_borrow_mut(|last| {
        if last.as_ref().is_none_or(|(key, _)| *key != projjson) {
            let projection = ml2d_render::Projection::parse(&projjson).map_err(error)?;
            *last = Some((projjson, projection));
        }
        Ok(convert(&last.as_ref().unwrap().1))
    })
}

/// `[lng, lat]` (degrees) in the CRS `projjson` (PROJJSON text); NaN where the CRS has no point. Throws for a CRS
/// the core does not support.
#[napi]
pub fn project(projjson: String, lng: f64, lat: f64) -> Result<Vec<f64>> {
    with_projection(projjson, |projection| projection.forward(lng, lat).to_vec())
}

/// CRS units `[x, y]` → `[lng, lat]` (degrees) in the CRS `projjson` (PROJJSON text); null where the inverse has no
/// point. Throws for a CRS the core does not support.
#[napi]
pub fn unproject(projjson: String, x: f64, y: f64) -> Result<Option<Vec<f64>>> {
    with_projection(projjson, |projection| projection.inverse([x, y]).map(|ll| ll.to_vec()))
}

/// Check an overlay against its own layer, source and state declarations.
#[napi]
pub fn validate_overlay(style: String) -> Result<()> {
    ml2d_render::CompiledStyle::validate_overlay(&style).map_err(error)
}

/// Check a session's base style. Rendering alone tolerates invalid declarations.
#[napi]
pub fn validate_style(style: String) -> Result<()> {
    ml2d_render::CompiledStyle::validate(&style).map_err(error)
}

fn error(e: impl Into<ml2d_render::Error>) -> Error {
    Error::from_reason(e.into().to_string())
}

/// Small value copy. Point queries never need to wait for a render on the thread pool.
#[napi]
pub struct ScreenCamera(ml2d_render::ScreenCamera);

#[napi]
impl ScreenCamera {
    #[napi]
    pub fn project(&self, lng: f64, lat: f64) -> Option<Vec<f64>> {
        self.0.project([lng, lat]).map(|p| p.to_vec())
    }

    #[napi]
    pub fn unproject(&self, x: f64, y: f64) -> Option<Vec<f64>> {
        self.0.unproject([x, y]).map(|p| p.to_vec())
    }
}

/// Independent of the renderer's mutex, including while the next frame draws.
#[napi]
pub struct FeatureIndex(Option<Box<ml2d_render::FeatureIndex>>);

#[napi]
impl FeatureIndex {
    #[napi]
    pub fn query(&self, request: String) -> Result<String> {
        self.0.as_ref().ok_or_else(|| Error::from_reason("Feature index expired"))?.query_json(&request).map_err(error)
    }

    #[napi]
    pub fn dispose(&mut self) {
        self.0 = None;
    }
}

fn panic_error(label: &str, panic: Box<dyn std::any::Any + Send>) -> Error {
    let message =
        panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned());
    Error::from_reason(format!("{label} panicked: {}", message.unwrap_or_default()))
}

fn compile_style_core(style: &str, fixed: bool) -> Result<ml2d_render::CompiledStyle> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if fixed {
            ml2d_render::CompiledStyle::compile_fixed(style)
        } else {
            ml2d_render::CompiledStyle::compile(style)
        }
    }))
    .map_err(|p| panic_error("style compiler", p))?
    .map_err(error)
}

/// A parsed and compiled style, immutable and safe to share across renderers on libuv's thread pool.
#[napi]
pub struct CompiledStyle {
    /// `None` once disposed. Live renderers keep their own `Arc` clones of the compiled style.
    inner: Option<Arc<ml2d_render::CompiledStyle>>,
}

impl CompiledStyle {
    fn shared(&self) -> Result<&Arc<ml2d_render::CompiledStyle>> {
        self.inner.as_ref().ok_or_else(|| Error::from_reason("CompiledStyle has been disposed"))
    }
}

#[napi]
impl CompiledStyle {
    /// Parse and compile a style JSON string synchronously.
    /// A `fixed` style takes less time and memory, but rejects layer edits.
    #[napi(constructor)]
    pub fn new(style: String, fixed: Option<bool>) -> Result<Self> {
        let compiled = compile_style_core(&style, fixed == Some(true))?;
        Ok(Self { inner: Some(Arc::new(compiled)) })
    }

    /// Free the compiled style handle now rather than waiting for V8 garbage collection.
    /// Renderers already created from this style remain valid.
    #[napi]
    pub fn dispose(&mut self) {
        self.inner = None;
    }
}

pub struct CompileStyleTask {
    style: String,
    fixed: bool,
}

impl Task for CompileStyleTask {
    type Output = ml2d_render::CompiledStyle;
    type JsValue = CompiledStyle;

    fn compute(&mut self) -> Result<Self::Output> {
        compile_style_core(&self.style, self.fixed)
    }

    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(CompiledStyle { inner: Some(Arc::new(output)) })
    }
}

/// Parse and compile a style JSON string on libuv's thread pool.
#[napi(ts_return_type = "Promise<CompiledStyle>")]
pub fn compile_style(style: String, fixed: Option<bool>) -> AsyncTask<CompileStyleTask> {
    AsyncTask::new(CompileStyleTask { style, fixed: fixed == Some(true) })
}

type Shared = Arc<Mutex<IsolatedRenderer>>;

/// Runs `f` on the renderer, turning a panic into an error (it must not unwind out of a
/// thread-pool callback). A renderer that panicked may be inconsistent: the host drops a core
/// whose operation failed.
fn with<T>(shared: &Shared, f: impl FnOnce(&mut IsolatedRenderer) -> T) -> Result<T> {
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut guard)))
        .map_err(|panic| panic_error("renderer", panic))
}

/// Calls must not overlap on one renderer (the host queues them); the mutex only makes an
/// overlap wait instead of racing.
#[napi]
pub struct Renderer {
    /// `None` once disposed.
    inner: Option<Shared>,
}

impl Renderer {
    fn shared(&self) -> Result<&Shared> {
        self.inner.as_ref().ok_or_else(|| Error::from_reason("Renderer has been disposed"))
    }
}

#[napi]
impl Renderer {
    /// The host points it at a view (`set_view` or `set_projected_view`) before the first `needs`.
    /// A `fixed` style takes less time to compile, but rejects layer edits.
    #[napi(constructor)]
    pub fn new(style: String, fixed: Option<bool>) -> Result<Self> {
        let new = if fixed == Some(true) { IsolatedRenderer::new_fixed } else { IsolatedRenderer::new };
        let renderer = new(&style).map_err(error)?;
        Ok(Renderer { inner: Some(Arc::new(Mutex::new(renderer))) })
    }

    /// Start a renderer from a shared `CompiledStyle` without recompiling it.
    /// The renderer remains valid even if `style.dispose()` is called later.
    #[napi(factory)]
    pub fn from_style(style: &CompiledStyle) -> Result<Self> {
        let compiled = style.shared()?;
        let renderer =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| IsolatedRenderer::from_style(compiled)))
                .map_err(|panic| panic_error("renderer", panic))?;
        Ok(Renderer { inner: Some(Arc::new(Mutex::new(renderer))) })
    }

    /// Free the renderer now rather than when JavaScript collects this handle: V8 does not see the
    /// memory behind it, so it can put that off for hundreds of renders. A call still on the thread
    /// pool keeps the renderer until it finishes; later calls throw.
    #[napi]
    pub fn dispose(&mut self) {
        self.inner = None;
    }

    #[napi]
    pub fn set_view(&self, view: View) -> Result<()> {
        with(self.shared()?, |r| {
            r.set_pitch(view.pitch.unwrap_or_default());
            r.set_view(view.into());
        })
    }

    #[napi]
    pub fn attributions(&self) -> Result<String> {
        with(self.shared()?, |r| r.attributions_json())
    }

    #[napi]
    pub fn screen_camera(&self) -> Result<Option<ScreenCamera>> {
        with(self.shared()?, |r| r.screen_camera().map(ScreenCamera))
    }

    #[napi]
    pub fn enable_feature_queries(&self) -> Result<()> {
        with(self.shared()?, |r| r.enable_feature_queries())
    }

    #[napi]
    pub fn take_feature_index(&self) -> Result<FeatureIndex> {
        with(self.shared()?, |r| FeatureIndex(r.take_feature_index()))
    }

    /// Draw a box of a CRS instead of a Mercator camera. Fails for a CRS the core does not support.
    #[napi]
    pub fn set_projected_view(&self, view: ProjectedView) -> Result<()> {
        let bbox =
            <[f64; 4]>::try_from(view.bbox).map_err(|_| Error::from_reason("bbox must be [minX, minY, maxX, maxY]"))?;
        let ProjectedView { projjson, bearing, width, height, pixel_ratio, margin, tiled, .. } = view;
        let view = ml2d_render::reproject::ProjectedView {
            projjson,
            bbox,
            bearing,
            width,
            height,
            pixel_ratio,
            margin,
            tiled,
        };
        with(self.shared()?, |r| r.set_projected_view(&view))?.map_err(error)
    }

    /// The source `export_tile` returns (see `ml2d_render::Renderer::set_export_source`); null for none.
    #[napi]
    pub fn set_export_source(&self, source: Option<String>) -> Result<()> {
        with(self.shared()?, |r| r.set_export_source(source.as_deref()))?.map_err(error)
    }

    /// Runtime `["global-state", ...]` overrides as a JSON object; null restores style defaults.
    #[napi]
    pub fn set_global_state(&self, json: Option<String>) -> Result<()> {
        with(self.shared()?, |r| r.set_global_state_json(json.as_deref()))?.map_err(error)
    }

    /// Runtime `["feature-state", ...]` overrides as a JSON array of entries; null clears them.
    #[napi]
    pub fn set_feature_states(&self, json: Option<String>) -> Result<()> {
        with(self.shared()?, |r| r.set_feature_states_json(json.as_deref()))?.map_err(error)
    }

    /// Stream a projected snapshot or apply a revisioned edit to one source.
    #[napi]
    pub fn apply_batch(&self, json: String) -> Result<u32> {
        with(self.shared()?, |r| r.apply_batch_json(json.as_bytes()))?.map_err(error)
    }

    /// Replace or patch feature states against a revision of this renderer.
    #[napi]
    pub fn sync_feature_states(&self, base: u32, json: String) -> Result<u32> {
        with(self.shared()?, |r| r.sync_feature_states_json(base, &json))?.map_err(error)
    }

    /// Apply image metadata and its concatenated bytes as one update.
    #[napi]
    pub fn sync_images(&self, base: u32, json: String, data: Uint8Array) -> Result<u32> {
        with(self.shared()?, |r| r.sync_images_json(base, &json, &data))?.map_err(error)
    }

    /// Replace the style while keeping compatible fetched resources.
    #[napi]
    pub fn set_style(&self, style: String) -> Result<()> {
        with(self.shared()?, |r| r.set_style(&style))?.map_err(error)
    }

    /// Apply a JSON array of layer edits atomically (see `ml2d_render::Renderer::apply_layer_edits_json`).
    #[napi]
    pub fn apply_layer_edits(&self, json: String) -> Result<()> {
        with(self.shared()?, |r| r.apply_layer_edits_json(&json))?.map_err(error)
    }

    #[napi]
    pub fn set_ticket(&self, ticket: f64) -> Result<()> {
        with(self.shared()?, |r| r.set_ticket(ticket as u64))
    }

    /// The render of `ticket` is over (see `ml2d_render::Renderer::end_ticket`).
    #[napi]
    pub fn end_ticket(&self, ticket: f64) -> Result<()> {
        with(self.shared()?, |r| r.end_ticket(ticket as u64))
    }

    #[napi]
    pub fn set_keep_buckets(&self, keep: bool) -> Result<()> {
        with(self.shared()?, |r| r.set_keep_buckets(keep))
    }

    /// Break labels into lines like GL JS instead of by UAX #14.
    #[napi]
    pub fn set_gl_js_line_breaks(&self, enabled: bool) -> Result<()> {
        let mode = if enabled { ml2d_render::LineBreaking::GlJs } else { ml2d_render::LineBreaking::Unicode };
        with(self.shared()?, |r| r.set_line_breaking(mode))
    }

    /// See `Renderer::trim_tiles`.
    #[napi]
    pub fn trim_tiles(&self, keep_parent: bool) -> Result<()> {
        with(self.shared()?, |r| r.trim_tiles(keep_parent))
    }

    /// URLs of the resources still needed before `render`.
    #[napi(ts_return_type = "Promise<string[]>")]
    pub fn needs(&self) -> Result<AsyncTask<Needs>> {
        Ok(AsyncTask::new(Needs(self.shared()?.clone())))
    }

    /// Snapshot the bytes of `url` before returning to JS. Null means HTTP 404.
    #[napi(ts_return_type = "Promise<string | null>")]
    pub fn provide(&self, url: String, bytes: Option<&[u8]>) -> Result<AsyncTask<Provide>> {
        Ok(AsyncTask::new(Provide { inner: self.shared()?.clone(), url, bytes: bytes.map(<[u8]>::to_vec) }))
    }

    /// RGBA8 pixels, keeping the tiles of renders with tickets from `oldest` on.
    #[napi(ts_return_type = "Promise<Uint8Array>")]
    pub fn render(&self, oldest: f64) -> Result<AsyncTask<Render>> {
        Ok(AsyncTask::new(Render { inner: self.shared()?.clone(), oldest: oldest as u64, export: false }))
    }

    /// Like `render`, for a PNG, or a lossy WebP if `quality` is at most 100. A large picture is encoded while it is
    /// drawn, to never hold all of its pixels. The others are left to encode.
    #[napi(ts_return_type = "Promise<Still>")]
    pub fn render_still(&self, oldest: f64, quality: u32) -> Result<AsyncTask<RenderStill>> {
        let format = ml2d_render::RowFormat::from_quality(quality);
        Ok(AsyncTask::new(RenderStill { inner: self.shared()?.clone(), oldest: oldest as u64, format }))
    }

    /// The export source's tile (see `ml2d_render::Renderer::export_tile`), keeping the tiles of renders with
    /// tickets from `oldest` on.
    #[napi(ts_return_type = "Promise<Uint8Array>")]
    pub fn export_tile(&self, oldest: f64) -> Result<AsyncTask<Render>> {
        Ok(AsyncTask::new(Render { inner: self.shared()?.clone(), oldest: oldest as u64, export: true }))
    }
}

pub struct Needs(Shared);

impl Task for Needs {
    type Output = Vec<String>;
    type JsValue = Vec<String>;

    fn compute(&mut self) -> Result<Self::Output> {
        with(&self.0, |r| r.needs().into_iter().map(|r| r.url).collect())
    }

    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

pub struct Provide {
    inner: Shared,
    url: String,
    bytes: Option<Vec<u8>>,
}

impl Task for Provide {
    type Output = Option<String>;
    type JsValue = Option<String>;

    fn compute(&mut self) -> Result<Self::Output> {
        with(&self.inner, |r| {
            r.provide(&self.url, self.bytes.as_deref());
            r.take_failures_json()
        })
    }

    fn resolve(&mut self, _: Env, failures: Self::Output) -> Result<Self::JsValue> {
        Ok(failures)
    }
}

pub struct Render {
    inner: Shared,
    oldest: u64,
    /// `export_tile` instead of `render_retaining`.
    export: bool,
}

impl Task for Render {
    type Output = Vec<u8>;
    type JsValue = Uint8Array;

    fn compute(&mut self) -> Result<Self::Output> {
        let (oldest, export) = (self.oldest, self.export);
        with(&self.inner, |r| if export { r.export_tile(oldest) } else { r.render_retaining(oldest) })?.map_err(error)
    }

    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output.into())
    }
}

/// A picture from `render_still`.
#[napi(object)]
pub struct Still {
    pub bytes: Uint8Array,
    /// Whether `bytes` is the finished file instead of RGBA8 pixels.
    pub encoded: bool,
}

pub struct RenderStill {
    inner: Shared,
    oldest: u64,
    format: ml2d_render::RowFormat,
}

impl Task for RenderStill {
    type Output = (Vec<u8>, bool);
    type JsValue = Still;

    fn compute(&mut self) -> Result<Self::Output> {
        let (oldest, format) = (self.oldest, self.format);
        with(&self.inner, |r| r.render_still(oldest, format))?.map_err(error)
    }

    fn resolve(&mut self, _: Env, (bytes, encoded): Self::Output) -> Result<Self::JsValue> {
        Ok(Still { bytes: bytes.into(), encoded })
    }
}

#[derive(Clone, Copy)]
enum Format {
    Png,
    Webp(Option<u8>),
    Jpeg(u8),
}

pub struct Encode {
    /// The worker owns a snapshot. The image remains accessible to JS.
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    format: Format,
}

impl Task for Encode {
    type Output = Vec<u8>;
    type JsValue = Uint8Array;

    fn compute(&mut self) -> Result<Self::Output> {
        let (rgba, w, h) = (self.rgba.as_slice(), self.width, self.height);
        let format = self.format;
        std::panic::catch_unwind(|| match format {
            Format::Png => ml2d_render::encode_png(rgba, w, h),
            Format::Webp(None) => ml2d_render::encode_webp(rgba, w, h),
            Format::Webp(Some(q)) => ml2d_render::encode_webp_lossy(rgba, w, h, q),
            Format::Jpeg(q) => ml2d_render::encode_jpeg(rgba, w, h, q),
        })
        .map_err(|_| Error::from_reason("encoder panicked"))?
        .map_err(error)
    }

    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output.into())
    }
}

fn encode(rgba: &[u8], width: u32, height: u32, format: Format) -> AsyncTask<Encode> {
    AsyncTask::new(Encode { rgba: rgba.to_vec(), width, height, format })
}

#[napi(ts_return_type = "Promise<Uint8Array>")]
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> AsyncTask<Encode> {
    encode(rgba, width, height, Format::Png)
}

#[napi(ts_return_type = "Promise<Uint8Array>")]
pub fn encode_webp(rgba: &[u8], width: u32, height: u32, quality: Option<u32>) -> AsyncTask<Encode> {
    encode(rgba, width, height, Format::Webp(quality.map(|q| q.min(100) as u8)))
}

#[napi(ts_return_type = "Promise<Uint8Array>")]
pub fn encode_jpeg(rgba: &[u8], width: u32, height: u32, quality: u32) -> AsyncTask<Encode> {
    encode(rgba, width, height, Format::Jpeg(quality.min(100) as u8))
}
