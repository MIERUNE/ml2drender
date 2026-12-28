//! Python bindings of the `ml2drender` renderer: the same sans-IO API as `crates/napi` and
//! `crates/wasm`. The Python package (a port of the JavaScript packages' `api.ts`) checks views,
//! computes tiles and cameras, and drives `Renderer` with asynchronous resource fetching.

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use std::sync::Mutex;

fn error(e: ml2drender::Error) -> PyErr {
    PyRuntimeError::new_err(e.to_string())
}

/// A standalone core with no shared style, caches or feature indexes.
struct Isolated(ml2drender::Renderer);

// SAFETY: As in the Node binding, the core is created from JSON and owns its
// entire Rc graph. The binding accepts and returns only values and bytes, so
// no Rc survives outside this owner. Keep this wrapper private and revisit
// this invariant before adding shared caches or returning core objects.
unsafe impl Send for Isolated {}

/// A style fixed at creation, drawn for a view (`set_view` or `set_projected_view`) once the
/// resources it `needs` are provided.
#[pyclass]
struct Renderer(Mutex<Isolated>);

impl Renderer {
    // The mutex makes the Python object Sync without making the core Sync.
    // PyO3 already grants an exclusive borrow for each method, so no locking
    // or waiting while holding the GIL is necessary.
    fn core(&mut self) -> &mut ml2drender::Renderer {
        &mut self.0.get_mut().unwrap().0
    }
}

#[pymethods]
impl Renderer {
    #[new]
    fn new(style: &str) -> PyResult<Self> {
        let core = ml2drender::Renderer::new(style, ml2drender::View::tile(0, 0, 0, 256)).map_err(error)?;
        Ok(Renderer(Mutex::new(Isolated(core))))
    }

    /// Point the renderer at a Web Mercator camera (`ml2drender::View`), keeping the resources it has.
    #[allow(clippy::too_many_arguments)]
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
    ) {
        let center = [lng, lat];
        self.core().set_view(ml2drender::View { center, zoom, bearing, width, height, pixel_ratio, margin, tiled });
    }

    /// Point the renderer at a box of the CRS `projjson` (PROJJSON text) turned around its center by
    /// `bearing` (`ml2drender::reproject::ProjectedView`), keeping the resources it has.
    #[allow(clippy::too_many_arguments)]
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
        let view =
            ml2drender::reproject::ProjectedView { projjson, bbox, bearing, width, height, pixel_ratio, margin, tiled };
        self.core().set_projected_view(&view).map_err(error)
    }

    /// The source `export_tile` returns (see `ml2drender::Renderer::set_export_source`); None for none.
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

    /// See `ml2drender::Renderer::trim_tiles`.
    fn trim_tiles(&mut self, keep_parent: bool) {
        self.core().trim_tiles(keep_parent);
    }

    /// For overlapping renders (see `ml2drender::Renderer::set_ticket`): tiles needed or provided
    /// from now on are kept for render `ticket`.
    fn set_ticket(&mut self, ticket: u64) {
        self.core().set_ticket(ticket);
    }

    fn attributions(&mut self) -> Vec<(&str, &str)> {
        self.core().attributions().into_iter().map(|a| (a.source, a.html)).collect()
    }

    /// URLs of the resources still needed before `render`.
    fn needs(&mut self) -> Vec<String> {
        self.core().needs().into_iter().map(|r| r.url).collect()
    }

    /// The bytes of `url`, or None for a missing resource (like HTTP 404).
    #[pyo3(signature = (url, data))]
    fn provide(&mut self, url: &str, data: Option<&[u8]>) {
        self.core().provide(url, data);
    }

    /// RGBA8 pixels, row by row, keeping the tiles of renders with tickets from `oldest` on (0:
    /// none).
    fn render<'py>(&mut self, py: Python<'py>, oldest: u64) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(py, &self.core().render_retaining(oldest).map_err(error)?))
    }

    /// The export source's tile (see `ml2drender::Renderer::export_tile`), keeping tiles like
    /// `render`.
    fn export_tile<'py>(&mut self, py: Python<'py>, oldest: u64) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(py, &self.core().export_tile(oldest).map_err(error)?))
    }
}

/// Tile `z/x/y` of the grid `grid` (JSON text, see `ml2drender::reproject::TileMatrixSet::parse`)
/// of the CRS `projjson` (PROJJSON text): its box (min x, min y, max x, max y), its height over its
/// width, and the grid's CRS units per CSS pixel of a camera at zoom 0. Raises for a grid it does
/// not read or a tile not of it.
#[pyfunction]
fn tile_matrix(projjson: &str, grid: &str, z: u32, x: u32, y: u32) -> PyResult<([f64; 4], f64, f64)> {
    let grid = ml2drender::reproject::TileMatrixSet::parse(grid, projjson).map_err(error)?;
    let (bbox, aspect) = grid.tile(z, x, y).map_err(error)?;
    Ok((bbox, aspect, grid.unit_at_zoom0()))
}

/// (lng, lat) in degrees in the CRS `projjson` (PROJJSON text); NaN where the CRS has no point.
/// Raises for a CRS the core does not support.
#[pyfunction]
fn project(projjson: &str, lng: f64, lat: f64) -> PyResult<(f64, f64)> {
    let [x, y] = ml2drender::Projection::parse(projjson).map_err(error)?.forward(lng, lat);
    Ok((x, y))
}

/// Encodes without the GIL (the bytes are immutable), so that `asyncio.to_thread` runs in parallel.
fn encode<'py>(
    py: Python<'py>,
    f: impl FnOnce() -> Result<Vec<u8>, ml2drender::Error> + Send,
) -> PyResult<Bound<'py, PyBytes>> {
    Ok(PyBytes::new(py, &py.detach(f).map_err(error)?))
}

/// Lossless PNG of RGBA8 pixels.
#[pyfunction]
fn encode_png<'py>(py: Python<'py>, rgba: &[u8], width: u32, height: u32) -> PyResult<Bound<'py, PyBytes>> {
    encode(py, || ml2drender::encode_png(rgba, width, height))
}

/// Lossless WebP of RGBA8 pixels.
#[pyfunction]
fn encode_webp<'py>(py: Python<'py>, rgba: &[u8], width: u32, height: u32) -> PyResult<Bound<'py, PyBytes>> {
    encode(py, || ml2drender::encode_webp(rgba, width, height))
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
    encode(py, || ml2drender::encode_jpeg(rgba, width, height, quality))
}

#[pymodule]
#[pyo3(name = "_native")]
fn ml2drender_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Renderer>()?;
    m.add_function(wrap_pyfunction!(tile_matrix, m)?)?;
    m.add_function(wrap_pyfunction!(project, m)?)?;
    m.add_function(wrap_pyfunction!(encode_png, m)?)?;
    m.add_function(wrap_pyfunction!(encode_webp, m)?)?;
    m.add_function(wrap_pyfunction!(encode_jpeg, m)?)?;
    Ok(())
}
