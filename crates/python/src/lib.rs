//! Python bindings of the `ml2drender` renderer: the same sans-IO API as `crates/napi` and
//! `crates/wasm`. The Python package (a port of the JavaScript packages' `api.ts`) checks view arguments
//! and drives `Renderer` with asynchronous resource fetching.

use ml2d_render::IsolatedRenderer;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use std::cell::RefCell;
use std::sync::Mutex;

thread_local! {
    static LAST_TILE_MATRIX: RefCell<Option<(String, String, ml2d_render::reproject::TileMatrixSet)>> =
        const { RefCell::new(None) };
    static LAST_PROJECTION: RefCell<Option<(String, ml2d_render::Projection)>> = const { RefCell::new(None) };
}

fn error(e: impl Into<ml2d_render::Error>) -> PyErr {
    PyRuntimeError::new_err(e.into().to_string())
}

/// A parsed and compiled style, safely shareable across renderers and threads.
#[pyclass(frozen)]
struct CompiledStyle(ml2d_render::CompiledStyle);

#[pymethods]
impl CompiledStyle {
    #[new]
    fn new(py: Python<'_>, style: &str) -> PyResult<Self> {
        let compiled = py.detach(|| ml2d_render::CompiledStyle::compile_fixed(style)).map_err(error)?;
        Ok(Self(compiled))
    }
}

/// A style fixed at creation, drawn for a view (`set_view` or `set_projected_view`) once the
/// resources it `needs` are provided.
#[pyclass]
struct Renderer(Mutex<IsolatedRenderer>);

impl Renderer {
    // The mutex makes the Python object Sync without making the core Sync.
    // PyO3 already grants an exclusive borrow for each method, so no locking
    // or waiting while holding the GIL is necessary.
    fn core(&mut self) -> &mut IsolatedRenderer {
        self.0.get_mut().unwrap()
    }
}

#[pymethods]
impl Renderer {
    #[new]
    fn new(py: Python<'_>, style: &Bound<'_, PyAny>) -> PyResult<Self> {
        if let Ok(compiled) = style.cast::<CompiledStyle>() {
            let compiled = compiled.get();
            let core = py.detach(|| IsolatedRenderer::from_style(&compiled.0));
            return Ok(Renderer(Mutex::new(core)));
        }
        let style: &str = style.extract()?;
        let core = py.detach(|| IsolatedRenderer::new_fixed(style)).map_err(error)?;
        Ok(Renderer(Mutex::new(core)))
    }

    /// Point the renderer at a Web Mercator camera (`ml2d_render::View`), keeping the resources it has.
    #[expect(clippy::too_many_arguments)]
    fn set_view(
        &mut self,
        lng: f64,
        lat: f64,
        zoom: f64,
        bearing: f64,
        width: u32,
        height: u32,
        pixel_ratio: f64,
        margin: u32,
        tiled: bool,
        pitch: f64,
    ) {
        let center = [lng, lat];
        self.core().set_pitch(pitch);
        self.core().set_view(ml2d_render::View { center, zoom, bearing, width, height, pixel_ratio, margin, tiled });
    }

    /// Point the renderer at a box of the CRS `projjson` (PROJJSON text) turned around its center by
    /// `bearing` (`ml2d_render::reproject::ProjectedView`), keeping the resources it has.
    #[expect(clippy::too_many_arguments)]
    fn set_projected_view(
        &mut self,
        projjson: String,
        bbox: [f64; 4],
        bearing: f64,
        width: u32,
        height: u32,
        pixel_ratio: f64,
        margin: u32,
        tiled: bool,
    ) -> PyResult<()> {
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
        self.core().set_projected_view(&view).map_err(error)
    }

    /// The source `export_tile` returns (see `ml2d_render::Renderer::set_export_source`); None for none.
    fn set_export_source(&mut self, source: Option<&str>) -> PyResult<()> {
        self.core().set_export_source(source).map_err(error)
    }

    /// Runtime `["global-state", ...]` overrides as a JSON object; None restores style defaults.
    #[pyo3(signature = (json))]
    fn set_global_state(&mut self, json: Option<&str>) -> PyResult<()> {
        self.core().set_global_state_json(json).map_err(error)
    }

    /// Runtime `["feature-state", ...]` overrides as a JSON array of entries; None clears them.
    #[pyo3(signature = (json))]
    fn set_feature_states(&mut self, json: Option<&str>) -> PyResult<()> {
        self.core().set_feature_states_json(json).map_err(error)
    }

    fn set_keep_buckets(&mut self, keep: bool) {
        self.core().set_keep_buckets(keep);
    }

    /// Break labels into lines like GL JS instead of by UAX #14.
    fn set_gl_js_line_breaks(&mut self, enabled: bool) {
        let mode = if enabled { ml2d_render::LineBreaking::GlJs } else { ml2d_render::LineBreaking::Unicode };
        self.core().set_line_breaking(mode);
    }

    /// See `ml2d_render::Renderer::trim_tiles`.
    fn trim_tiles(&mut self, keep_parent: bool) {
        self.core().trim_tiles(keep_parent);
    }

    /// For overlapping renders (see `ml2d_render::Renderer::set_ticket`): tiles needed or provided
    /// from now on are kept for render `ticket`.
    fn set_ticket(&mut self, ticket: u64) {
        self.core().set_ticket(ticket);
    }

    /// The render of `ticket` is over (see `ml2d_render::Renderer::end_ticket`).
    fn end_ticket(&mut self, ticket: u64) {
        self.core().end_ticket(ticket);
    }

    fn attributions(&mut self) -> Vec<(&str, &str)> {
        self.core().attributions().into_iter().map(|a| (a.source, a.html)).collect()
    }

    /// URLs of the resources still needed before `render`.
    fn needs(&mut self, py: Python<'_>) -> Vec<String> {
        py.detach(|| self.core().needs().into_iter().map(|r| r.url).collect())
    }

    /// The bytes of `url`, or None for a missing resource (like HTTP 404). Returns the URL, kind
    /// and message of each resource that could not be read.
    #[pyo3(signature = (url, data))]
    fn provide(&mut self, py: Python<'_>, url: &str, data: Option<&[u8]>) -> Vec<(String, &'static str, String)> {
        // Both borrowed inputs are immutable Python str/bytes values.
        py.detach(|| {
            self.core().provide(url, data);
            self.core().take_failures().into_iter().map(|f| (f.url, f.kind, f.message)).collect()
        })
    }

    /// RGBA8 pixels, row by row, keeping the tiles of renders with tickets from `oldest` on (0:
    /// none).
    fn render<'py>(&mut self, py: Python<'py>, oldest: u64) -> PyResult<Bound<'py, PyBytes>> {
        let data = py.detach(|| self.core().render_retaining(oldest)).map_err(error)?;
        Ok(PyBytes::new(py, &data))
    }

    /// Like `render`, for a PNG, or a lossy WebP if `quality` is at most 100. A large picture is encoded while it is
    /// drawn and comes as the finished file with True. The others are pixels, with False.
    fn render_still<'py>(
        &mut self,
        py: Python<'py>,
        oldest: u64,
        quality: u32,
    ) -> PyResult<(Bound<'py, PyBytes>, bool)> {
        let format = ml2d_render::RowFormat::from_quality(quality);
        let (data, encoded) = py.detach(|| self.core().render_still(oldest, format)).map_err(error)?;
        Ok((PyBytes::new(py, &data), encoded))
    }

    /// The export source's tile (see `ml2d_render::Renderer::export_tile`), keeping tiles like
    /// `render`.
    fn export_tile<'py>(&mut self, py: Python<'py>, oldest: u64) -> PyResult<Bound<'py, PyBytes>> {
        let data = py.detach(|| self.core().export_tile(oldest)).map_err(error)?;
        Ok(PyBytes::new(py, &data))
    }
}

fn camera(v: ml2d_render::MercatorCamera) -> (f64, f64, f64, u32, u32) {
    (v.lng, v.y, v.zoom, v.width, v.height)
}

#[pyfunction]
fn tile_camera(z: u32, x: u32, y: u32, size: u32) -> Option<(f64, f64, f64, u32, u32)> {
    ml2d_render::MercatorCamera::checked_tile(z, x, y, size).map(camera)
}

#[pyfunction]
fn fit_lng_lat(bbox: [f64; 4], size: u32) -> Option<(f64, f64, f64, u32, u32)> {
    ml2d_render::MercatorCamera::fit_lng_lat(bbox, size).map(camera)
}

#[pyfunction]
fn fit_size(dx: f64, dy: f64, size: u32) -> (u32, u32) {
    ml2d_render::reproject::ProjectedView::fit_size(dx, dy, size).into()
}

#[pyfunction]
fn camera_bbox(x: f64, y: f64, zoom: f64, unit: f64, width: u32, height: u32) -> (f64, f64, f64, f64) {
    ml2d_render::reproject::ProjectedView::camera_bbox([x, y], zoom, unit, width, height).into()
}

#[pyfunction]
fn epsg(code: u32) -> Option<String> {
    ml2d_epsg::epsg(code)
}

#[pyfunction]
fn epsg_codes() -> Vec<u32> {
    ml2d_epsg::EPSG_CODES.to_vec()
}

/// Tile `z/x/y` of the grid `grid` (JSON text, see `ml2d_render::reproject::TileMatrixSet::parse`)
/// of the CRS `projjson` (PROJJSON text): its box (min x, min y, max x, max y), its height over its
/// width, and the grid's CRS units per CSS pixel of a camera at zoom 0. Raises for a grid it does
/// not read or a tile not of it.
#[pyfunction]
fn tile_matrix(projjson: &str, grid: &str, z: u32, x: u32, y: u32) -> PyResult<([f64; 4], f64, f64)> {
    LAST_TILE_MATRIX.with_borrow_mut(|last| {
        if last.as_ref().is_none_or(|(p, g, _)| p != projjson || g != grid) {
            let parsed = ml2d_render::reproject::TileMatrixSet::parse(grid, projjson).map_err(error)?;
            *last = Some((projjson.to_owned(), grid.to_owned(), parsed));
        }
        let parsed = &last.as_ref().unwrap().2;
        let (bbox, aspect) = parsed.tile(z, x, y).map_err(error)?;
        Ok((bbox, aspect, parsed.unit_at_zoom0()))
    })
}

fn with_projection<T>(projjson: &str, convert: impl FnOnce(&ml2d_render::Projection) -> T) -> PyResult<T> {
    LAST_PROJECTION.with_borrow_mut(|last| {
        if last.as_ref().is_none_or(|(key, _)| key != projjson) {
            let projection = ml2d_render::Projection::parse(projjson).map_err(error)?;
            *last = Some((projjson.to_owned(), projection));
        }
        Ok(convert(&last.as_ref().unwrap().1))
    })
}

/// (lng, lat) in degrees in the CRS `projjson` (PROJJSON text); NaN where the CRS has no point.
/// Raises for a CRS the core does not support.
#[pyfunction]
fn project(projjson: &str, lng: f64, lat: f64) -> PyResult<(f64, f64)> {
    with_projection(projjson, |p| p.forward(lng, lat).into())
}

/// CRS coordinates in degrees; `None` where the inverse has no point. Raises like `project`.
#[pyfunction]
fn unproject(projjson: &str, x: f64, y: f64) -> PyResult<Option<(f64, f64)>> {
    with_projection(projjson, |p| p.inverse([x, y]).map(Into::into))
}

/// Encodes without the GIL (the bytes are immutable), so that `asyncio.to_thread` runs in parallel.
fn encode<'py>(
    py: Python<'py>,
    f: impl FnOnce() -> Result<Vec<u8>, ml2d_render::Error> + Send,
) -> PyResult<Bound<'py, PyBytes>> {
    Ok(PyBytes::new(py, &py.detach(f).map_err(error)?))
}

/// Lossless PNG of RGBA8 pixels.
#[pyfunction]
fn encode_png<'py>(py: Python<'py>, rgba: &[u8], width: u32, height: u32) -> PyResult<Bound<'py, PyBytes>> {
    encode(py, || ml2d_render::encode_png(rgba, width, height))
}

/// WebP of RGBA8 pixels. Omit quality for lossless encoding.
#[pyfunction(signature = (rgba, width, height, quality=None))]
fn encode_webp<'py>(
    py: Python<'py>,
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: Option<u8>,
) -> PyResult<Bound<'py, PyBytes>> {
    encode(py, || match quality {
        Some(q) => ml2d_render::encode_webp_lossy(rgba, width, height, q),
        None => ml2d_render::encode_webp(rgba, width, height),
    })
}

/// JPEG of RGBA8 pixels at `quality` (1–100), flattened over black.
#[pyfunction]
fn encode_jpeg<'py>(
    py: Python<'py>,
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> PyResult<Bound<'py, PyBytes>> {
    encode(py, || ml2d_render::encode_jpeg(rgba, width, height, quality))
}

#[pymodule]
#[pyo3(name = "_native")]
fn ml2drender_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<CompiledStyle>()?;
    m.add_class::<Renderer>()?;
    m.add_function(wrap_pyfunction!(tile_camera, m)?)?;
    m.add_function(wrap_pyfunction!(fit_lng_lat, m)?)?;
    m.add_function(wrap_pyfunction!(fit_size, m)?)?;
    m.add_function(wrap_pyfunction!(camera_bbox, m)?)?;
    m.add_function(wrap_pyfunction!(epsg, m)?)?;
    m.add_function(wrap_pyfunction!(epsg_codes, m)?)?;
    m.add_function(wrap_pyfunction!(tile_matrix, m)?)?;
    m.add_function(wrap_pyfunction!(project, m)?)?;
    m.add_function(wrap_pyfunction!(unproject, m)?)?;
    m.add_function(wrap_pyfunction!(encode_png, m)?)?;
    m.add_function(wrap_pyfunction!(encode_webp, m)?)?;
    m.add_function(wrap_pyfunction!(encode_jpeg, m)?)?;
    Ok(())
}
