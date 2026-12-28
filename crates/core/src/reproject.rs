//! Rendering into a projected CRS. Buckets are built in tile space as usual; layers drawn from
//! vertices (fill, line, circle, heatmap, symbol, background) are drawn straight into the target
//! grid with their vertices projected ([`Warp::world_to_screen`]), segments split so that they
//! curve, and pixel lengths (line widths, radii, text) extruded in screen space. Image patterns
//! and dashes repeat evenly on the output's pixels ([`Warp::pixel_grid`]). Rasters and DEMs are
//! drawn in Web Mercator and the picture is warped into the target grid ([`Warp::composite`]).
//! Tile clipping uses the Mercator position of each output pixel
//! ([`Warp::pixel_world`]), as tile boundaries curve.

use crate::mvt;
use crate::projection::Projection;
use crate::render::raster::{Rgba, Target};
use crate::tile::{self, Transform};
use crate::{Error, View};
use serde_json::Value as J;

/// A target-CRS view: what [`crate::Renderer::set_projected_view`] renders.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedView {
    /// The target CRS as PROJJSON, geographic or projected (or bound or compound: its datum shift and vertical part are
    /// ignored). Supported methods: Transverse Mercator, Mercator, Pseudo Mercator, Lambert Conic Conformal, Albers
    /// Equal Area, Equidistant Conic, Polar and Oblique Stereographic, Hotine Oblique Mercator, Krovak, Colombia Urban,
    /// Cassini-Soldner, American Polyconic, Lambert Azimuthal Equal Area, Azimuthal Equidistant, Lambert Cylindrical
    /// Equal Area, Equidistant Cylindrical, Orthographic, Equal Earth, Mollweide, Robinson, Sinusoidal, Natural Earth,
    /// Winkel Tripel, Aitoff, Hammer, Eckert IV and VI, Gnomonic, Vertical Perspective (spherical), Miller Cylindrical
    /// and PROJ's Geostationary Satellite, without datum shifts, in any linear unit and from any prime meridian.
    /// Coordinates are (easting, northing) / (longitude, latitude) whatever the axis order; those of a CRS that counts
    /// to the west or south are negated.
    pub projjson: String,
    /// `[min_x, min_y, max_x, max_y]` in CRS units (degrees for longlat): what is drawn at bearing 0.
    pub bbox: [f64; 4],
    /// Degrees the view is turned around the center of `bbox`, like a Mercator camera's: the
    /// direction that many degrees clockwise from the CRS's y axis is up.
    pub bearing: f64,
    /// CSS pixels; the output is `round(width*pixel_ratio)` × `round(height*pixel_ratio)`. An aspect ratio other
    /// than that of `bbox` stretches shapes, but not line widths, circles, labels, icons and patterns; the zoom
    /// is that of the geometric mean of the two scales.
    pub width: u32,
    pub height: u32,
    pub pixel_ratio: f64,
    /// CSS pixels rendered around the view before cropping to the requested output size.
    pub margin: u32,
    /// The view is one tile of a grid of equal, unrotated views (set by [`ProjectedView::tile`]):
    /// labels are placed so that the tiles join (see [`View::tiled`]).
    pub tiled: bool,
}

/// The tile grid of a CRS, which a CRS does not have by itself: tiles z/x/y (x east, y south) for
/// [`ProjectedView::tile`], and the scale of [`ProjectedView::camera`]'s zoom.
#[derive(Debug, Clone, PartialEq)]
pub enum TileMatrixSet {
    /// MapLibre GL JS's (`addProjection`): tile 0/0/0 is the square of side `extent_at_zoom0` whose
    /// top-left corner is `origin` (min x, max y), and each zoom splits every tile in four.
    Quad { origin: [f64; 2], extent_at_zoom0: f64 },
    /// OGC's 2D TileMatrixSet: a matrix of tiles for each zoom level, `z` its index.
    Matrices(Vec<TileMatrix>),
}

/// A zoom level of an OGC 2D TileMatrixSet, in (easting, northing) whatever the CRS's axis order.
#[derive(Debug, Clone, PartialEq)]
pub struct TileMatrix {
    /// The corner of the matrix that rows and columns count from.
    pub origin: [f64; 2],
    /// Rows count up from the bottom-left corner (OGC's `cornerOfOrigin: "bottomLeft"`) instead of
    /// down from the top-left one.
    pub bottom_left: bool,
    /// CRS units per pixel.
    pub cell_size: f64,
    pub tile_width: u32,
    pub tile_height: u32,
    pub matrix_width: u32,
    pub matrix_height: u32,
}

impl TileMatrixSet {
    /// JSON of either form: `{"origin": [x, y], "extentAtZoom0": e}` (GL JS), or an OGC 2D
    /// TileMatrixSet (its `tileMatrices`; `cellSize`, `pointOfOrigin`, `tileWidth`, `tileHeight`,
    /// `matrixWidth`, `matrixHeight` and `cornerOfOrigin` are read). OGC points of origin are in
    /// the CRS's axis order: `orderedAxes` when it names them (Lat/Lon, N/E), else `projjson`'s.
    pub fn parse(json: &str, projjson: &str) -> Result<TileMatrixSet, Error> {
        let bad = |m: &str| Error::Unsupported(format!("tile matrix set: {m}"));
        let j: J = json.parse().map_err(|e: serde_json::Error| bad(&e.to_string()))?;
        let num = |v: &J, name: &str| {
            v[name].as_f64().filter(|v| v.is_finite()).ok_or_else(|| bad(&format!("{name} must be a finite number")))
        };
        let point =
            |v: &J, name: &str| match v[name].as_array().map(|a| a.iter().map(J::as_f64).collect::<Option<Vec<_>>>()) {
                Some(Some(p)) if p.len() == 2 && p.iter().all(|v| v.is_finite()) => Ok([p[0], p[1]]),
                _ => Err(bad(&format!("{name} must be two finite numbers"))),
            };
        let Some(matrices) = j.get("tileMatrices") else {
            let extent_at_zoom0 = num(&j, "extentAtZoom0")?;
            if extent_at_zoom0 <= 0.0 {
                return Err(bad("extentAtZoom0 must be positive"));
            }
            return Ok(TileMatrixSet::Quad { origin: point(&j, "origin")?, extent_at_zoom0 });
        };
        let northing_first = match j["orderedAxes"][0].as_str().map(str::to_ascii_lowercase).as_deref() {
            Some("lat" | "latitude" | "n" | "northing") => true,
            Some("lon" | "long" | "longitude" | "e" | "easting") => false,
            _ => {
                let crs: J = projjson.parse().unwrap_or_default();
                matches!(crs["coordinate_system"]["axis"][0]["direction"].as_str(), Some("north" | "south"))
            }
        };
        let size = |m: &J, name: &str| {
            m[name]
                .as_u64()
                .filter(|&v| v >= 1 && v <= u32::MAX as u64)
                .map(|v| v as u32)
                .ok_or_else(|| bad(&format!("{name} must be a positive integer")))
        };
        let matrices = matrices
            .as_array()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| bad("tileMatrices must be a non-empty array"))?;
        let matrices = matrices
            .iter()
            .map(|m| {
                if m.get("variableMatrixWidths").is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty())) {
                    return Err(bad("variableMatrixWidths are not supported"));
                }
                let cell_size = num(m, "cellSize")?;
                if cell_size <= 0.0 {
                    return Err(bad("cellSize must be positive"));
                }
                let [a, b] = point(m, "pointOfOrigin")?;
                Ok(TileMatrix {
                    origin: if northing_first { [b, a] } else { [a, b] },
                    bottom_left: match m["cornerOfOrigin"].as_str() {
                        None | Some("topLeft") => false,
                        Some("bottomLeft") => true,
                        Some(c) => return Err(bad(&format!("cornerOfOrigin {c:?}"))),
                    },
                    cell_size,
                    tile_width: size(m, "tileWidth")?,
                    tile_height: size(m, "tileHeight")?,
                    matrix_width: size(m, "matrixWidth")?,
                    matrix_height: size(m, "matrixHeight")?,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(TileMatrixSet::Matrices(matrices))
    }

    /// The box of tile `z/x/y` in CRS units, and its height over its width.
    pub fn tile(&self, z: u32, x: u32, y: u32) -> Result<([f64; 4], f64), Error> {
        let outside = || Error::Unsupported(format!("tile {z}/{x}/{y} is not of the grid"));
        match self {
            TileMatrixSet::Quad { origin, extent_at_zoom0 } => {
                if z > 30 || x >> z != 0 || y >> z != 0 {
                    return Err(outside());
                }
                let s = extent_at_zoom0 / (1u64 << z) as f64;
                let (min_x, max_y) = (origin[0] + x as f64 * s, origin[1] - y as f64 * s);
                Ok(([min_x, max_y - s, min_x + s, max_y], 1.0))
            }
            TileMatrixSet::Matrices(levels) => {
                let m =
                    levels.get(z as usize).filter(|m| x < m.matrix_width && y < m.matrix_height).ok_or_else(outside)?;
                let (w, h) = (m.cell_size * m.tile_width as f64, m.cell_size * m.tile_height as f64);
                let min_x = m.origin[0] + x as f64 * w;
                let min_y = if m.bottom_left { m.origin[1] + y as f64 * h } else { m.origin[1] - (y + 1) as f64 * h };
                Ok(([min_x, min_y, min_x + w, min_y + h], h / w))
            }
        }
    }

    /// CRS units of a CSS pixel of [`ProjectedView::camera`] at zoom 0, where a tile of the first
    /// level is 512 CSS pixels wide (tile 0/0/0 of GL JS's grid).
    pub fn unit_at_zoom0(&self) -> f64 {
        match self {
            TileMatrixSet::Quad { extent_at_zoom0, .. } => extent_at_zoom0 / 512.0,
            TileMatrixSet::Matrices(levels) => levels[0].cell_size * levels[0].tile_width as f64 / 512.0,
        }
    }
}

impl ProjectedView {
    /// `bbox` in an image of its aspect ratio, `size` CSS pixels on the long side (at least one on
    /// the short side). An empty or infinite `bbox` is left for `set_projected_view` to reject.
    pub fn fit(projjson: &str, bbox: [f64; 4], size: u32, pixel_ratio: f64, margin: u32) -> Self {
        let (dx, dy) = (bbox[2] - bbox[0], bbox[3] - bbox[1]);
        let scale = size as f64 / dx.max(dy);
        let side = |d: f64| ((d * scale).round() as u32).max(size.min(1));
        ProjectedView {
            projjson: projjson.to_owned(),
            bbox,
            bearing: 0.0,
            width: side(dx),
            height: side(dy),
            pixel_ratio,
            margin,
            tiled: false,
        }
    }

    /// Tile `z/x/y` of `grid`, `tile_size` CSS pixels wide (and as high as the tile's aspect ratio
    /// makes it; square in GL JS's grid) (cf. [`View::tile`]).
    pub fn tile(projjson: &str, grid: &TileMatrixSet, z: u32, x: u32, y: u32, tile_size: u32) -> Result<Self, Error> {
        let (bbox, aspect) = grid.tile(z, x, y)?;
        Ok(ProjectedView {
            projjson: projjson.to_owned(),
            bbox,
            bearing: 0.0,
            width: tile_size,
            height: ((tile_size as f64 * aspect).round() as u32).max(1),
            pixel_ratio: 1.0,
            margin: 0,
            tiled: true,
        })
    }

    /// MapLibre GL JS's camera in the CRS on `grid`: `view.center` (lng/lat) in the middle, a tile of
    /// the grid's first level (tile 0/0/0 of GL JS's) 512 CSS pixels wide at zoom 0, turned around the
    /// center by `view.bearing`.
    pub fn camera(projjson: &str, grid: &TileMatrixSet, view: &View) -> Result<Self, Error> {
        let [x, y] = Projection::parse(projjson)?.forward(view.center[0], view.center[1]);
        if !(x.is_finite() && y.is_finite()) {
            return Err(Error::Unsupported(format!("center {:?} is outside the CRS", view.center)));
        }
        // CRS units per CSS pixel.
        let unit = grid.unit_at_zoom0() / 2f64.powf(view.zoom);
        let (w, h) = (view.width as f64 / 2.0 * unit, view.height as f64 / 2.0 * unit);
        Ok(ProjectedView {
            projjson: projjson.to_owned(),
            // The box at bearing 0, which the view turns around its center.
            bbox: [x - w, y - h, x + w, y + h],
            bearing: view.bearing,
            width: view.width,
            height: view.height,
            pixel_ratio: view.pixel_ratio,
            margin: view.margin,
            tiled: false,
        })
    }
}

/// Pure-globe parameters plus the affine map from CRS CSS pixels to inner output device pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GlobeScreenMesh {
    pub(crate) globe: crate::projection::GlobeMeshParams,
    pub(crate) origin: [f64; 2],
    pub(crate) axis_x: [f64; 2],
    pub(crate) axis_y: [f64; 2],
}

/// See [`Warp::pixel_grid`]: the grid position of output pixel (0, 0), and the (sin, cos) of a bearing.
pub type PixelGrid = ([f64; 2], Option<(f64, f64)>);

/// Largest output side, margins included, in device pixels (bounds the per-pixel buffers).
const MAX_SIZE: usize = 16384;

/// Mesh spacing in output device pixels: the Mercator position of each output pixel is
/// interpolated bilinearly between exactly inverse-projected nodes.
const GRID: usize = 8;

/// Bound of the Mercator picture's area, in output areas.
const MAX_PICTURE_AREA: f64 = 16.0;

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

// Only cells where interpolation fails need exact pixel centers. Keep both the
// index and payload bounded even when the projection covers a large output.
const MAX_EXACT_CELLS: usize = 512;
const MAX_EXACT_SLOTS: usize = 8192;
const _: () = assert!(GRID * GRID <= u64::BITS as usize);

#[derive(Debug, Default)]
struct ExactPixels {
    slots: OnceCell<Vec<OnceCell<Box<ExactCell>>>>,
    count: Cell<usize>,
}

#[derive(Debug, Default)]
struct ExactCell {
    key: usize,
    valid: Cell<u64>,
    points: [[Cell<[f64; 2]>; GRID]; GRID],
}

impl ExactPixels {
    fn cell(&self, key: usize, nodes: usize) -> Option<&ExactCell> {
        let slots = self.slots.get_or_init(|| (0..nodes.min(MAX_EXACT_SLOTS)).map(|_| OnceCell::new()).collect());
        let slot = slots.get(key % MAX_EXACT_SLOTS)?;
        Some(match slot.get() {
            Some(cell) if cell.key == key => cell,
            None if self.count.get() < MAX_EXACT_CELLS => slot.get_or_init(|| {
                self.count.set(self.count.get() + 1);
                Box::new(ExactCell { key, ..Default::default() })
            }),
            _ => return None,
        })
    }
}

impl ExactCell {
    #[inline]
    fn sample(cell: Option<&Self>, x: usize, y: usize, compute: impl FnOnce() -> [f64; 2]) -> [f64; 2] {
        let Some(cell) = cell else { return compute() };
        // A NaN outside the projection is also a reusable answer.
        let bit = 1 << ((y % GRID) * GRID + x % GRID);
        let point = &cell.points[y % GRID][x % GRID];
        let valid = cell.valid.get();
        if valid & bit == 0 {
            point.set(compute());
            cell.valid.set(valid | bit);
        }
        point.get()
    }
}

/// A projected view's mapping to and from the Web Mercator render.
#[derive(Debug)]
pub struct Warp {
    proj: Rc<Projection>,
    /// A hash of the CRS (its PROJJSON), for caches of what depends on the projection alone.
    pub crs_key: u64,
    bbox: [f64; 4],
    /// (sin, cos) of the turn of a bearing, from the pixels of `bbox` to the output's (as
    /// `Transform`'s for a Mercator camera).
    turn: Option<(f64, f64)>,
    /// Rendered size in device pixels, margins included.
    pub size: [usize; 2],
    /// Full padded size in device pixels (`bbox`, `turn` and `nodes` use this grid).
    full_size: [usize; 2],
    /// Device pixel offset of `(0, 0)` within `full_size` when drawing an output-sized view.
    offset: usize,
    /// Rendered size in CSS pixels.
    pub css_size: [f64; 2],
    /// Device pixels cropped from each side of the rendered image.
    pub margin: usize,
    /// Mercator coordinates (world = 1, unwrapped around the reference point) of the mesh nodes,
    /// row-major; NaN outside the projection's domain. Empty when the whole view is outside.
    nodes: Rc<Vec<[f64; 2]>>,
    exact: Rc<ExactPixels>,
    cols: usize,
    /// Longitudes are unwrapped to within 180° of this one.
    reference_lng: f64,
    /// Mercator x (world = 1) of the projection's central meridian; `None` for longlat.
    central_x: Option<f64>,
    /// Whether a point and its copy a world away project to the same place (azimuthal projections).
    folds: bool,
    /// True when every output pixel has a finite Mercator x.
    pub all_valid: bool,
    rows: Rc<crate::projection::LatitudeCache>,
    pub(crate) grids: Rc<crate::render::SmoothGrids>,
    /// `inner_world_box`, computed once.
    inner: std::cell::OnceCell<Option<[f64; 4]>>,
    /// Device pixels per CSS pixel of the output.
    pub pixel_ratio: f64,
    /// Device pixels per CSS pixel of the Mercator picture (rasters and DEMs): the output's, or
    /// less where the picture would otherwise exceed `MAX_PICTURE_AREA` times the output.
    pub picture_ratio: f64,
    /// True for MapLibre GL JS's globe / vertical-perspective projection (with polar caps and
    /// style-native zoom), false for PROJJSON `ProjectedView`.
    globe: bool,
    /// `globeness` in `(0, 1]` when `globe` is true, else `0.0`.
    globeness: f64,
    /// `cos(min(|center.lat|, MAX_LAT))` when `globe` is true, else `1.0`.
    planet_scale: f64,
    /// Screen device pixel of the north/south pole when visible on a globe (`globeness > 0.98`).
    north_pole: Option<[f64; 2]>,
    south_pole: Option<[f64; 2]>,
    /// Whether a PROJJSON view shows the map past Mercator's north/south limit, up to the pole.
    /// Not where the projection puts the pole at infinity. False on a globe, which has its own caps.
    caps: [bool; 2],
    /// `Limb::new`, computed once and shared across `without_margin`.
    limb: Rc<std::cell::OnceCell<Option<Limb>>>,
    // The padded and compact views share the projection but have different pixel indices.
    coverage: Rc<[std::cell::OnceCell<Vec<std::ops::Range<usize>>>; 2]>,
    /// Boundary pixels (`0 < cov < 1`) along non-globe projection domain edges for subpixel AA.
    boundary_aa: Rc<[std::cell::OnceCell<Vec<BoundaryPixel>>; 2]>,
}

/// How far past Mercator's edge (world = 1) a polar cap reaches: within millimeters of the pole.
const POLE: f64 = 3.0;

/// Whether `Warp::merc` clamped this y into a polar cap.
fn in_cap(y: f64) -> bool {
    y <= 1e-9 || y >= 1.0 - 2e-9
}

/// `densify` for a ring with polar caps. Past Mercator's edge, equal steps of y would be far too many:
/// cut those segments at whole degrees instead, and further only where they bend.
fn densify_capped(
    ring: &[[f64; 2]],
    densify: &impl Fn(&[[f64; 2]]) -> Vec<[f64; 2]>,
    project: impl Fn([f64; 2]) -> [f64; 2],
    tol: f64,
) -> Vec<[f64; 2]> {
    let cuts = [0.0, 86.0, 87.0, 88.0, 89.0, 89.9].map(|lat| if lat == 0.0 { 0.0 } else { tile::mercator_y(lat) });
    let mut out: Vec<[f64; 2]> = ring.first().copied().into_iter().collect();
    for &[a, b] in ring.array_windows::<2>() {
        let mut ts: Vec<f64> = cuts
            .iter()
            .flat_map(|&y| [y, 1.0 - y])
            .map(|y| (y - a[1]) / (b[1] - a[1]))
            .filter(|t| *t > 0.0 && *t < 1.0)
            .collect();
        ts.sort_unstable_by(f64::total_cmp);
        let mut prev = a;
        for t in ts.into_iter().chain([1.0]) {
            let next = if t == 1.0 { b } else { [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t] };
            let middle = (prev[1] + next[1]) / 2.0;
            let points = if (0.0..=1.0).contains(&middle) {
                densify(&[prev, next])
            } else {
                crate::render::densify(&[prev, next], f64::INFINITY, tol, &project)
            };
            out.extend_from_slice(&points[1..]);
            prev = next;
        }
    }
    out
}

/// One pixel straddling a non-globe projection's domain boundary (`1..=15` of 16 subpixel samples).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BoundaryPixel {
    idx: usize,
    neighbor: Option<usize>,
    cov16: u8,
    center_inside: bool,
}

/// The outline of MapLibre GL JS's tile mesh along a globe's horizon (`Projection::globe_limb_mesh`),
/// in device pixels of `full_size`, as `Warp::merc` takes them.
#[derive(Debug)]
struct Limb {
    center: [f64; 2],
    /// Squared radius within which every point is on the mesh.
    inner: f64,
    /// The triangles by their direction from `center`, and those too wide for that.
    sectors: Vec<Vec<[[f64; 2]; 3]>>,
    wide: Vec<[[f64; 2]; 3]>,
}

impl Limb {
    fn new(warp: &Warp) -> Option<Limb> {
        let to_pixel = |p: [f64; 2]| warp.crs_to_full_pixel(p);
        let center = to_pixel([0.0, 0.0]);
        let radius = |r: f64| {
            let p = to_pixel([r, 0.0]);
            (p[0] - center[0]).hypot(p[1] - center[1])
        };
        // Nothing to cut when the mesh covers the full view (and the nodes around it).
        let far = [0.0, warp.full_size[0] as f64]
            .into_iter()
            .flat_map(|x| [0.0, warp.full_size[1] as f64].map(|y| (x - center[0]).hypot(y - center[1])))
            .fold(0.0, f64::max)
            + 2.0 * GRID as f64;
        let (triangles, inner) = warp.proj.globe_limb_mesh(|inner| radius(inner) > far)?;
        let count = 512;
        let mut limb =
            Limb { center, inner: radius(inner).powi(2), sectors: vec![Vec::new(); count], wide: Vec::new() };
        for t in triangles {
            let t = t.map(to_pixel);
            if (t[1][0] - t[0][0]) * (t[2][1] - t[0][1]) == (t[1][1] - t[0][1]) * (t[2][0] - t[0][0]) {
                continue;
            }
            let angle = |p: [f64; 2]| (p[1] - center[1]).atan2(p[0] - center[0]);
            let first = angle(t[0]);
            let (mut lo, mut hi) = (0.0f64, 0.0f64);
            for p in &t[1..] {
                let turn =
                    (angle(*p) - first + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
                (lo, hi) = (lo.min(turn), hi.max(turn));
            }
            if !(hi - lo < std::f64::consts::FRAC_PI_2) {
                limb.wide.push(t);
                continue;
            }
            let (a, b) = (limb.sector(first + lo) + count - 1, limb.sector(first + hi) + count + 1);
            let b = if b < a { b + count } else { b };
            for i in a..=b {
                limb.sectors[i % count].push(t);
            }
        }
        Some(limb)
    }

    fn sector(&self, angle: f64) -> usize {
        let n = self.sectors.len();
        ((angle.rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU * n as f64) as usize).min(n - 1)
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        let (dx, dy) = (x - self.center[0], y - self.center[1]);
        if dx * dx + dy * dy < self.inner {
            return true;
        }
        let inside = |t: &[[f64; 2]; 3]| {
            let side = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
            let s = [side(t[0], t[1]), side(t[1], t[2]), side(t[2], t[0])];
            s.iter().all(|&v| v >= 0.0) || s.iter().all(|&v| v <= 0.0)
        };
        self.sectors[self.sector(dy.atan2(dx))].iter().chain(&self.wide).any(inside)
    }
}

/// Where a view puts CRS coordinates in its output.
#[derive(Clone, Copy)]
pub(crate) struct ScreenFrame {
    crs_key: u64,
    turn: Option<(f64, f64)>,
    /// CRS units.
    pixel: [f64; 2],
    /// Output pixel of the CRS's origin.
    origin: [f64; 2],
}

impl Warp {
    /// Whether this warp renders MapLibre's globe / vertical-perspective projection.
    pub fn is_globe(&self) -> bool {
        self.globe
    }

    /// Hash of everything `project_screen` reads from this warp (projection, camera, size, margin, bearing).
    pub(crate) fn screen_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        self.crs_key.hash(&mut h);
        for v in self.bbox {
            v.to_bits().hash(&mut h);
        }
        self.turn.map(|(s, c)| (s.to_bits(), c.to_bits())).hash(&mut h);
        self.full_size.hash(&mut h);
        self.offset.hash(&mut h);
        h.finish()
    }

    /// `Projection::one_to_one`, never of a globe.
    pub(crate) fn one_to_one(&self) -> bool {
        self.proj.one_to_one()
    }

    pub(crate) fn orthographic_sphere(&self) -> Option<(f64, [f64; 2])> {
        Some((self.proj.orthographic_sphere_radius()?, self.proj.center()))
    }

    /// How far (output pixels) what `project_screen` returned for `from` moves in this view, if only
    /// the view's position in the CRS changed, and the frame to compare the next view with.
    pub(crate) fn moved_from(&self, from: &ScreenFrame) -> Option<([f64; 2], ScreenFrame)> {
        let to = self.screen_frame()?;
        // The size of a pixel comes from the bounding box, whose rounding changes as it moves. Keep
        // comparing with the first one, so that a slow zoom does not add up.
        let world_px = self.proj.units_per_turn() / to.pixel[0].min(to.pixel[1]);
        let same = |k: usize| (to.pixel[k] / from.pixel[k] - 1.0).abs() * world_px < 1e-3;
        (to.crs_key == from.crs_key && to.turn == from.turn && same(0) && same(1)).then(|| {
            let d = [to.origin[0] - from.origin[0], to.origin[1] - from.origin[1]];
            (d, ScreenFrame { pixel: from.pixel, ..to })
        })
    }

    /// `None` where geometry is cut depending on the camera: at a globe's limb, or (`fill_limit`)
    /// around the output.
    pub(crate) fn screen_frame(&self) -> Option<ScreenFrame> {
        if self.globe || self.proj.edge_at_infinity() || self.is_empty() {
            return None;
        }
        let b = self.bbox;
        Some(ScreenFrame {
            crs_key: self.crs_key,
            turn: self.turn,
            pixel: [(b[2] - b[0]) / self.full_size[0] as f64, (b[3] - b[1]) / self.full_size[1] as f64],
            origin: self.crs_to_screen([0.0; 2]),
        })
    }

    /// `globeness` in `(0, 1]` for a globe warp, or `0.0` for PROJJSON projected views.
    pub fn globeness(&self) -> f64 {
        self.globeness
    }

    /// Squared CRS radius within which any Mercator segment of world length at most
    /// `max_world_dist` with both endpoints inside is guaranteed visible on a pure globe.
    pub(crate) fn globe_safe_radius_sq(&self, max_world_dist: f64) -> f64 {
        self.proj.globe_safe_radius_sq(max_world_dist)
    }

    /// `planetScaleAtLatitude(center.lat)` for a globe warp, or `1.0` otherwise.
    pub fn planet_scale(&self) -> f64 {
        self.planet_scale
    }

    /// Perspective scale factor `camera_to_center / clip_w` at Mercator world point `p` (world = 1).
    pub fn globe_perspective_scale(&self, p: [f64; 2]) -> f64 {
        self.proj.globe_perspective_scale(p[0] * 360.0 - 180.0, tile::mercator_lat(p[1]))
    }

    /// `getPitchedTextCorrection` (`planetScaleAtLatitude(center.lat) / cos(lat)` blended by `globeness`).
    pub fn globe_pitched_correction(&self, p: [f64; 2]) -> f64 {
        let cos_lat = tile::mercator_lat(p[1]).to_radians().cos().max(1e-6);
        (1.0 - self.globeness) + self.globeness * (self.planet_scale / cos_lat)
    }

    /// `(dist_ratio, occluded, pitched_correction)` at Mercator world point `p` (world = 1) in one pass.
    pub fn globe_perspective_info(&self, p: [f64; 2]) -> (f64, bool, f64) {
        let in_meridian = !self.central_x.is_some_and(|c| (p[0] - c).abs() > 0.5);
        let (dist_ratio, in_front, cos_lat) = self.proj.globe_perspective_info(p[0] * 360.0 - 180.0, p[1], &self.rows);
        let corr = (1.0 - self.globeness) + self.globeness * (self.planet_scale / cos_lat.max(1e-6));
        (dist_ratio, !(in_meridian && in_front), corr)
    }

    pub(crate) fn globe_symbol_vertex(&self, p: [f64; 2]) -> ([f64; 2], f32) {
        let (crs, scale) = self.proj.globe_symbol_vertex(p[0] * 360.0 - 180.0, p[1], &self.rows);
        (self.crs_to_screen(crs), scale as f32)
    }

    /// Project a pure-globe Mercator point `p` (world = 1) to output device pixels and report
    /// whether it is visible (`in_domain`), computing both in a single cached pass.
    pub fn globe_pure_project_screen(&self, p: [f64; 2]) -> ([f64; 2], bool) {
        let in_meridian = !self.central_x.is_some_and(|c| (p[0] - c).abs() > 0.5);
        let (crs, in_front) = self.proj.globe_pure_project_world_row(p[0] * 360.0 - 180.0, p[1], &self.rows);
        (self.crs_to_screen(crs), in_meridian && in_front && crs[0].is_finite())
    }

    pub(crate) fn pattern_grid(&self) -> Option<crate::projection::PatternGrid<'_>> {
        self.proj.pattern_grid()
    }

    /// Globe radius in CSS pixels (`0.0` for non-globe warps).
    pub fn globe_radius_px(&self) -> f64 {
        self.proj.globe_radius_px()
    }

    /// Pure-globe camera parameters and exact CRS-to-inner-pixel affine transform (`z < 3`).
    pub(crate) fn globe_screen_mesh(&self) -> Option<GlobeScreenMesh> {
        let globe = self.proj.globe_mesh_params()?;
        let m = self.margin as f64;
        let o = self.crs_to_screen([0.0, 0.0]);
        let px = self.crs_to_screen([1.0, 0.0]);
        let py = self.crs_to_screen([0.0, 1.0]);
        Some(GlobeScreenMesh {
            globe,
            origin: [o[0] - m, o[1] - m],
            axis_x: [px[0] - o[0], px[1] - o[1]],
            axis_y: [py[0] - o[0], py[1] - o[1]],
        })
    }

    /// Project a point rotated on the globe's surface tangent plane from Mercator `p` (world = 1)
    /// by `(ax, ay)` radians to output device pixels (`None` if behind the horizon).
    pub fn globe_rotate_to_screen(&self, p: [f64; 2], ax: f64, ay: f64) -> Option<[f64; 2]> {
        let crs = self.proj.globe_rotate_forward(p[0] * 360.0 - 180.0, tile::mercator_lat(p[1]), ax, ay);
        crs[0].is_finite().then(|| self.crs_to_screen(crs))
    }

    /// Clip-space `(x_clip, y_clip, w_clip)` and horizon signed distance for a tangent-plane point
    /// on the globe, for perspective-correct horizon clipping of subdivided quads.
    pub fn globe_rotate_clip(&self, p: [f64; 2], ax: f64, ay: f64) -> Option<([f64; 3], f64)> {
        self.proj.globe_rotate_clip(p[0] * 360.0 - 180.0, tile::mercator_lat(p[1]), ax, ay)
    }

    /// Convert clip-space `[x_clip, y_clip, w_clip]` from `globe_rotate_clip` to output device pixels.
    pub fn globe_clip_to_screen(&self, [xc, yc, wc]: [f64; 3]) -> [f64; 2] {
        self.crs_to_screen([xc / wc, yc / wc])
    }

    /// Screen device pixel of the north pole if visible on a globe.
    pub fn north_pole(&self) -> Option<[f64; 2]> {
        self.north_pole
    }

    /// Screen device pixel of the south pole if visible on a globe.
    pub fn south_pole(&self) -> Option<[f64; 2]> {
        self.south_pole
    }

    // The analytic projection also serves pointer and marker queries without
    // building or retaining the render mesh.
    pub(crate) fn globe_projection(view: &View, globeness: f64) -> (Projection, f64, f64, f64) {
        let zoom = view.zoom.max(tile::MIN_ZOOM);
        let world_size = 512.0 * 2f64.powf(zoom);
        // `planetScaleAtLatitude`: cosine clamped at Web Mercator's latitude limit.
        let planet_scale = view.center[1].abs().min(85.0511287798066).to_radians().cos();
        let radius_px = world_size / (2.0 * std::f64::consts::PI) / planet_scale;
        // GL JS default FOV `atan(3/4)` => `0.5 / tan(fov / 2) = 1.5`.
        let dist_px = 1.5 * view.height as f64;
        let proj = Projection::globe(view.center, radius_px, dist_px, world_size, globeness);
        (proj, radius_px, dist_px, planet_scale)
    }

    /// Globe / vertical-perspective warp for a MapLibre `View` at `globeness` in `(0, 1]`.
    pub fn new_globe(view: &View, globeness: f64) -> (Warp, Option<View>) {
        let zoom = view.zoom.max(tile::MIN_ZOOM);
        let (proj, radius_px, dist_px, planet_scale) = Self::globe_projection(view, globeness);
        let (hw, hh) = (view.width as f64 / 2.0, view.height as f64 / 2.0);
        let bbox = [-hw, -hh, hw, hh];
        let crs_key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            "__ml2drender_globe__".hash(&mut h);
            view.center[0].to_bits().hash(&mut h);
            view.center[1].to_bits().hash(&mut h);
            radius_px.to_bits().hash(&mut h);
            dist_px.to_bits().hash(&mut h);
            globeness.to_bits().hash(&mut h);
            h.finish()
        };
        let out = [
            (view.width as f64 * view.pixel_ratio).round().max(1.0) as usize,
            (view.height as f64 * view.pixel_ratio).round().max(1.0) as usize,
        ];
        let margin = (view.margin as f64 * view.pixel_ratio).round() as usize;
        let (mut warp, mercator) = Self::build(
            Rc::new(proj),
            crs_key,
            bbox,
            view.bearing,
            out,
            margin,
            view.pixel_ratio,
            Some(zoom),
            true,
            globeness,
        );
        warp.planet_scale = planet_scale;
        if globeness > 0.98 {
            let pole = |lat: f64| {
                let c = warp.proj.forward_continuous(view.center[0], lat);
                c[0].is_finite().then(|| warp.crs_to_screen(c))
            };
            let (north, south) = (pole(90.0), pole(-90.0));
            warp.north_pole = north;
            warp.south_pole = south;
        }
        (warp, mercator)
    }

    /// The warp for `view` and the Mercator view to render for it, at the zoom of the view's CRS
    /// units per pixel, covering the whole output. No Mercator view when nothing
    /// of `view` is in the projection's domain (the output is then transparent).
    pub fn new(view: &ProjectedView) -> Result<(Warp, Option<View>), Error> {
        Self::for_camera(view, None)
    }

    // The caller compares the full PROJJSON before sharing CRS-dependent data.
    pub(crate) fn for_camera(view: &ProjectedView, previous: Option<&Warp>) -> Result<(Warp, Option<View>), Error> {
        let proj = match previous {
            Some(warp) => Rc::clone(&warp.proj),
            None => Rc::new(Projection::parse(&view.projjson)?),
        };
        let b = view.bbox;
        let out = [
            (view.width as f64 * view.pixel_ratio).round() as usize,
            (view.height as f64 * view.pixel_ratio).round() as usize,
        ];
        if !(b[2] > b[0] && b[3] > b[1]) || !b.iter().all(|v| v.is_finite()) || out[0] == 0 || out[1] == 0 {
            return Err(Error::Unsupported(format!("empty or infinite projected view {b:?}")));
        }
        if !view.bearing.is_finite() {
            return Err(Error::Unsupported("projected view without a finite bearing".into()));
        }
        let margin = (view.margin as f64 * view.pixel_ratio).round() as usize;
        if out.iter().any(|&n| n.saturating_add(margin.saturating_mul(2)) > MAX_SIZE) {
            return Err(Error::Unsupported(format!("projected view over {MAX_SIZE} device pixels wide or high")));
        }
        let crs_key = {
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            view.projjson.hash(&mut h);
            h.finish()
        };
        let (mut warp, camera) =
            Self::build(proj, crs_key, b, view.bearing, out, margin, view.pixel_ratio, None, false, 0.0);
        if let Some(previous) = previous {
            warp.rows = Rc::clone(&previous.rows);
            warp.grids = Rc::clone(&previous.grids);
        }
        Ok((warp, camera))
    }

    // Avoid retaining large, lazily populated edge and exact-pixel caches across requests.
    pub(crate) fn can_suspend(&self) -> bool {
        self.all_valid
            && self.nodes.capacity() <= 18_000
            && self.exact.slots.get().is_none()
            && self.coverage.iter().all(|c| c.get().is_none_or(|v| v.capacity() == 0))
            && self.boundary_aa.iter().all(|c| c.get().is_none_or(|v| v.capacity() == 0))
            && self.limb.get().is_none_or(Option::is_none)
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        proj: Rc<Projection>,
        crs_key: u64,
        b: [f64; 4],
        bearing: f64,
        out: [usize; 2],
        margin: usize,
        pixel_ratio: f64,
        fixed_zoom: Option<f64>,
        globe: bool,
        globeness: f64,
    ) -> (Warp, Option<View>) {
        // The Mercator camera's rotation (`Transform::new`), and the Mercator view below has it too.
        let (sin, cos) = (-bearing.to_radians()).sin_cos();
        let size = [out[0] + 2 * margin, out[1] + 2 * margin];
        let (ux, uy) = ((b[2] - b[0]) / out[0] as f64, (b[3] - b[1]) / out[1] as f64);
        let m = margin as f64;
        let b = [b[0] - m * ux, b[1] - m * uy, b[2] + m * ux, b[3] + m * uy];
        let (cols, rows) = (size[0].div_ceil(GRID) + 1, size[1].div_ceil(GRID) + 1);
        // The reference point longitudes are unwrapped around: the center or else, e.g. for a tile
        // on the edge of a world projection, the node nearest to it in the domain.
        let (cx, cy) = (size[0] as f64 / 2.0, size[1] as f64 / 2.0);
        let css_size = [size[0] as f64 / pixel_ratio, size[1] as f64 / pixel_ratio];
        let mut warp = Warp {
            proj,
            crs_key,
            bbox: b,
            turn: (bearing % 360.0 != 0.0).then_some((sin, cos)),
            size,
            full_size: size,
            offset: 0,
            css_size,
            margin,
            nodes: Rc::new(Vec::new()),
            exact: Default::default(),
            cols,
            reference_lng: 0.0,
            central_x: None,
            folds: false,
            all_valid: false,
            rows: Default::default(),
            grids: Default::default(),
            inner: Default::default(),
            pixel_ratio,
            picture_ratio: pixel_ratio,
            globe,
            globeness,
            planet_scale: 1.0,
            north_pole: None,
            limb: Default::default(),
            coverage: Default::default(),
            boundary_aa: Default::default(),
            south_pole: None,
            caps: [false; 2],
        };
        if !globe {
            warp.caps = [1.0, -1.0].map(|side| warp.proj.reaches_pole(side));
        }
        let in_domain = |x: f64, y: f64| warp.lnglat(x, y);
        // Find the closest grid node in the domain only if the center is outside it.
        let reference = in_domain(cx, cy).or_else(|| {
            let mut best: Option<(f64, [f64; 2])> = None;
            for j in 0..rows {
                for i in 0..cols {
                    let (x, y) = ((i * GRID) as f64, (j * GRID) as f64);
                    let dist = (x - cx).powi(2) + (y - cy).powi(2);
                    if best.is_none_or(|(b, _)| dist < b)
                        && let Some(ll) = in_domain(x, y)
                    {
                        best = Some((dist, ll));
                    }
                }
            }
            best.map(|(_, ll)| ll)
        });
        let Some([reference_lng, _]) = reference else {
            return (warp, None);
        };
        warp.reference_lng = reference_lng;
        // The central meridian itself (not a world copy of it): `world_to_screen` measures
        // longitudes from it.
        warp.central_x = warp.proj.central_meridian().map(tile::mercator_x);
        warp.folds = warp.central_x.is_some_and(|c| {
            (1..20).map(|i| i as f64 / 20.0).any(|y| {
                let [p, q, r] = [c, c + 1.0, c + 0.1].map(|x| warp.world_to_crs([x, y]));
                // `r` tells how large the map is.
                (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-6 * (p[0] - r[0]).hypot(p[1] - r[1])
            })
        });
        // The zoom styles are evaluated and tiles are chosen at: CRS units per pixel read as Web
        // Mercator at the equator (OGC scale denominators), so all tiles of a grid level share it
        // wherever they are. A local scale would change across the view and seam neighboring tiles.
        let zoom = fixed_zoom
            .unwrap_or_else(|| (warp.proj.units_per_turn() / (512.0 * (ux * uy).sqrt() * pixel_ratio)).log2())
            .max(tile::MIN_ZOOM);
        let merc = |x: f64, y: f64| warp.merc(x, y);
        // On smooth non-globe projected views, evaluate coarse 64px blocks first and bilinearly
        // fill interior 8px mesh nodes whenever all 5 midpoint probes agree within 0.005 device px.
        let nodes: Vec<[f64; 2]> = if !globe && cols >= 9 && rows >= 9 {
            const COARSE: usize = 8;
            let mut nodes = vec![[f64::NAN; 2]; cols * rows];
            let mut computed = vec![false; cols * rows];
            let px_per_world = 512.0 * 2f64.powf(zoom) * pixel_ratio;
            let tol2 = (0.005 / px_per_world).powi(2);
            let sample = |i: usize, j: usize, nodes: &mut [[f64; 2]], computed: &mut [bool]| -> [f64; 2] {
                let idx = j * cols + i;
                if !computed[idx] {
                    nodes[idx] = merc((i * GRID) as f64, (j * GRID) as f64);
                    computed[idx] = true;
                }
                nodes[idx]
            };
            let mut j0 = 0;
            while j0 < rows - 1 {
                let j1 = (j0 + COARSE).min(rows - 1);
                let mut i0 = 0;
                while i0 < cols - 1 {
                    let i1 = (i0 + COARSE).min(cols - 1);
                    let a = sample(i0, j0, &mut nodes, &mut computed);
                    let b = sample(i1, j0, &mut nodes, &mut computed);
                    let c = sample(i0, j1, &mut nodes, &mut computed);
                    let d = sample(i1, j1, &mut nodes, &mut computed);
                    let corners = [a, b, c, d];
                    let all_finite = corners.iter().all(|p| p[0].is_finite() && p[1].is_finite());
                    let mut fast = false;
                    if all_finite && i1 - i0 >= 2 && j1 - j0 >= 2 {
                        let x_min = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
                        let x_max = corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
                        let y_min = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
                        let y_max = corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
                        if x_max - x_min <= 0.125 && !warp.crosses_latitude_join(y_min, y_max) {
                            let im = (i0 + i1) / 2;
                            let jm = (j0 + j1) / 2;
                            let inv_di = 1.0 / (i1 - i0) as f64;
                            let inv_dj = 1.0 / (j1 - j0) as f64;
                            let bilerp = |i: usize, j: usize| -> [f64; 2] {
                                let fx = (i - i0) as f64 * inv_di;
                                let fy = (j - j0) as f64 * inv_dj;
                                [
                                    (a[0] * (1.0 - fx) + b[0] * fx) * (1.0 - fy) + (c[0] * (1.0 - fx) + d[0] * fx) * fy,
                                    (a[1] * (1.0 - fx) + b[1] * fx) * (1.0 - fy) + (c[1] * (1.0 - fx) + d[1] * fx) * fy,
                                ]
                            };
                            let probes = [(im, jm), (im, j0), (im, j1), (i0, jm), (i1, jm)];
                            fast = probes.into_iter().all(|(pi, pj)| {
                                let exact = sample(pi, pj, &mut nodes, &mut computed);
                                if !(exact[0].is_finite() && exact[1].is_finite()) {
                                    return false;
                                }
                                let approx = bilerp(pi, pj);
                                let dx = exact[0] - approx[0];
                                let dy = exact[1] - approx[1];
                                dx * dx + dy * dy <= tol2
                            });
                            if fast {
                                for j in j0..=j1 {
                                    let fy = (j - j0) as f64 * inv_dj;
                                    for i in i0..=i1 {
                                        let idx = j * cols + i;
                                        if !computed[idx] {
                                            let fx = (i - i0) as f64 * inv_di;
                                            nodes[idx] = [
                                                (a[0] * (1.0 - fx) + b[0] * fx) * (1.0 - fy)
                                                    + (c[0] * (1.0 - fx) + d[0] * fx) * fy,
                                                (a[1] * (1.0 - fx) + b[1] * fx) * (1.0 - fy)
                                                    + (c[1] * (1.0 - fx) + d[1] * fx) * fy,
                                            ];
                                            computed[idx] = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !fast {
                        for j in j0..=j1 {
                            for i in i0..=i1 {
                                sample(i, j, &mut nodes, &mut computed);
                            }
                        }
                    }
                    i0 = i1;
                }
                j0 = j1;
            }
            nodes
        } else {
            let mut nodes = Vec::with_capacity(rows * cols);
            for j in 0..rows {
                for i in 0..cols {
                    nodes.push(merc((i * GRID) as f64, (j * GRID) as f64));
                }
            }
            nodes
        };
        // The box of the pixels, which are what is read of the picture, along the axes of the Mercator
        // view, which has the view's bearing. Bilinear interpolation in a finite `linear_ok` cell
        // attains its rotated extrema at the cell's four corner pixels.
        warp.nodes = Rc::new(nodes);
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        let mut all_valid = true;
        let ref_x = tile::mercator_x(reference_lng);
        let cell_cols = size[0].div_ceil(GRID);
        let cell_rows = size[1].div_ceil(GRID);
        let globe_poles: [Option<[f64; 2]>; 2] = if warp.globe {
            [90.0, -90.0].map(|lat| {
                let c = warp.proj.forward_continuous(reference_lng, lat);
                c[0].is_finite().then(|| warp.crs_to_screen(c))
            })
        } else {
            [None, None]
        };
        let half_rows = warp.globe && globeness == 1. && bearing == 0. && warp.proj.center()[0].abs() <= 360.;
        let near_pole = |x_lo: usize, x_hi: usize, y_lo: usize, y_hi: usize| -> bool {
            let pad = GRID as f64;
            globe_poles.into_iter().flatten().any(|[px, py]| {
                px >= x_lo as f64 - pad
                    && px <= x_hi as f64 + 1.0 + pad
                    && py >= y_lo as f64 - pad
                    && py <= y_hi as f64 + 1.0 + pad
            })
        };
        let node_finite = |ni: usize, nj: usize| -> bool {
            let p = warp.nodes[nj * warp.cols + ni];
            p[0].is_finite() && p[1].is_finite()
        };
        for j in 0..cell_rows {
            let y_lo = j * GRID;
            let y_hi = ((j + 1) * GRID).min(size[1]) - 1;
            let fy0 = ((y_lo as f64 + 0.5) / GRID as f64).fract();
            let fy1 = ((y_hi as f64 + 0.5) / GRID as f64).fract();
            for i in 0..cell_cols {
                let x_lo = i * GRID;
                let x_hi = ((i + 1) * GRID).min(size[0]) - 1;
                let k = j * warp.cols + i;
                let [a, b, c, d] =
                    [warp.nodes[k], warp.nodes[k + 1], warp.nodes[k + warp.cols], warp.nodes[k + warp.cols + 1]];
                let xs = [a[0], b[0], c[0], d[0]];
                let ys = [a[1], b[1], c[1], d[1]];
                let all_finite = xs.iter().all(|v| v.is_finite()) && ys.iter().all(|v| v.is_finite());
                if all_finite {
                    let span = xs.iter().fold(f64::MIN, |s, &v| s.max(v)) - xs.iter().fold(f64::MAX, |s, &v| s.min(v));
                    let yspan = ys.iter().fold(f64::MIN, |s, &v| s.max(v)) - ys.iter().fold(f64::MAX, |s, &v| s.min(v));
                    let polar = warp.globe && ys.iter().any(|&v| v < 0.02 || v > 0.98);
                    let linear_ok = if warp.globe {
                        !polar && span <= 0.015 && yspan <= 0.015
                    } else {
                        span <= 0.5 && warp.interpolates(xs, ys)
                    };
                    if linear_ok {
                        let fx0 = ((x_lo as f64 + 0.5) / GRID as f64).fract();
                        let fx1 = ((x_hi as f64 + 0.5) / GRID as f64).fract();
                        for (fx, fy) in [(fx0, fy0), (fx1, fy0), (fx0, fy1), (fx1, fy1)] {
                            let mx =
                                (a[0] * (1.0 - fx) + b[0] * fx) * (1.0 - fy) + (c[0] * (1.0 - fx) + d[0] * fx) * fy;
                            let my =
                                (a[1] * (1.0 - fx) + b[1] * fx) * (1.0 - fy) + (c[1] * (1.0 - fx) + d[1] * fx) * fy;
                            let r = [mx * cos - my * sin, mx * sin + my * cos];
                            (x0, y0, x1, y1) = (x0.min(r[0]), y0.min(r[1]), x1.max(r[0]), y1.max(r[1]));
                        }
                        continue;
                    }
                    // On a globe, the visible disk is convex and the projection is a smooth local
                    // diffeomorphism away from poles and the antimeridian: an interior cell surrounded
                    // by finite neighbor nodes and away from the poles and antimeridian seam contains
                    // neither non-finite pixels nor global extrema of the rotated Mercator axes.
                    let interior = i > 0
                        && i + 1 < cell_cols
                        && j > 0
                        && j + 1 < cell_rows
                        && node_finite(i - 1, j)
                        && node_finite(i - 1, j + 1)
                        && node_finite(i + 2, j)
                        && node_finite(i + 2, j + 1)
                        && node_finite(i, j - 1)
                        && node_finite(i + 1, j - 1)
                        && node_finite(i, j + 2)
                        && node_finite(i + 1, j + 2);
                    let away_from_seam = span <= 0.5 && xs.iter().all(|&x| (x - ref_x).abs() < 0.45);
                    if warp.globe && interior && away_from_seam && !near_pole(x_lo, x_hi, y_lo, y_hi) {
                        continue;
                    }
                }
                if !xs.iter().any(|v| v.is_finite()) && !warp.cell_touches_globe(i, j) {
                    all_valid = false;
                    continue;
                }
                // This cell either failed the interpolation test or has a NaN
                // corner. Every pixel in it takes world_row's exact path.
                let cell = warp.exact.cell(k, warp.nodes.len());
                let sample = |x, y| ExactCell::sample(cell, x, y, || warp.merc(x as f64 + 0.5, y as f64 + 0.5));
                // On a north-up globe, inverse_vp's s increases with |a| at fixed b.
                // sin(latitude) is affine in s. Longitude relative to the center is
                // atan2(a, (P/s - 1) cos(phi0) - b sin(phi0)). Its second argument
                // decreases with |a| and stays positive inside a quarter turn.
                // Thus both coordinates are monotone on this half-row. Leave room
                // for rounding at the bounds and the quarter turn. The limb mask
                // may still hide pixels, so only skip once all_valid is settled.
                let monotone = half_rows && !all_valid && (x_lo as f64 >= cx || (x_hi as f64) < cx);
                for y in y_lo..=y_hi {
                    if monotone {
                        let inside = |[x, y]: [f64; 2]| {
                            (x - ref_x).abs() < 0.24 && x0 + 1e-8 < x && x < x1 - 1e-8 && y0 + 1e-8 < y && y < y1 - 1e-8
                        };
                        if inside(sample(x_lo, y)) && inside(sample(x_hi, y)) {
                            continue;
                        }
                    }
                    for x in x_lo..=x_hi {
                        let n = sample(x, y);
                        if !n[0].is_finite() {
                            all_valid = false;
                            continue;
                        }
                        let r = [n[0] * cos - n[1] * sin, n[0] * sin + n[1] * cos];
                        (x0, y0, x1, y1) = (x0.min(r[0]), y0.min(r[1]), x1.max(r[0]), y1.max(r[1]));
                    }
                }
            }
        }
        if !(x0 <= x1 && y0 <= y1) {
            warp.nodes = Rc::new(Vec::new());
            warp.all_valid = false;
            return (warp, None);
        }
        warp.all_valid = all_valid;
        let (w, h) = ((x1 - x0) * 512.0 * 2f64.powf(zoom), (y1 - y0) * 512.0 * 2f64.powf(zoom));
        // ponytail: one picture resolution for the whole view; far from the center (e.g. continental
        // or polar views) it is resampled up or down. Coarser instead of a lower zoom where it is
        // large, so the zoom (and the vector tiles) stay the grid level's.
        let max_area = MAX_PICTURE_AREA * css_size[0] * css_size[1];
        let area = w * h;
        let scale = if area > max_area { (max_area / area).sqrt() } else { 1.0 };
        if !(w.is_finite() && h.is_finite() && scale > 0.0 && scale.is_finite()) {
            warp.nodes = Rc::new(Vec::new());
            warp.all_valid = false;
            return (warp, None);
        }
        warp.picture_ratio = pixel_ratio * scale;
        // A pixel of padding on each side for bilinear sampling (at least one of the picture's).
        let pad = ((1.0 / scale).ceil() as u32).saturating_mul(2);
        let (rx, ry) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (mx, my) = (rx * cos + ry * sin, ry * cos - rx * sin);
        let mercator = View {
            center: [mx * 360.0 - 180.0, tile::mercator_lat(my)],
            zoom,
            bearing,
            width: (w.ceil() as u32).saturating_add(pad),
            height: (h.ceil() as u32).saturating_add(pad),
            pixel_ratio,
            margin: 0,
            tiled: false,
        };
        (warp, Some(mercator))
    }

    /// An output-sized view of this warp with the margin stripped, sharing the projection and
    /// mesh nodes so every pixel inside the output gets the exact same coordinates.
    pub fn without_margin(&self) -> Warp {
        let m = self.margin;
        let size = [self.size[0] - 2 * m, self.size[1] - 2 * m];
        Warp {
            proj: Rc::clone(&self.proj),
            crs_key: self.crs_key,
            bbox: self.bbox,
            turn: self.turn,
            size,
            full_size: self.full_size,
            offset: self.offset + m,
            css_size: [size[0] as f64 / self.pixel_ratio, size[1] as f64 / self.pixel_ratio],
            margin: 0,
            nodes: Rc::clone(&self.nodes),
            exact: Rc::clone(&self.exact),
            cols: self.cols,
            reference_lng: self.reference_lng,
            central_x: self.central_x,
            folds: self.folds,
            all_valid: self.all_valid,
            rows: Rc::clone(&self.rows),
            grids: Rc::clone(&self.grids),
            inner: Default::default(),
            limb: Rc::clone(&self.limb),
            coverage: Rc::clone(&self.coverage),
            boundary_aa: Rc::clone(&self.boundary_aa),
            pixel_ratio: self.pixel_ratio,
            picture_ratio: self.picture_ratio,
            globe: self.globe,
            globeness: self.globeness,
            planet_scale: self.planet_scale,
            north_pole: self.north_pole.map(|[x, y]| [x - m as f64, y - m as f64]),
            south_pole: self.south_pole.map(|[x, y]| [x - m as f64, y - m as f64]),
            caps: self.caps,
        }
    }

    /// A pixel position in the output at bearing 0 → in the output.
    fn turned(&self, p: [f64; 2]) -> [f64; 2] {
        let Some((s, c)) = self.turn else { return p };
        let (hx, hy) = (self.full_size[0] as f64 / 2.0, self.full_size[1] as f64 / 2.0);
        let (dx, dy) = (p[0] - hx, p[1] - hy);
        [dx * c - dy * s + hx, dx * s + dy * c + hy]
    }

    /// The inverse of `turned`.
    fn unturned(&self, p: [f64; 2]) -> [f64; 2] {
        let Some((s, c)) = self.turn else { return p };
        let (hx, hy) = (self.full_size[0] as f64 / 2.0, self.full_size[1] as f64 / 2.0);
        let (dx, dy) = (p[0] - hx, p[1] - hy);
        [dx * c + dy * s + hx, dy * c - dx * s + hy]
    }

    /// Longitude/latitude at an output pixel position, if Mercator or a polar cap has it.
    fn lnglat(&self, x: f64, y: f64) -> Option<[f64; 2]> {
        self.projected_lnglat(x, y).filter(|p| {
            let lat = p[1].abs();
            self.globe || lat <= tile::MAX_LAT || (lat <= 90.0 && self.caps[usize::from(p[1] < 0.0)])
        })
    }

    /// Longitude/latitude at an output pixel position, if the projection has it.
    fn projected_lnglat(&self, x: f64, y: f64) -> Option<[f64; 2]> {
        self.proj.inverse_approx(self.pixel_crs(x, y))
    }

    /// Whether the projection has a point at an output pixel position.
    fn on_projection(&self, x: f64, y: f64) -> bool {
        self.proj.has_inverse(self.pixel_crs(x, y))
    }

    fn pixel_crs(&self, x: f64, y: f64) -> [f64; 2] {
        let [x, y] = self.unturned([x, y]);
        let b = self.bbox;
        [b[0] + x / self.full_size[0] as f64 * (b[2] - b[0]), b[3] - y / self.full_size[1] as f64 * (b[3] - b[1])]
    }

    /// Mercator coordinates (world = 1) at an output pixel position; NaN where there are none.
    fn merc(&self, x: f64, y: f64) -> [f64; 2] {
        let Some([lng, lat]) = self.lnglat(x, y) else {
            return [f64::NAN; 2];
        };
        // On a globe, MapLibre GL JS draws no further than its tile mesh's outline.
        if self.globe && self.limb.get_or_init(|| Limb::new(self)).as_ref().is_some_and(|l| !l.contains(x, y)) {
            return [f64::NAN; 2];
        }
        let lng = self.reference_lng + (lng - self.reference_lng + 540.0).rem_euclid(360.0) - 180.0;
        // Polar caps read the last row of tiles.
        let my = tile::mercator_y(lat.clamp(-85.05112877980659, 85.05112877980659)).clamp(0.0, 1.0 - 1e-9);
        [tile::mercator_x(lng), my]
    }

    /// Whether a PROJJSON view shows nothing but a polar cap (at the nodes of its mesh).
    pub(crate) fn within_polar_cap(&self) -> bool {
        !self.globe && !self.is_empty() && self.nodes.iter().all(|p| p[1].is_nan() || in_cap(p[1]))
    }

    /// Whether nothing of the view is in the projection's domain.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Whether `crs_to_screen` has aspect ratio within 2× (so CRS chord-bend bounds hold on screen).
    pub(crate) fn bounded_aspect(&self) -> bool {
        let b = self.bbox;
        let ux = (b[2] - b[0]) / self.full_size[0] as f64;
        let uy = (b[3] - b[1]) / self.full_size[1] as f64;
        ux > 0.0 && uy > 0.0 && ux <= 2.0 * uy && uy <= 2.0 * ux
    }

    /// Whether the Mercator y interval contains a join between projection polynomials.
    pub(crate) fn crosses_latitude_join(&self, top: f64, bottom: f64) -> bool {
        self.proj
            .latitude_band_width()
            .is_some_and(|step| (tile::mercator_lat(bottom) / step).ceil() <= (tile::mercator_lat(top) / step).floor())
    }

    /// Mercator x of the projection's central meridian: drawn geometry is unwrapped to within
    /// 0.5 of it, where the projection is continuous. `None` for longlat (continuous anywhere).
    pub fn central_x(&self) -> Option<f64> {
        self.central_x
    }

    /// The part of a zoom 0 tile (x in tile units) to draw. Its buffer repeats the other side of the
    /// world, which a globe and azimuthal projections put in the same place. Up to the map's own cut
    /// the buffer is another copy's, and the tile masks clip it. `None` where nothing repeats.
    pub fn world_range(&self, tile: &crate::tile::RenderTile) -> Option<[f64; 2]> {
        use crate::render::EXTENT;
        if tile.canonical.z != 0 {
            None
        } else if self.is_globe() {
            Some([0.0, EXTENT])
        } else {
            self.central_x.filter(|_| self.folds).map(|c| [-0.5, 0.5].map(|d| (c + d - tile.wrap as f64) * EXTENT))
        }
    }

    /// Mercator x offsets (whole worlds) that bring the range `x0..x1` within 0.5 of the central
    /// meridian, where its geometry lands on the map; two for a range across the antimeridian.
    pub fn branch_shifts(&self, x0: f64, x1: f64) -> std::ops::RangeInclusive<i32> {
        match self.central_x {
            Some(c) => (c - 0.5 - x1).ceil() as i32..=(c + 0.5 - x0).floor() as i32,
            None => 0..=0,
        }
    }

    /// Whether a Mercator point (world = 1) is on the map: within 180° of the central meridian
    /// (not a world copy past the antimeridian) and projectable.
    pub fn in_domain(&self, p: [f64; 2]) -> bool {
        self.on_map(p).is_some()
    }

    /// `world_to_screen` of a Mercator point that is `in_domain`.
    pub fn on_map(&self, p: [f64; 2]) -> Option<[f64; 2]> {
        if self.central_x.is_some_and(|c| (p[0] - c).abs() > 0.5) {
            return None;
        }
        Some(self.world_to_screen(p)).filter(|s| s[0].is_finite())
    }

    /// The output's pixels in a grid of the CRS's own (x = CRS x, y = −CRS y, both in output device
    /// pixels): pixel `p` is at the origin returned plus `p`, first turned back by the (sin, cos)
    /// returned if the view has a bearing (`x·cos + y·sin`, `y·cos − x·sin`). Anything laid out on
    /// the grid (e.g. image patterns) lines up across views of the same resolution, such as
    /// neighboring tiles, and turns with the map.
    pub fn pixel_grid(&self) -> PixelGrid {
        let b = self.bbox;
        let (ux, uy) = ((b[2] - b[0]) / self.full_size[0] as f64, (b[3] - b[1]) / self.full_size[1] as f64);
        // Of the output at bearing 0, whose pixel `q` is the output's `turned(q)`.
        let origin = [b[0] / ux, -b[3] / uy];
        let o = self.offset as f64;
        let [x, y] = self.unturned([o, o]);
        ([origin[0] + x, origin[1] + y], self.turn)
    }

    /// Mercator (world = 1) → output device pixel. Longitudes are not folded: past the
    /// antimeridian, points land beyond the edge of the map.
    pub fn world_to_screen(&self, p: [f64; 2]) -> [f64; 2] {
        self.crs_to_screen(self.world_to_crs(p))
    }

    /// CRS units of a CSS pixel at `zoom`, as the view's zoom reads them (OGC scale denominators).
    pub fn css_pixel(&self, zoom: f64) -> f64 {
        self.proj.units_per_turn() / (512.0 * 2f64.powf(zoom))
    }

    /// `world_to_screen` of each point, in place. Supported projections process pairs on Wasm SIMD.
    pub fn world_to_screen_batch(&self, points: &mut [[f64; 2]]) {
        #[cfg(test)]
        crate::cache_profile::record(|c| c.projected_points += points.len());
        for p in points.iter_mut() {
            p[0] = p[0] * 360.0 - 180.0;
        }
        self.proj.project_world_rows(points, &self.rows);
        for p in points.iter_mut() {
            *p = self.crs_to_screen(*p);
        }
    }

    /// The world copy of a tile that is on the map, whatever `tile.wrap` is.
    pub(crate) fn tile_wrap(&self, tile: &crate::tile::RenderTile) -> f64 {
        let n = (1u64 << tile.canonical.z) as f64;
        self.central_x().map_or(0.0, |c| (c - (tile.canonical.x as f64 + 0.5) / n).round())
    }

    /// Mercator (world = 1) → CRS coordinates, unfolded like `world_to_screen`.
    pub fn world_to_crs(&self, p: [f64; 2]) -> [f64; 2] {
        #[cfg(test)]
        crate::cache_profile::record(|c| c.projected_points += 1);
        self.proj.project_world_row(p[0] * 360.0 - 180.0, p[1], &self.rows)
    }

    /// CRS coordinates → device pixel of `full_size`, as `Warp::merc` takes them.
    fn crs_to_full_pixel(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let b = self.bbox;
        self.turned([
            (x - b[0]) / (b[2] - b[0]) * self.full_size[0] as f64,
            (b[3] - y) / (b[3] - b[1]) * self.full_size[1] as f64,
        ])
    }

    /// CRS coordinates → output device pixel.
    pub(crate) fn crs_to_screen(&self, p: [f64; 2]) -> [f64; 2] {
        let [sx, sy] = self.crs_to_full_pixel(p);
        let o = self.offset as f64;
        [sx - o, sy - o]
    }

    /// Mercator coordinates (world = 1) of each output pixel center, row-major; NaN outside the
    /// projection's domain. Interpolated in the mesh; exact in cells on the domain's edge (e.g.
    /// a globe's limb), and NaN in cells with no corner in it.
    pub fn pixel_world(&self) -> impl Iterator<Item = [f64; 2]> + '_ {
        let [w, h] = self.size;
        let o = self.offset;
        (0..h).flat_map(move |y| self.world_row(y + o, o, o + w))
    }

    // A cell can straddle the limb even if all four corners miss the disk.
    // Use full-frame coordinates, including for a cropped warp.
    #[inline]
    fn cell_touches_globe(&self, i: usize, j: usize) -> bool {
        if !self.globe {
            return false;
        }
        let r = self.proj.globe_disk_radius_px() * self.pixel_ratio + 1.0;
        let distance = |cell: usize, size: usize| {
            let center = size as f64 / 2.0;
            center.clamp((cell * GRID) as f64, ((cell + 1) * GRID) as f64) - center
        };
        let dx = distance(i, self.full_size[0]);
        let dy = distance(j, self.full_size[1]);
        dx * dx + dy * dy <= r * r
    }

    /// Emit owned runs `(y, x0, x1, owner)` in increasing x order within each row.
    /// Missing coordinates have no owner (`u32::MAX`) and may skip lookup entirely.
    pub fn for_each_owner_run(
        &self,
        zoom: u8,
        mut lookup: impl FnMut([f64; 2]) -> u32,
        mut emit: impl FnMut(usize, usize, usize, u32),
    ) {
        let [w, h] = self.size;
        let o = self.offset;
        let n = (1u64 << zoom) as f64;
        let mut y = 0usize;
        while y < h {
            let fy = y + o;
            let rows = (GRID - fy % GRID).min(h - y);
            let row_cell = fy / GRID;
            // A strip of adjacent interior cells usually belongs to one tile.
            // Emit it once per row, keeping mixed cells on the exact path.
            let mut pending: Option<(usize, usize, u32)> = None;
            let flush = |(left, right, id), emit: &mut dyn FnMut(usize, usize, usize, u32)| {
                for j in 0..rows {
                    emit(y + j, left, right, id);
                }
            };
            for i in o / GRID..(o + w).div_ceil(GRID) {
                let k = row_cell * self.cols + i;
                let x = (i * GRID).saturating_sub(o);
                let right = ((i + 1) * GRID - o).min(w);
                let common = if self.is_empty() {
                    None
                } else {
                    let nodes =
                        [self.nodes[k], self.nodes[k + 1], self.nodes[k + self.cols], self.nodes[k + self.cols + 1]];
                    // world_row yields only missing coordinates throughout this cell.
                    if nodes.iter().all(|p| p[0].is_nan()) && !self.cell_touches_globe(i, row_cell) {
                        continue;
                    }
                    let a = nodes[0];
                    let guard = 32.0 * f64::EPSILON * a[0].abs().max(a[1].abs()).max(1.0);
                    let safe = nodes.iter().all(|p| {
                        (p[0] - a[0]).abs() < 0.25 - guard
                            && self.central_x.is_none_or(|c| (p[0] - c).abs() < 0.5 - guard)
                            && (0..2).all(|q| {
                                let delta = p[q] * n - (a[q] * n).floor();
                                let eps = guard * n;
                                delta > eps && delta < 1.0 - eps
                            })
                    });
                    safe.then(|| lookup(a))
                };
                if let Some((_, end, id)) = &mut pending
                    && *end == x
                    && common == Some(*id)
                {
                    *end = right;
                    continue;
                }
                if let Some(run) = pending.take() {
                    flush(run, &mut emit);
                }
                if let Some(id) = common {
                    if id != u32::MAX {
                        pending = Some((x, right, id));
                    }
                } else {
                    let (_, sample) = self.cell_sampler(i, row_cell);
                    for j in 0..rows {
                        let mut run_start = x;
                        let mut run_id = u32::MAX;
                        for cur in x..right {
                            let id = lookup(sample(cur + o, fy + j));
                            if id != run_id {
                                if run_id != u32::MAX && cur > run_start {
                                    emit(y + j, run_start, cur, run_id);
                                }
                                run_start = cur;
                                run_id = id;
                            }
                        }
                        if run_id != u32::MAX && right > run_start {
                            emit(y + j, run_start, right, run_id);
                        }
                    }
                }
            }
            if let Some(run) = pending {
                flush(run, &mut emit);
            }
            y += rows;
        }
    }

    /// Emit tile owners in row order, storing one strip of mesh cells.
    /// The lookup must depend only on tile coordinates at `zoom` or coarser.
    pub fn owners(&self, zoom: u8, mut lookup: impl FnMut([f64; 2]) -> u32) -> impl Iterator<Item = u32> {
        let [w, h] = self.size;
        let o = self.offset;
        let n = (1u64 << zoom) as f64;
        let mut block = vec![0u32; w * GRID];
        let mut band_start = 0usize;
        let mut band_end = 0usize;
        (0..w * h).map(move |idx| {
            let y = idx / w;
            if y >= band_end {
                band_start = y;
                let fy = y + o;
                let rows = (GRID - fy % GRID).min(h - y);
                band_end = y + rows;
                let row_cell = fy / GRID;
                for i in o / GRID..(o + w).div_ceil(GRID) {
                    let k = row_cell * self.cols + i;
                    let x = (i * GRID).saturating_sub(o);
                    let right = ((i + 1) * GRID - o).min(w);
                    let common = if self.is_empty() {
                        None
                    } else {
                        let nodes = [
                            self.nodes[k],
                            self.nodes[k + 1],
                            self.nodes[k + self.cols],
                            self.nodes[k + self.cols + 1],
                        ];
                        let a = nodes[0];
                        // Bilinear interpolation stays in the convex hull. Keep a guard
                        // band for rounding, and fall back at longitude cuts and any
                        // cell spanning half a world (where world_row uses exact samples).
                        // Keep each x within a quarter world of the first so the
                        // full span stays below half a world. Allow for rounding in
                        // both interpolation stages at the scale of these coordinates.
                        let guard = 32.0 * f64::EPSILON * a[0].abs().max(a[1].abs()).max(1.0);
                        let safe = nodes.iter().all(|p| {
                            (p[0] - a[0]).abs() < 0.25 - guard
                                && self.central_x.is_none_or(|c| (p[0] - c).abs() < 0.5 - guard)
                                && (0..2).all(|q| {
                                    let delta = p[q] * n - (a[q] * n).floor();
                                    let eps = guard * n;
                                    delta > eps && delta < 1.0 - eps
                                })
                        });
                        safe.then(|| lookup(a))
                    };
                    for j in 0..rows {
                        let part = &mut block[j * w + x..j * w + right];
                        if let Some(id) = common {
                            part.fill(id);
                        } else {
                            for (slot, m) in part.iter_mut().zip(self.world_row(fy + j, x + o, right + o)) {
                                *slot = lookup(m);
                            }
                        }
                    }
                }
            }
            block[(y - band_start) * w + idx % w]
        })
    }

    /// Cache only the occupied runs. A new camera creates a new Warp.
    pub(crate) fn globe_coverage(&self) -> &[std::ops::Range<usize>] {
        debug_assert_eq!(self.globeness, 1.0);
        self.coverage[usize::from(self.offset != 0)].get_or_init(|| {
            let [w, h] = self.size;
            let o = self.offset;
            let [fw, fh] = self.full_size.map(|v| v as f64);
            let [x0, y0, x1, y1] = self.bbox;
            let sx = fw / (x1 - x0);
            let sy = fh / (y1 - y0);
            let radius = self.proj.globe_disk_radius_px();
            let limb = self.limb.get_or_init(|| Limb::new(self));
            // Rounding the device dimensions can give the two axes different scales.
            // The inner disk must lie inside both the analytic and the mesh outline.
            let inside = (radius * sx.min(sy)).min(limb.as_ref().map_or(f64::INFINITY, |l| l.inner.sqrt()));
            // Four finite corners put the whole cell in the convex analytic disk.
            // Other cells use exact pixel centers if they touch the globe. Inside
            // both disks these are always visible. Pad one pixel for rounding.
            let guard = 1.;
            let inner = (inside.min(radius * self.pixel_ratio) - guard).max(0.);
            let outer = radius * sx.max(sy) + guard;
            let mut runs = Vec::with_capacity(h);
            for y in 0..h {
                let dy = (y + o) as f64 + 0.5 - fh / 2.;
                if dy.abs() >= outer {
                    continue;
                }
                let span = |r: f64| {
                    let dx = (r * r - dy * dy).max(0.).sqrt();
                    let cx = fw / 2. - o as f64;
                    (((cx - dx).ceil() as usize).min(w), ((cx + dx).floor() as usize).min(w))
                };
                let (left, right) = span(outer);
                let (l, r) = span(inner);
                let edge = |a: usize, b: usize, runs: &mut Vec<std::ops::Range<usize>>| {
                    if a >= b {
                        return;
                    }
                    let mut start = None;
                    for (x, p) in (a..b).zip(self.world_row(y + o, a + o, b + o)) {
                        if p[0].is_finite() {
                            start.get_or_insert(x);
                        } else if let Some(first) = start.take() {
                            runs.push(y * w + first..y * w + x);
                        }
                    }
                    if let Some(first) = start {
                        runs.push(y * w + first..y * w + b);
                    }
                };
                if l < r {
                    edge(left, l, &mut runs);
                    runs.push(y * w + l..y * w + r);
                    edge(r, right, &mut runs);
                } else {
                    edge(left, right, &mut runs);
                }
            }
            runs
        })
    }

    /// Whether a mesh cell with these corners may be interpolated: not across the edge of a polar cap,
    /// where `merc` has a crease, nor the projection's antimeridian, where geometry is cut exactly.
    fn interpolates(&self, xs: [f64; 4], ys: [f64; 4]) -> bool {
        let caps = ys.iter().filter(|&&y| in_cap(y)).count();
        let side = |x: f64| self.central_x.map_or(0.0, |c| (x - c).round());
        // Longitudes turn quickly around the pole: interpolate only as finely as on a globe.
        let near = |&x: &f64| (x - xs[0]).abs() <= 0.0075;
        (caps == 0 || caps == 4 && xs.iter().all(near)) && xs.iter().all(|&x| side(x) == side(xs[0]))
    }

    // Prepare one mesh cell for either a single row or a whole strip of
    // tile owners. Cropped views use the original frame's pixel coordinates.
    fn cell_sampler(&self, i: usize, j: usize) -> (Option<bool>, impl Fn(usize, usize) -> [f64; 2] + '_) {
        let k = j * self.cols + i;
        let [a, b, c, d] = if self.is_empty() {
            [[f64::NAN; 2]; 4]
        } else {
            [self.nodes[k], self.nodes[k + 1], self.nodes[k + self.cols], self.nodes[k + self.cols + 1]]
        };
        let xs = [a[0], b[0], c[0], d[0]];
        let ys = [a[1], b[1], c[1], d[1]];
        let span = |v: [f64; 4]| v.into_iter().fold(f64::MIN, f64::max) - v.into_iter().fold(f64::MAX, f64::min);
        let linear = xs.iter().all(|v| v.is_finite())
            && if self.globe {
                ys.iter().all(|&v| (0.02..=0.98).contains(&v)) && span(xs) <= 0.015 && span(ys) <= 0.015
            } else {
                span(xs) <= 0.5 && self.interpolates(xs, ys)
            };
        let any = xs.iter().any(|v| v.is_finite()) || self.cell_touches_globe(i, j);
        let cell = if !linear && any { self.exact.cell(k, self.nodes.len()) } else { None };
        let sample = move |x, y| {
            if linear {
                let fx = ((x as f64 + 0.5) / GRID as f64).fract();
                let fy = ((y as f64 + 0.5) / GRID as f64).fract();
                let lerp =
                    |q: usize| (a[q] * (1.0 - fx) + b[q] * fx) * (1.0 - fy) + (c[q] * (1.0 - fx) + d[q] * fx) * fy;
                let m = [lerp(0), lerp(1)];
                if m[0].is_finite() {
                    return m;
                }
            }
            if any {
                ExactCell::sample(cell, x, y, || self.merc(x as f64 + 0.5, y as f64 + 0.5))
            } else {
                [f64::NAN; 2]
            }
        };
        // Only interpolated and completely empty cells have known coverage.
        let covered = if any { linear.then_some(true) } else { Some(false) };
        (covered, sample)
    }

    /// The finite runs of pixel_world for a solid background. Batch adjacent
    /// interpolated cells across a strip. Sample the remaining edges exactly.
    pub(crate) fn for_each_covered_run(&self, mut emit: impl FnMut(std::ops::Range<usize>)) {
        let [w, h] = self.size;
        let o = self.offset;
        for j in o / GRID..(o + h).div_ceil(GRID) {
            let top = (j * GRID).max(o);
            let bottom = ((j + 1) * GRID).min(o + h);
            let mut start = o;
            for i in o / GRID..(o + w).div_ceil(GRID) {
                let (covered, sample) = self.cell_sampler(i, j);
                if covered == Some(true) {
                    continue;
                }
                let left = (i * GRID).max(o);
                let right = ((i + 1) * GRID).min(o + w);
                for y in top..bottom {
                    let row = (y - o) * w;
                    let mut first = start;
                    if covered.is_none() {
                        for x in left..right {
                            if !sample(x, y)[0].is_finite() {
                                if x > first {
                                    emit(row + (first - o)..row + (x - o));
                                }
                                first = x + 1;
                            }
                        }
                    }
                    let end = if covered.is_none() { right } else { left };
                    if first < end {
                        emit(row + (first - o)..row + (end - o));
                    }
                }
                start = right;
            }
            if start < o + w {
                for y in top..bottom {
                    let row = (y - o) * w;
                    emit(row + (start - o)..row + w);
                }
            }
        }
    }

    fn world_row(&self, y: usize, left: usize, right: usize) -> impl Iterator<Item = [f64; 2]> + '_ {
        (left / GRID..right.div_ceil(GRID)).flat_map(move |i| {
            let (_, sample) = self.cell_sampler(i, y / GRID);
            ((i * GRID).max(left)..((i + 1) * GRID).min(right)).map(move |x| sample(x, y))
        })
    }

    /// Geometry in Mercator coordinates (world = 1) in this view's output scaled to `extent` (margins
    /// excluded): clipped to the projection's side of its antimeridian, split into segments up to
    /// `segment` long and more where they curve (`render::densify`), projected, then clipped to the
    /// output with `buffer` around.
    /// Lines end where they leave the projection's domain (e.g. a geostationary view's far side), and
    /// polygons follow its edge from where they leave to where they come back (see `rejoin`).
    pub(crate) fn project(
        &self,
        ty: mvt::GeomType,
        geom: Vec<Vec<[f64; 2]>>,
        segment: f64,
        extent: f64,
        buffer: f64,
    ) -> mvt::FlatPaths {
        let m = self.margin as f64;
        let scale = [extent / (self.size[0] as f64 - 2.0 * m), extent / (self.size[1] as f64 - 2.0 * m)];
        let mut projected = self.project_screen(ty, geom, crate::render::Split::Even(segment));
        for r in &mut projected {
            for p in r.iter_mut() {
                *p = [(p[0] - m) * scale[0], (p[1] - m) * scale[1]];
            }
        }
        for axis in 0..2 {
            clip_if_needed(&mut projected, ty, -buffer, extent + buffer, axis);
        }
        projected.iter().map(|r| r.iter().map(|p| [p[0].round() as i32, p[1].round() as i32])).collect()
    }

    /// `project` in output device pixels (margins included), unclipped.
    pub(crate) fn project_screen(
        &self,
        ty: mvt::GeomType,
        mut geom: Vec<Vec<[f64; 2]>>,
        split: crate::render::Split,
    ) -> Vec<Vec<[f64; 2]>> {
        use mvt::GeomType;
        let caps = if ty == GeomType::Polygon { self.polar_caps(&geom) } else { Vec::new() };
        let capped = !caps.is_empty();
        if capped {
            geom.extend(caps);
            geom = crate::union(geom).into_iter().flatten().collect();
        }
        if let Some(c) = self.central_x {
            let cut = ty == GeomType::Polygon && geom.iter().flatten().any(|p| (p[0] - c).abs() > 0.5);
            clip_if_needed(&mut geom, ty, c - 0.5, c + 0.5, 0);
            // `clip_axis` joins a ring's crossings in ring order, so a ring that crosses the
            // antimeridian several times runs back and forth along it. Multi-ring tile polygons
            // (outer + holes clipped to the same tile edge) also share opposite-direction border
            // segments that cause `rejoin` to produce self-overlapping rings across the limb.
            // Dissolve both into simple non-overlapping polygons before densifying and rejoining.
            if cut || (ty == GeomType::Polygon && geom.len() > 1) {
                geom = crate::union(geom).into_iter().flatten().collect();
            }
            // Points on the antimeridian, a hair inside it: its two sides can project to the same line
            // (e.g. from an azimuthal projection's pole to its rim), where `rejoin` would take a ring
            // leaving the map on one side and entering on the other for one coming back to itself.
            // The union also rounds coordinates, some past the cut: `on_map` would take those for
            // leaving the map, and `rejoin` would walk an outline the antimeridian of a polar
            // projection (a slit through the map) is not part of.
            for p in geom.iter_mut().flatten() {
                p[0] = p[0].clamp(c - 0.5 + 1e-9, c + 0.5 - 1e-9);
            }
        }
        // `render::BEND_PX` in CRS units of the output's device pixels.
        let b = self.bbox;
        let tol = ((b[2] - b[0]) / self.full_size[0] as f64).min((b[3] - b[1]) / self.full_size[1] as f64)
            * crate::render::BEND_PX;
        let limit = if ty == GeomType::Polygon { self.fill_limit() } else { None };
        // Off the map past the limit, so that edges are not bent towards an edge at infinity.
        let to_crs = |p: [f64; 2]| {
            let crs = self.world_to_crs(p);
            if limit.is_none_or(|l| l.contains(self.crs_to_screen(crs))) { crs } else { [f64::NAN; 2] }
        };
        let densify = |line: &[[f64; 2]]| match split {
            crate::render::Split::Even(segment) => crate::render::densify(line, segment, tol, to_crs),
            crate::render::Split::Grid { cell, unit } => {
                let max_d = if cell.is_finite() { cell * std::f64::consts::SQRT_2 } else { 0.0 };
                let safe_r2 = if max_d > 0.0 { self.globe_safe_radius_sq(max_d) } else { 0.0 };
                crate::render::densify_grid_bounded(line, cell, unit, (safe_r2, max_d * max_d), to_crs)
            }
        };
        // Output pixels, as `world_to_screen`.
        let mut projected: Vec<Vec<[f64; 2]>> = Vec::new();
        match ty {
            GeomType::Point => projected.extend(geom.iter().flatten().filter_map(|&p| self.on_map(p)).map(|s| vec![s])),
            GeomType::LineString => {
                for line in &geom {
                    projected.extend(self.visible_runs(&densify(line), false, None).into_iter().map(|r| r.points));
                }
            }
            GeomType::Polygon => {
                let (mut runs, mut hidden) = (Vec::new(), Vec::new());
                for ring in &geom {
                    let ring = if capped { densify_capped(ring, &densify, to_crs, tol) } else { densify(ring) };
                    let mut parts = self.visible_runs(&ring, true, limit);
                    match parts.as_slice() {
                        [] => hidden.push(ring),
                        // Wholly visible.
                        [r] if r.enter.is_none() => projected.push(parts.pop().unwrap().points),
                        _ => runs.extend(parts),
                    }
                }
                if !runs.is_empty() || !hidden.is_empty() {
                    projected.extend(self.rejoin(runs, &hidden, limit));
                }
            }
            GeomType::Unknown => {}
        }
        if ty == GeomType::Polygon {
            projected = mvt_order(projected);
        }
        projected
    }

    /// Rectangles (Mercator) from where `rings` are cut off at the north or south edge of the tiles
    /// (or of their buffer) to the pole, as GL JS extends fills on a globe. Empty if the view has no
    /// polar cap there.
    pub(crate) fn polar_caps(&self, rings: &[Vec<[f64; 2]>]) -> Vec<Vec<[f64; 2]>> {
        let mut caps = Vec::new();
        for (side, sign) in [(0, 1.0), (1, -1.0)] {
            if !self.caps[side] {
                continue;
            }
            // Distance past the edge, whichever side it is on.
            let past = |p: [f64; 2]| if side == 0 { -p[1] } else { p[1] - 1.0 };
            let top = rings.iter().flatten().map(|&p| past(p)).fold(f64::MIN, f64::max);
            // Below the edge, or a cap already.
            if !(-1e-9..1.0).contains(&top) {
                continue;
            }
            // Every end of an edge along the cut switches between inside and outside: collinear
            // points, holes and rings running back along it cancel out.
            let mut ends: Vec<f64> = rings
                .iter()
                .flat_map(|r| r.windows(2))
                .filter(|e| e.iter().all(|&p| top - past(p) < 1e-7))
                .flat_map(|e| [e[0][0], e[1][0]])
                .collect();
            ends.sort_unstable_by(f64::total_cmp);
            let edge = if side == 0 { -top } else { 1.0 + top };
            let pole = edge - sign * POLE;
            for &[x0, x1] in ends.as_chunks::<2>().0 {
                if x1 - x0 > 1e-12 {
                    // The winding does not matter: the parts do not overlap.
                    caps.push(vec![[x0, edge], [x1, edge], [x1, pole], [x0, pole], [x0, edge]]);
                }
            }
        }
        caps
    }

    /// The parts of `line` (Mercator) on the map, in output pixels, each starting and ending on the
    /// domain's edge where it enters or leaves it. A `ring` (closed) that is wholly on the map is
    /// one run with no `enter`; otherwise its runs wrap around its start.
    /// `limit` cuts the map short (`fill_limit`).
    fn visible_runs(&self, line: &[[f64; 2]], ring: bool, limit: Option<Disk>) -> Vec<Run> {
        let on: Vec<Option<[f64; 2]>> = line.iter().map(|&p| self.within(p, limit)).collect();
        let n = if ring { line.len().saturating_sub(1) } else { line.len() };
        if (ring || n > 1) && on[..n].iter().all(Option::is_some) {
            return vec![Run { points: on.into_iter().flatten().collect(), enter: None, leave: None }];
        }
        // Rings start at a point off the map, so that no run wraps.
        let first = if ring { (0..n).find(|&i| on[i].is_none()).unwrap_or(0) } else { 0 };
        let (mut runs, mut run): (Vec<Run>, Option<Run>) = (Vec::new(), None);
        for k in 0..if ring { n + 1 } else { n } {
            let (i, prev) = ((first + k) % n.max(1), (first + k + n.max(1) - 1) % n.max(1));
            match (on[i], run.as_mut()) {
                (Some(s), Some(r)) => r.points.push(s),
                (Some(s), None) => {
                    // Entering: from the domain's edge, unless the line starts here.
                    let enter = (ring || k > 0).then(|| self.edge_between(line[i], line[prev], ring, limit));
                    run = Some(Run { points: enter.into_iter().chain([s]).collect(), enter, leave: None });
                }
                (None, Some(r)) => {
                    let leave = self.edge_between(line[prev], line[i], ring, limit);
                    r.points.push(leave);
                    r.leave = Some(leave);
                    runs.extend(run.take());
                }
                (None, None) => {}
            }
        }
        runs.extend(run);
        runs.retain(|r| r.points.len() > 1);
        runs
    }

    /// Output pixel position of the domain's edge between Mercator points `inside` (on the map) and
    /// `outside`.
    fn edge_between(
        &self,
        mut inside: [f64; 2],
        mut outside: [f64; 2],
        nudge_globe_rim: bool,
        limit: Option<Disk>,
    ) -> [f64; 2] {
        let mut s = self.on_map(inside).unwrap_or([f64::NAN; 2]);
        for _ in 0..crate::render::EDGE_STEPS {
            let mid = [(inside[0] + outside[0]) / 2.0, (inside[1] + outside[1]) / 2.0];
            match self.within(mid, limit) {
                Some(p) => (inside, s) = (mid, p),
                None => outside = mid,
            }
        }
        if nudge_globe_rim
            && self.globe
            && let Some(c) = self.domain_center()
        {
            let (dx, dy) = (s[0] - c[0], s[1] - c[1]);
            let len = dx.hypot(dy);
            if len > 1e-6 {
                return [s[0] + dx / len, s[1] + dy / len];
            }
        }
        s
    }

    /// The projection's center (`Projection::center`) in output pixels, around which its domain is
    /// taken to be star-shaped, like GL JS does for `addProjection`.
    fn domain_center(&self) -> Option<[f64; 2]> {
        self.central_x?;
        let [lng, lat] = self.proj.center();
        Some(self.crs_to_screen(self.proj.forward_continuous(lng, lat))).filter(|s| s[0].is_finite())
    }

    /// Where polygons are cut in a projection whose domain has its edge at infinity: a circle well
    /// outside the output. Followed out to the edge itself, rings take thousands of points at
    /// coordinates whose size leaves the triangulation no precision for what is in the output.
    fn fill_limit(&self) -> Option<Disk> {
        if !self.proj.edge_at_infinity() {
            return None;
        }
        let center = self.domain_center()?;
        // Of the whole frame, so that a cropped warp cuts the same.
        let o = self.offset as f64;
        let [w, h] = self.full_size.map(|n| n as f64);
        let corner = [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h]]
            .iter()
            .map(|p| (p[0] - o - center[0]).hypot(p[1] - o - center[1]))
            .fold(0.0, f64::max);
        Some(Disk { center, radius: 2.0 * corner })
    }

    /// `on_map` of a point within `limit`.
    fn within(&self, p: [f64; 2], limit: Option<Disk>) -> Option<[f64; 2]> {
        self.on_map(p).filter(|&s| limit.is_none_or(|l| l.contains(s)))
    }

    /// The domain's edge in direction `angle` (radians, y down) from `center`, in output pixels: the
    /// projection's, where geometry leaves the map, not Mercator's (whose polar caps would cut off
    /// e.g. a polar view's center).
    fn edge_at(&self, center: [f64; 2], angle: f64, limit: Option<Disk>) -> [f64; 2] {
        let d = [angle.cos(), angle.sin()];
        let o = self.offset as f64;
        let at = |r: f64| [center[0] + d[0] * r, center[1] + d[1] * r];
        if let Some(l) = limit {
            return at(l.radius);
        }
        let on = |r: f64| {
            let p = at(r);
            self.on_projection(p[0] + o, p[1] + o)
        };
        let (mut lo, mut hi) = (0.0, 1.0);
        while on(hi) && hi < 1e15 {
            (lo, hi) = (hi, hi * 2.0);
        }
        for _ in 0..50 {
            let mid = (lo + hi) / 2.0;
            if on(mid) { lo = mid } else { hi = mid }
        }
        // On a globe, fill polygons are clipped pixel-for-pixel by the tile mask (built from exact
        // `pixel_world`); nudging rim vertices outward avoids chord-sagitta gaps on the limb.
        at(if self.globe { lo + 1.0 } else { lo })
    }

    /// Rings of a polygon from the `runs` of its rings that leave the map, each joined to the next
    /// along the domain's edge, clockwise on screen (the polygon's inside stays on the right, as an
    /// MVT ring keeps it), like d3-geo's clipping. With no runs, the whole edge if the `hidden` rings
    /// (Mercator) enclose the map.
    fn rejoin(&self, runs: Vec<Run>, hidden: &[Vec<[f64; 2]>], limit: Option<Disk>) -> Vec<Vec<[f64; 2]>> {
        use std::f64::consts::TAU;
        let Some(center) = self.domain_center() else {
            // ponytail: no center to walk the edge around (not seen in supported projections):
            // runs closed with a chord.
            return runs.into_iter().map(|r| r.points).collect();
        };
        let angle = |p: [f64; 2]| (p[1] - center[1]).atan2(p[0] - center[0]);
        // Points along the edge from `a` to `b` (exclusive), less than half a pixel off it.
        let arc = |a: [f64; 2], b: [f64; 2]| -> Vec<[f64; 2]> {
            let (ta, sweep) = (angle(a), (angle(b) - angle(a)).rem_euclid(TAU));
            let radius = ((a[0] - center[0]).powi(2) + (a[1] - center[1]).powi(2)).sqrt();
            // ponytail: at most 16384 points a turn, half a pixel off the edge up to a radius of ~10^7 px.
            let steps = ((sweep * radius.sqrt() / 2.0).ceil() as usize).clamp(1, 16384);
            (1..steps).map(|k| self.edge_at(center, ta + sweep * k as f64 / steps as f64, limit)).collect()
        };
        if runs.is_empty() {
            let c = [
                self.central_x.unwrap_or(0.5),
                tile::mercator_y(self.proj.center()[1].clamp(-tile::MAX_LAT, tile::MAX_LAT)),
            ];
            if hidden.iter().map(|r| winding(r, c)).sum::<i32>() == 0 {
                return vec![];
            }
            let start = self.edge_at(center, 0.0, limit);
            let mut ring: Vec<[f64; 2]> = std::iter::once(start)
                .chain((1..64).map(|k| self.edge_at(center, TAU * k as f64 / 64.0, limit)))
                .collect();
            // Refined like an arc between each pair.
            ring = ring
                .iter()
                .zip(ring.iter().cycle().skip(1))
                .flat_map(|(&a, &b)| std::iter::once(a).chain(arc(a, b)))
                .collect();
            ring.push(start);
            return vec![ring];
        }
        let mut used = vec![false; runs.len()];
        let mut rings = Vec::new();
        for start in 0..runs.len() {
            if used[start] {
                continue;
            }
            let mut ring = Vec::new();
            let mut i = start;
            loop {
                used[i] = true;
                ring.extend_from_slice(&runs[i].points);
                let leave = runs[i].leave.unwrap_or(runs[i].points[runs[i].points.len() - 1]);
                // The next run entering clockwise from here.
                let next = (0..runs.len())
                    .filter(|&k| !used[k] || k == start)
                    .filter_map(|k| Some((k, runs[k].enter?)))
                    .min_by(|a, b| {
                        let d = |p: [f64; 2]| (angle(p) - angle(leave)).rem_euclid(TAU);
                        d(a.1).total_cmp(&d(b.1))
                    });
                let Some((j, enter)) = next else { break };
                ring.extend(arc(leave, enter));
                if j == start {
                    break;
                }
                i = j;
            }
            ring.push(ring[0]);
            rings.push(ring);
        }
        rings
    }

    /// The box ([x0, y0, x1, y1], Mercator, world = 1) of `pixel_world` inside the margin; `None` where
    /// none of it is on the map.
    pub fn inner_world_box(&self) -> Option<[f64; 4]> {
        *self.inner.get_or_init(|| {
            let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for (_, p) in self.inner_pixels().filter(|(_, p)| !p[0].is_nan()) {
                b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
            }
            (b[0] <= b[2]).then_some(b)
        })
    }

    /// `pixel_world` inside the margin (the pixels kept when it is cropped), with their indices.
    fn inner_pixels(&self) -> impl Iterator<Item = (usize, [f64; 2])> + '_ {
        // The output is at least a pixel wider and higher than its margins (`new`).
        let ([w, h], m, o) = (self.size, self.margin, self.offset);
        (m..h - m).flat_map(move |y| (y * w + m..).zip(self.world_row(y + o, o + m, o + w - m)))
    }

    /// Fill `out` with Mercator coordinates for output row `y` inside the margin (`m..w - m`).
    pub(crate) fn fill_inner_world_row(&self, y: usize, out: &mut Vec<[f64; 2]>) {
        let ([w, _], m, o) = (self.size, self.margin, self.offset);
        let (ry, left, right) = (y + o, o + m, o + w - m);
        out.clear();
        if left >= right {
            return;
        }
        out.reserve(right - left);
        if self.is_empty() {
            out.resize(right - left, [f64::NAN; 2]);
            return;
        }
        let inv_grid = 1.0 / GRID as f64;
        let gy = (ry as f64 + 0.5) * inv_grid;
        let (j, fy) = (gy as usize, gy.fract());
        let fy1 = 1.0 - fy;
        let row_base = j * self.cols;
        let (cx, cy) = (self.full_size[0] as f64 * 0.5, self.full_size[1] as f64 * 0.5);
        let r2 = if self.globe {
            let r = self.proj.globe_disk_radius_px() * self.pixel_ratio + 1.0;
            r * r
        } else {
            0.0
        };
        for i in left / GRID..right.div_ceil(GRID) {
            let k = row_base + i;
            let [a, b, c, d] =
                [self.nodes[k], self.nodes[k + 1], self.nodes[k + self.cols], self.nodes[k + self.cols + 1]];
            let base = i * GRID;
            let x0 = base.max(left);
            let x1 = (base + GRID).min(right);
            let all_finite = a[0].is_finite() && b[0].is_finite() && c[0].is_finite() && d[0].is_finite();
            if all_finite {
                let x_min = a[0].min(b[0]).min(c[0]).min(d[0]);
                let x_max = a[0].max(b[0]).max(c[0]).max(d[0]);
                let span = x_max - x_min;
                let linear_ok = if self.globe {
                    let y_min = a[1].min(b[1]).min(c[1]).min(d[1]);
                    let y_max = a[1].max(b[1]).max(c[1]).max(d[1]);
                    y_min >= 0.02 && y_max <= 0.98 && span <= 0.015 && (y_max - y_min) <= 0.015
                } else {
                    span <= 0.5 && self.interpolates([a[0], b[0], c[0], d[0]], [a[1], b[1], c[1], d[1]])
                };
                if linear_ok {
                    let lx = a[0] * fy1 + c[0] * fy;
                    let ly = a[1] * fy1 + c[1] * fy;
                    let rx = b[0] * fy1 + d[0] * fy;
                    let ry_v = b[1] * fy1 + d[1] * fy;
                    let dx = (rx - lx) * inv_grid;
                    let dy = (ry_v - ly) * inv_grid;
                    let start = (x0 - base) as f64 + 0.5;
                    let mut px = lx + dx * start;
                    let mut py = ly + dy * start;
                    for _ in x0..x1 {
                        out.push([px, py]);
                        px += dx;
                        py += dy;
                    }
                    continue;
                }
            }
            let any = a[0].is_finite()
                || b[0].is_finite()
                || c[0].is_finite()
                || d[0].is_finite()
                || (self.globe && {
                    let (gx0, gx1) = (base as f64, (base + GRID) as f64);
                    let (gy0, gy1) = ((j * GRID) as f64, ((j + 1) * GRID) as f64);
                    let dx = cx.clamp(gx0, gx1) - cx;
                    let dy = cy.clamp(gy0, gy1) - cy;
                    dx * dx + dy * dy <= r2
                });
            if any {
                let y_mid = ry as f64 + 0.5;
                for x in x0..x1 {
                    out.push(self.merc(x as f64 + 0.5, y_mid));
                }
            } else {
                out.resize(out.len() + (x1 - x0), [f64::NAN; 2]);
            }
        }
    }

    /// Draws the Mercator picture `src` (rendered with `t`) over `dst` inside the margin, which is
    /// cropped, then clears `src`. Rasters and DEMs are drawn moved by their pixel alignment
    /// (`aligned_offset`), so they are read there.
    pub fn composite(&self, src: &mut Target, t: &Transform, dst: &mut Target) {
        let (ws, off) = (t.world_size, t.aligned_offset());
        // Clamp polar-cap samples inside the top/bottom rendered Mercator texel row so
        // bilinear filtering does not blend transparent background outside `[0, world_size]`.
        let y_eps = 0.5 / (ws * t.pixel_ratio).max(1.0);
        for (i, m) in self.inner_pixels() {
            if m[0].is_nan() {
                continue;
            }
            let my = m[1].clamp(y_eps, 1.0 - y_eps);
            let [sx, sy] = t.world_to_screen([m[0] * ws + off[0], my * ws + off[1]]);
            let px = sample(src, sx - 0.5, sy - 0.5);
            if px != [0.0; 4] {
                dst.blend(i, px);
            }
        }
        src.px.fill([0; 4]);
    }

    /// Cached subpixel boundary entries (`0 < cov < 1`) for non-globe bounded projections.
    fn boundary_pixels(&self) -> &[BoundaryPixel] {
        let slot = usize::from(self.offset != 0);
        self.boundary_aa[slot].get_or_init(|| self.compute_boundary_aa()).as_slice()
    }

    fn compute_boundary_aa(&self) -> Vec<BoundaryPixel> {
        self.sample_boundary(self.orthographic_sphere())
    }

    fn sample_boundary(&self, sphere: Option<(f64, [f64; 2])>) -> Vec<BoundaryPixel> {
        if self.globe || self.all_valid || self.is_empty() {
            return Vec::new();
        }
        let ([w, h], m, o) = (self.size, self.margin, self.offset);
        let (x_min, x_max, y_min, y_max) = (m, w.saturating_sub(m), m, h.saturating_sub(m));
        if x_min >= x_max || y_min >= y_max {
            return Vec::new();
        }
        let mut out = Vec::new();
        // Track the projection's own domain boundary (horizon / outer meridians), not the ±85.05°
        // Web Mercator cutoff of a projection without polar caps.
        // On a sphere the orthographic domain is a disk. Rotation preserves the cell's
        // half-diagonal. The larger axis scale bounds it in CRS units, even for a
        // non-square pixel. Leave a guard for rounding at the horizon.
        let horizon = sphere.map(|(r, [lon, lat])| {
            let [l, b, right, t] = self.bbox;
            let dx = (right - l).abs() / self.full_size[0] as f64;
            let dy = (t - b).abs() / self.full_size[1] as f64;
            let guard = self.bbox.iter().fold(r, |m, v| m.max(v.abs())) * 1e-10;
            let pad = GRID as f64 * std::f64::consts::FRAC_1_SQRT_2 * dx.max(dy) + guard;
            (self.proj.forward(lon, lat), (r - pad).max(0.0).powi(2), (r + pad).powi(2))
        });
        let in_dom = |fx: f64, fy: f64| self.on_projection(fx, fy);
        let has_map = |fx: f64, fy: f64| self.lnglat(fx, fy).is_some();
        let j_start = (y_min + o) / GRID;
        let j_end = (y_max + o).div_ceil(GRID);
        let i_start = (x_min + o) / GRID;
        let i_end = (x_max + o).div_ceil(GRID);
        let mut corners = [false; (GRID + 1) * (GRID + 1)];
        for j in j_start..j_end {
            let cy0 = j * GRID;
            let py0 = cy0.saturating_sub(o).max(y_min);
            let py1 = (cy0 + GRID).saturating_sub(o).min(y_max);
            if py0 >= py1 {
                continue;
            }
            for i in i_start..i_end {
                let cx0 = i * GRID;
                let px0 = cx0.saturating_sub(o).max(x_min);
                let px1 = (cx0 + GRID).saturating_sub(o).min(x_max);
                if px0 >= px1 {
                    continue;
                }
                if let Some(([ox, oy], inner, outer)) = horizon {
                    let [x, y] = self.pixel_crs((cx0 + GRID / 2) as f64, (cy0 + GRID / 2) as f64);
                    let d2 = (x - ox).powi(2) + (y - oy).powi(2);
                    if d2 < inner || d2 > outer {
                        continue;
                    }
                }
                // Fast skip for cells strictly inside or outside (4 corners, 4 edge midpoints, and center agree).
                let k = j * self.cols + i;
                let [a, b, c, d] =
                    [self.nodes[k], self.nodes[k + 1], self.nodes[k + self.cols], self.nodes[k + self.cols + 1]];
                let finite = [a, b, c, d].iter().filter(|p| p[0].is_finite()).count();
                if finite % 4 == 0 {
                    let [x0f, y0f] = [cx0 as f64, cy0 as f64];
                    let [xmf, ymf] = [x0f + GRID as f64 * 0.5, y0f + GRID as f64 * 0.5];
                    let [x1f, y1f] = [x0f + GRID as f64, y0f + GRID as f64];
                    let uniform = |inside: bool| {
                        [(xmf, ymf), (xmf, y0f), (xmf, y1f), (x0f, ymf), (x1f, ymf)]
                            .iter()
                            .all(|&(x, y)| in_dom(x, y) == inside)
                    };
                    // Mesh nodes past the Mercator cutoff are NaN inside the domain too: test the corners themselves.
                    let empty = || {
                        uniform(false)
                            && ![(x0f, y0f), (x1f, y0f), (x0f, y1f), (x1f, y1f)].iter().any(|&(x, y)| in_dom(x, y))
                    };
                    if if finite == 4 { uniform(true) } else { empty() } {
                        continue;
                    }
                }
                // Populate pixel-corner grid for this cell's inner sub-rectangle.
                let cw = px1 - px0 + 1;
                let ch = py1 - py0 + 1;
                for dy in 0..ch {
                    let fy = (py0 + dy + o) as f64;
                    for dx in 0..cw {
                        corners[dy * cw + dx] = in_dom((px0 + dx + o) as f64, fy);
                    }
                }
                for y in py0..py1 {
                    let dy = y - py0;
                    let fy = (y + o) as f64;
                    for x in px0..px1 {
                        let dx = x - px0;
                        let fx = (x + o) as f64;
                        let c00 = corners[dy * cw + dx];
                        let c10 = corners[dy * cw + dx + 1];
                        let c01 = corners[(dy + 1) * cw + dx];
                        let c11 = corners[(dy + 1) * cw + dx + 1];
                        let center_inside = in_dom(fx + 0.5, fy + 0.5);
                        if c00 == center_inside && c10 == center_inside && c01 == center_inside && c11 == center_inside
                        {
                            continue;
                        }
                        // 4×4 stratified subpixel coverage.
                        let mut inside = 0u8;
                        for sy in 0..4 {
                            let py = fy + (sy as f64 + 0.5) * 0.25;
                            for sx in 0..4 {
                                if in_dom(fx + (sx as f64 + 0.5) * 0.25, py) {
                                    inside += 1;
                                }
                            }
                        }
                        if (inside == 0 && !center_inside) || (inside == 16 && center_inside) {
                            continue;
                        }
                        let neighbor = if !center_inside {
                            const DIRS: [(isize, isize); 8] =
                                [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)];
                            DIRS.iter().find_map(|&(ox, oy)| {
                                let nx = x as isize + ox;
                                let ny = y as isize + oy;
                                if nx < x_min as isize
                                    || nx >= x_max as isize
                                    || ny < y_min as isize
                                    || ny >= y_max as isize
                                {
                                    return None;
                                }
                                let (nx, ny) = (nx as usize, ny as usize);
                                has_map((nx + o) as f64 + 0.5, (ny + o) as f64 + 0.5).then_some(ny * w + nx)
                            })
                        } else {
                            None
                        };
                        out.push(BoundaryPixel { idx: y * w + x, neighbor, cov16: inside, center_inside });
                    }
                }
            }
        }
        out
    }

    /// Conflation-free subpixel anti-aliasing along non-globe projection domain boundaries.
    /// No-op for globe projections and full-coverage views (`all_valid == true`).
    pub(crate) fn apply_boundary_aa(&self, target: &mut Target) {
        let pixels = self.boundary_pixels();
        if pixels.is_empty() {
            return;
        }
        // Snapshot pre-scaled neighbor colors before mutating any `center_inside` boundary pixel.
        let saved: Vec<[u8; 4]> = pixels.iter().map(|bp| bp.neighbor.map_or([0; 4], |ni| target.px[ni])).collect();
        for (bp, bg_u8) in pixels.iter().zip(saved) {
            let cov = bp.cov16 as f32 * (1.0 / 16.0);
            if bp.center_inside {
                let p = target.px[bp.idx];
                if p[3] != 0 {
                    target.px[bp.idx] = p.map(|c| (c as f32 * cov).round() as u8);
                }
            } else {
                let fg_u8 = target.px[bp.idx];
                let fg = fg_u8.map(|c| c as f32 * (1.0 / 255.0));
                let bg = bg_u8.map(|c| c as f32 * (1.0 / 255.0));
                // Preserve material opacity on translucent layers that span both sides of the
                // horizon (e.g. a 50%-opaque heatmap or fill) while still capping overhangs
                // and borrowing uncovered surface color from the inward neighbor.
                let max_a = fg[3].max(bg[3]) * cov;
                if fg[3] > max_a {
                    let s = max_a / fg[3];
                    target.px[bp.idx] = fg.map(|c| (c * s * 255.0).round().clamp(0.0, 255.0) as u8);
                } else if fg[3] < max_a && bg[3] > 0.0 {
                    let s = (max_a - fg[3]) / bg[3];
                    target.px[bp.idx] =
                        std::array::from_fn(|k| ((fg[k] + bg[k] * s) * 255.0).round().clamp(0.0, 255.0) as u8);
                }
            }
        }
    }
}

/// A circle in output pixels.
#[derive(Clone, Copy)]
struct Disk {
    center: [f64; 2],
    radius: f64,
}

impl Disk {
    fn contains(&self, p: [f64; 2]) -> bool {
        (p[0] - self.center[0]).powi(2) + (p[1] - self.center[1]).powi(2) <= self.radius * self.radius
    }
}

/// A part of a line or ring on the map (see `Warp::visible_runs`), with where it enters and leaves
/// it (output pixels) if it does.
struct Run {
    points: Vec<[f64; 2]>,
    enter: Option<[f64; 2]>,
    leave: Option<[f64; 2]>,
}

/// Keep the original buffers only when clipping would also preserve the path structure.
/// The clipper drops empty paths, splits multipoints and closes open polygon rings.
pub(super) fn clip_if_needed(paths: &mut Vec<Vec<[f64; 2]>>, ty: mvt::GeomType, lo: f64, hi: f64, axis: usize) {
    let unchanged = paths.iter().all(|path| {
        let normalized = match ty {
            mvt::GeomType::Point => path.len() == 1,
            mvt::GeomType::LineString => !path.is_empty(),
            mvt::GeomType::Polygon => !path.is_empty() && path.first() == path.last(),
            mvt::GeomType::Unknown => false,
        };
        normalized && path.iter().all(|p| p[axis] >= lo && p[axis] <= hi)
    });
    if unchanged {
        return;
    }
    // Reject only when all parts lie beyond the same edge. A segment
    // with endpoints on opposite sides may still cross the entire tile.
    if let Some(first) = paths.iter().flatten().next()
        && ((first[axis] < lo && paths.iter().flatten().all(|p| p[axis] < lo))
            || (first[axis] > hi && paths.iter().flatten().all(|p| p[axis] > hi)))
    {
        paths.clear();
        return;
    }
    *paths = mvt::clip_axis(paths, ty, lo, hi, axis);
}

/// Polygon rings in MVT order, each outer ring (positive area in y-down coordinates) followed by
/// the holes it contains, which readers tell apart by that order (vector-tile-js `classifyRings`).
/// Holes in no outer ring and rings without area are left out. Before clipping: rings clipped to
/// the same box share edges along it, where a point can be in either.
fn mvt_order(rings: Vec<Vec<[f64; 2]>>) -> Vec<Vec<[f64; 2]>> {
    type Ring = Vec<[f64; 2]>;
    let area = |r: &[[f64; 2]]| r.windows(2).map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1]).sum::<f64>();
    let bounds = |r: &[[f64; 2]]| {
        r.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| {
            [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
        })
    };
    if let [r] = rings.as_slice() {
        return if area(r) > 0.0 { rings } else { Vec::new() };
    }
    // Outer rings with their area, bounds and holes.
    let mut outers: Vec<(f64, [f64; 4], Ring, Vec<Ring>)> = Vec::new();
    let mut holes: Vec<Ring> = Vec::new();
    for r in rings {
        match area(&r) {
            a if a > 0.0 => outers.push((a, bounds(&r), r, Vec::new())),
            a if a < 0.0 => holes.push(r),
            _ => {}
        }
    }
    for hole in holes {
        // Pick a probe point strictly inside `hole`: `hole[0]` may lie on a shared tile-clip edge
        // of an outer ring (e.g. overzoom-sliced tiles), where `winding` can be 0.
        let probe = interior_point(&hole).unwrap_or(hole[0]);
        let inside = (0..outers.len())
            .filter(|&i| {
                let b = outers[i].1;
                probe[0] >= b[0]
                    && probe[0] <= b[2]
                    && probe[1] >= b[1]
                    && probe[1] <= b[3]
                    && winding(&outers[i].2, probe) != 0
            })
            .min_by(|&i, &j| outers[i].0.total_cmp(&outers[j].0));
        if let Some(i) = inside {
            outers[i].3.push(hole);
        }
    }
    outers.into_iter().flat_map(|(_, _, outer, holes)| std::iter::once(outer).chain(holes)).collect()
}

/// A point strictly inside a simple closed ring (the centroid of its first non-degenerate ear),
/// avoiding vertices that may lie on a shared tile-clip boundary.
fn interior_point(ring: &[[f64; 2]]) -> Option<[f64; 2]> {
    let n = if ring.len() > 1 && ring.first() == ring.last() { ring.len() - 1 } else { ring.len() };
    if n < 3 {
        return None;
    }
    let mut earcut = earcut::Earcut::new();
    let mut indices: Vec<usize> = Vec::new();
    earcut.earcut_slice(&ring[..n], &[], &mut indices);
    for t in indices.as_chunks::<3>().0 {
        let (a, b, c) = (ring[t[0]], ring[t[1]], ring[t[2]]);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area.abs() > 1e-12 {
            return Some([(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0]);
        }
    }
    None
}

/// Winding number of a closed ring around `p`.
fn winding(ring: &[[f64; 2]], p: [f64; 2]) -> i32 {
    ring.windows(2)
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            let cross = (b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1]);
            match (a[1] <= p[1], b[1] <= p[1]) {
                (true, false) if cross > 0.0 => 1,
                (false, true) if cross < 0.0 => -1,
                _ => 0,
            }
        })
        .sum()
}

/// Bilinear sample of a premultiplied target at pixel-center coordinates; transparent outside.
fn sample(t: &Target, x: f64, y: f64) -> Rgba {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
    let at = |xi: f64, yi: f64| -> [f32; 4] {
        if xi < 0.0 || yi < 0.0 || xi >= t.w as f64 || yi >= t.h as f64 {
            return [0.0; 4];
        }
        t.px[yi as usize * t.w + xi as usize].map(|c| c as f32 / 255.0)
    };
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1.0, y0), at(x0, y0 + 1.0), at(x0 + 1.0, y0 + 1.0));
    std::array::from_fn(|k| (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::test_crs;

    #[test]
    fn skipping_clipping_preserves_boundaries_and_path_structure() {
        use mvt::GeomType::{LineString, Point, Polygon, Unknown};
        let a = [0., 0.];
        let b = [1., 0.];
        let c = [1., 1.];
        for paths in [
            vec![],
            vec![vec![]],
            vec![vec![a], vec![b]],
            vec![vec![a, b, c]],
            vec![vec![a, b, c, a]],
            vec![vec![a, b, c, a], vec![]],
            vec![vec![], vec![[-2., 0.], [-1., 1.]]],
            vec![vec![[2., 0.], [3., 1.]], vec![[2., 2.]]],
            vec![vec![[-1., 0.5], [2., 0.5]]],
            vec![vec![[0., -1.], [1., 0.]]],
            vec![vec![[-1., 0.5], [0.5, 0.5], [2., 1.5], b]],
        ] {
            for ty in [Point, LineString, Polygon, Unknown] {
                let mut actual = paths.clone();
                for axis in 0..2 {
                    let expected = mvt::clip_axis(&actual, ty, 0., 1., axis);
                    clip_if_needed(&mut actual, ty, 0., 1., axis);
                    assert_eq!(actual, expected, "{ty:?} axis {axis} {paths:?}");
                }
            }
        }
    }

    #[test]
    fn single_ring_keeps_only_positive_area() {
        let mut ring = vec![[0., 0.], [1., 0.], [1., 1.], [0., 0.]];
        assert_eq!(mvt_order(vec![ring.clone()]), vec![ring.clone()]);
        ring.reverse();
        assert!(mvt_order(vec![ring]).is_empty());
        assert!(mvt_order(vec![vec![[0., 0.]; 3]]).is_empty());
    }

    #[test]
    fn tiles_and_cameras_of_a_grid() {
        // Longitude/latitude: 8° tiles at zoom 0, north-west corner at 130°E 42°N.
        let (crs, grid) =
            (test_crs::geographic(), TileMatrixSet::parse(r#"{"origin":[130,42],"extentAtZoom0":8}"#, "").unwrap());
        let tile = ProjectedView::tile(&crs, &grid, 2, 1, 3, 256).unwrap();
        assert_eq!((tile.bbox, tile.width, tile.height), ([132.0, 34.0, 134.0, 36.0], 256, 256));
        assert!(ProjectedView::tile(&crs, &grid, 2, 4, 0, 256).is_err());
        // At zoom 1 a CSS pixel is 8 / 1024 degrees.
        let view = View {
            center: [134.0, 38.0],
            zoom: 1.0,
            bearing: 30.0,
            width: 512,
            height: 256,
            pixel_ratio: 2.0,
            margin: 4,
            tiled: false,
        };
        let camera = ProjectedView::camera(&crs, &grid, &view).unwrap();
        assert_eq!(camera.bbox, [132.0, 37.0, 136.0, 39.0]);
        assert_eq!((camera.bearing, camera.pixel_ratio, camera.margin), (30.0, 2.0, 4));
        assert!(ProjectedView::camera(&crs, &grid, &View { center: [f64::NAN, 0.0], ..view }).is_err());
        // A box keeps its aspect ratio, `size` on the long side.
        let fit = |bbox, size| {
            let v = ProjectedView::fit(&crs, bbox, size, 1.0, 0);
            (v.width, v.height)
        };
        assert_eq!(fit([130.0, 32.0, 150.0, 42.0], 64), (64, 32));
        assert_eq!(fit([0.0, 0.0, 1.0, 3.0], 100), (33, 100));
        assert_eq!(fit([0.0, 0.0, 1000.0, 1.0], 10), (10, 1));
    }

    #[test]
    fn ogc_tile_matrix_sets() {
        // OGC's WorldCRS84Quad (two tiles at zoom 0), longitude first.
        let level = |z: u32| {
            let n = 1u64 << z;
            format!(
                r#"{{"id":"{z}","cellSize":{},"pointOfOrigin":[-180,90],"tileWidth":256,"tileHeight":256,"matrixWidth":{},"matrixHeight":{n}}}"#,
                0.703125 / n as f64,
                2 * n
            )
        };
        let crs84 = format!(r#"{{"orderedAxes":["Lon","Lat"],"tileMatrices":[{},{}]}}"#, level(0), level(1));
        let geographic = test_crs::geographic();
        let grid = TileMatrixSet::parse(&crs84, &geographic).unwrap();
        assert_eq!(grid.tile(0, 1, 0).unwrap(), ([0.0, -90.0, 180.0, 90.0], 1.0));
        assert_eq!(grid.tile(1, 3, 1).unwrap().0, [90.0, -90.0, 180.0, 0.0]);
        assert!(grid.tile(0, 2, 0).is_err() && grid.tile(0, 0, 1).is_err() && grid.tile(2, 0, 0).is_err());
        // A tile of the first level is 512 CSS pixels wide at zoom 0.
        assert_eq!(grid.unit_at_zoom0(), 180.0 / 512.0);
        // Northing first (EPSG:4326's latitude, longitude; from PROJJSON without `orderedAxes`), counted
        // from the bottom, with tiles twice as high as wide.
        let lat_lon =
            r#"{"type":"GeographicCRS","coordinate_system":{"axis":[{"direction":"north"},{"direction":"east"}]}}"#;
        let m = r#"{"tileMatrices":[{"cellSize":1,"pointOfOrigin":[-90,-180],"cornerOfOrigin":"bottomLeft","tileWidth":10,"tileHeight":20,"matrixWidth":36,"matrixHeight":9}]}"#;
        let grid = TileMatrixSet::parse(m, lat_lon).unwrap();
        assert_eq!(grid.tile(0, 2, 1).unwrap(), ([-160.0, -70.0, -150.0, -50.0], 2.0));
        let tile = ProjectedView::tile(&geographic, &grid, 0, 2, 1, 256).unwrap();
        assert_eq!((tile.width, tile.height), (256, 512));
        // What is not read is refused, not ignored.
        let refused = [
            r#"{"tileMatrices":[]}"#,
            r#"{"tileMatrices":[{"cellSize":0,"pointOfOrigin":[0,0],"tileWidth":1,"tileHeight":1,"matrixWidth":1,"matrixHeight":1}]}"#,
            r#"{"tileMatrices":[{"cellSize":1,"pointOfOrigin":[0,0],"tileWidth":1,"tileHeight":1,"matrixWidth":2,"matrixHeight":1,"variableMatrixWidths":[{"coalesce":2,"minTileRow":0,"maxTileRow":0}]}]}"#,
            r#"{"origin":[0,0],"extentAtZoom0":-1}"#,
            r#"{"origin":[0],"extentAtZoom0":1}"#,
        ];
        for json in refused {
            assert!(TileMatrixSet::parse(json, &geographic).is_err(), "{json}");
        }
    }

    #[test]
    fn holes_across_the_output_edge_stay_after_their_outer_ring() {
        let view = ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        let m = |lng: f64, lat: f64| [tile::mercator_x(lng), tile::mercator_y(lat)];
        // MVT orientation: the outer ring clockwise on screen, the hole counterclockwise. The hole
        // starts south of the output, so clipping puts its first point on the edge the outer ring
        // is clipped along too.
        let outer = vec![m(-5.0, 15.0), m(15.0, 15.0), m(15.0, -5.0), m(-5.0, -5.0), m(-5.0, 15.0)];
        let hole = vec![m(3.0, -2.0), m(7.0, -2.0), m(7.0, 1.0), m(3.0, 1.0), m(3.0, -2.0)];
        let rings = warp.project(mvt::GeomType::Polygon, vec![outer, hole], 1.0 / 32.0, 4096.0, 128.0);
        let area = |r: &[[i32; 2]]| {
            r.windows(2).map(|w| w[0][0] as i64 * w[1][1] as i64 - w[1][0] as i64 * w[0][1] as i64).sum::<i64>()
        };
        assert_eq!(rings.iter().map(|r| area(r).signum()).collect::<Vec<_>>(), [1, -1], "{rings:?}");
    }

    #[test]
    fn a_world_across_the_seam_of_an_azimuthal_projection_stays_whole() {
        // ESRI:54032 maps both sides of the antimeridian onto one line from the pole to the rim. A
        // world ring past it (a tile's buffer), cut there, enters and leaves the map at the same
        // points: joined along the outline, it still fills the disk.
        let e = 19_692_938.8;
        let view = ProjectedView {
            projjson: test_crs::projected("Azimuthal Equidistant", test_crs::WGS84, &[]),
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: true,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        let m = |lng: f64, lat: f64| [tile::mercator_x(lng), tile::mercator_y(lat)];
        let ring = vec![m(-185.6, -85.0), m(-185.6, 85.0), m(185.6, 85.0), m(185.6, -85.0), m(-185.6, -85.0)];
        let rings = warp.project(mvt::GeomType::Polygon, vec![ring], 1.0 / 32.0, 4096.0, 128.0);
        let area = |r: &[[i32; 2]]| {
            r.windows(2).map(|w| w[0][0] as i64 * w[1][1] as i64 - w[1][0] as i64 * w[0][1] as i64).sum::<i64>() / 2
        };
        // The disk (radius ~2084 extent units, π r² ≈ 13.6M) but for what is past 85°, where the ring ends.
        let total: i64 = rings.iter().map(area).sum();
        assert!(total > 13_000_000, "{total}: {:?}", rings.iter().map(|r| (r.len(), area(r))).collect::<Vec<_>>());
    }

    #[test]
    fn a_world_past_a_gnomonic_horizon_fills_the_view_with_few_points() {
        for (datum, lat_0) in [(test_crs::WGS84, 0.0), (test_crs::WGS84, 30.0), (test_crs::WGS84, 90.0)] {
            for e in [5e6, 2e7] {
                let view = ProjectedView {
                    projjson: test_crs::projected("Gnomonic", datum, &[("Latitude of natural origin", lat_0)]),
                    bbox: [-e, -e, e, e],
                    bearing: 0.0,
                    width: 512,
                    height: 512,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                };
                let (warp, _) = Warp::new(&view).unwrap();
                let m = |lng: f64, lat: f64| [tile::mercator_x(lng), tile::mercator_y(lat)];
                let ring = vec![m(-180.0, 85.0), m(180.0, 85.0), m(180.0, -85.0), m(-180.0, -85.0), m(-180.0, 85.0)];
                let split = crate::render::Split::Even(1.0 / 32.0);
                let rings = warp.project_screen(mvt::GeomType::Polygon, vec![ring], split);
                let points = rings.iter().flatten().count();
                assert!(points < 3000, "lat_0 {lat_0}, ±{e}: {points} points");
                assert!(rings.iter().flatten().flatten().all(|v| v.abs() < 2048.0));
                let mut clipped = rings;
                for axis in 0..2 {
                    clip_if_needed(&mut clipped, mvt::GeomType::Polygon, 0.0, 512.0, axis);
                }
                let area =
                    |r: &[[f64; 2]]| r.windows(2).map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1]).sum::<f64>() / 2.0;
                // All of it but a polar cap of 5° (radius 0.0875 of the Earth's) if in view.
                let area = clipped.iter().map(|r| area(r)).sum::<f64>();
                assert!(area > 0.95 * 512.0 * 512.0 && area < 512.0 * 512.0 + 1.0, "lat_0 {lat_0}, ±{e}: {area}");
            }
        }
    }

    #[test]
    fn transverse_mercator_fills_both_world_copies_of_a_wide_view() {
        // UTM 54N from its central meridian (141°E) on the equator to ~42°N and ~190°E: z1 ocean tiles,
        // west and east of 180°. The east one, cut at 39°W, must not be joined along that antimeridian
        // (a slit beyond the pole) nor reach far out where the series diverge.
        let e = 4_664_502.6;
        let view = ProjectedView {
            projjson: test_crs::projected(
                "Transverse Mercator",
                test_crs::WGS84,
                &[("Longitude of natural origin", 141.0), ("Scale factor at natural origin", 0.9996)],
            ),
            bbox: [0.0, 0.0, e, e],
            bearing: 0.0,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: true,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        let m = |lng: f64, lat: f64| [tile::mercator_x(lng), tile::mercator_y(lat)];
        let area = |r: &[[i32; 2]]| {
            r.windows(2).map(|w| w[0][0] as i64 * w[1][1] as i64 - w[1][0] as i64 * w[0][1] as i64).sum::<i64>() / 2
        };
        let total: i64 = [0.0, 180.0]
            .iter()
            .map(|&w| {
                let ring = vec![m(w, 85.0), m(w + 180.0, 85.0), m(w + 180.0, -3.0), m(w, -3.0), m(w, 85.0)];
                let rings = warp.project(mvt::GeomType::Polygon, vec![ring], 1.0 / 64.0, 4096.0, 128.0);
                rings.iter().map(area).sum::<i64>()
            })
            .sum();
        let full = 4352 * 4352;
        assert!((total - full).abs() < full / 100, "{total} of {full}");
    }

    #[test]
    fn polygons_cut_at_the_antimeridian_do_not_fold_back_along_it() {
        // A world of Equal Earth, and a ring (MVT orientation) across 180° with a bay from the west
        // that reaches past it: clipped, its crossings (60°, -60°, 20°, 30°) join back and forth
        // along the edge, where the bay cuts what is left in two.
        let view = ProjectedView {
            projjson: test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
            bbox: [-1.8e7, -9e6, 1.8e7, 9e6],
            bearing: 0.0,
            width: 512,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        let m = |lng: f64, lat: f64| [tile::mercator_x(lng), tile::mercator_y(lat)];
        let ring = vec![
            m(170.0, 60.0),
            m(190.0, 60.0),
            m(190.0, -60.0),
            m(170.0, -60.0),
            m(170.0, 20.0),
            m(185.0, 20.0),
            m(185.0, 30.0),
            m(170.0, 30.0),
            m(170.0, 60.0),
        ];
        let rings = warp.project(mvt::GeomType::Polygon, vec![ring], 1.0 / 512.0, 4096.0, 128.0);
        let area = |r: &[[i32; 2]]| {
            r.windows(2).map(|w| w[0][0] as i64 * w[1][1] as i64 - w[1][0] as i64 * w[0][1] as i64).sum::<i64>()
        };
        assert_eq!(rings.iter().map(|r| area(r).signum()).collect::<Vec<_>>(), [1, 1], "{rings:?}");
    }

    #[test]
    fn polygons_cut_at_a_polar_antimeridian_stay_on_their_side() {
        // North polar LAEA around 40°W (EPSG:3574), the quadrant left of its antimeridian (140°E, the
        // output's right edge). The antimeridian is a slit in the map, not its outline: what is
        // left of a polygon cut there ends on it, east of 140°E here and west of it past the edge.
        let view = ProjectedView {
            projjson: test_crs::projected(
                "Lambert Azimuthal Equal Area",
                test_crs::WGS84,
                &[("Latitude of natural origin", 90.0), ("Longitude of natural origin", -40.0)],
            ),
            bbox: [-2.45e6, 0.0, 0.0, 2.45e6],
            bearing: 0.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        let m = |lng: f64, lat: f64| [tile::mercator_x(lng), tile::mercator_y(lat)];
        // Rings (MVT orientation) across 140°E with a bay from the west that reaches past it, so
        // that what is left on either side meets the cut twice.
        for k in 0..8 {
            let (w, e, d) = (130.0 - k as f64, 150.0 + k as f64, k as f64 * 0.7);
            let ring = vec![
                m(w, 70.0 + d),
                m(e, 70.0 + d),
                m(e, 50.0 + d),
                m(w, 50.0 + d),
                m(w, 55.0 + d),
                m(145.0, 55.0 + d),
                m(145.0, 60.0 + d),
                m(w, 60.0 + d),
                m(w, 70.0 + d),
            ];
            // The world copy east of the cut, as the tiles of this view have it, and the one west.
            let east: Vec<[f64; 2]> = ring.iter().map(|p| [p[0] - 1.0, p[1]]).collect();
            let east = warp.project(mvt::GeomType::Polygon, vec![east], 1.0 / 256.0, 4096.0, 128.0);
            assert!(east.iter().flatten().all(|p| p[0] <= 4096), "east of 140°E, ring {k}: {east:?}");
            let west = warp.project(mvt::GeomType::Polygon, vec![ring], 1.0 / 256.0, 4096.0, 128.0);
            assert!(west.iter().flatten().all(|p| p[0] >= 4096), "west of 140°E, ring {k}: {west:?}");
        }
    }

    #[test]
    fn polar_views_interpolate_no_cell_across_the_unwrapping_cut() {
        // Antarctic polar stereographic: the meridian opposite the reference point runs from the
        // pole through the picture, where unwrapped longitudes jump by a world.
        let view = ProjectedView {
            projjson: test_crs::projected(
                "Polar Stereographic (variant B)",
                test_crs::WGS84,
                &[("Latitude of standard parallel", -71.0), ("Longitude of origin", 0.0)],
            ),
            bbox: [-4e6, -4e6, 4e6, 4e6],
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        for (i, m) in warp.pixel_world().enumerate() {
            let exact = warp.merc((i % 128) as f64 + 0.5, (i / 128) as f64 + 0.5);
            if m[0].is_finite() {
                assert!((m[0] - exact[0]).abs() < 0.01, "pixel {i}: {m:?} vs {exact:?}");
            }
        }
    }

    #[test]
    fn cell_owners_match_individual_pixels() {
        for bbox in [[-5., -5., 5., 5.], [173., -4., 187., 10.], [-180., -89., 180., 89.]] {
            let view = ProjectedView {
                projjson: test_crs::geographic(),
                bbox,
                bearing: 17.,
                width: 117,
                height: 89,
                pixel_ratio: 1.,
                margin: 3,
                tiled: false,
            };
            let (warp, _) = Warp::new(&view).unwrap();
            for zoom in [0, 2, 5, 12, 18] {
                let n = (1u64 << zoom) as f64;
                let owner = |[x, y]: [f64; 2]| {
                    if x.is_nan() {
                        return u32::MAX;
                    }
                    let x = warp.central_x.map_or(x, |c| x - (x - c).round());
                    ((x * n).floor() as i32 as u32).rotate_left(16) ^ ((y * n).floor() as i32 as u32)
                };
                let expected: Vec<_> = warp.pixel_world().map(owner).collect();
                let mut calls = 0;
                let actual: Vec<_> = warp
                    .owners(zoom, |m| {
                        calls += 1;
                        owner(m)
                    })
                    .collect();
                assert_eq!(actual, expected);
                if zoom == 2 && bbox[0] == -5. {
                    assert!(calls < expected.len() / 2);
                }
            }
        }
    }

    #[test]
    fn a_bearing_turns_the_view_around_its_center() {
        // Longlat 0°–10° at 10 px per degree, turned so that east is up.
        let view = ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            bearing: 90.0,
            width: 100,
            height: 100,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, mercator) = Warp::new(&view).unwrap();
        let s = warp.world_to_screen([tile::mercator_x(7.5), tile::mercator_y(4.0)]);
        assert!((s[0] - 60.0).abs() < 1e-6 && (s[1] - 25.0).abs() < 1e-6, "{s:?}");
        let p = warp.lnglat(s[0], s[1]).unwrap();
        assert!((p[0] - 7.5).abs() < 1e-9 && (p[1] - 4.0).abs() < 1e-9, "{p:?}");
        // Rasters are drawn by a Mercator camera turned the same way, which sees the whole output.
        assert_eq!(mercator.unwrap().bearing, 90.0);
        let polar = ProjectedView {
            projjson: test_crs::projected(
                "Polar Stereographic (variant B)",
                test_crs::WGS84,
                &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
            ),
            bbox: [0.0, -3e6, 2e6, -2e6],
            bearing: 40.0,
            width: 200,
            height: 100,
            pixel_ratio: 1.0,
            margin: 8,
            tiled: false,
        };
        let (warp, mercator) = Warp::new(&polar).unwrap();
        let m = mercator.unwrap();
        let t = Transform::unconstrained(m.center, m.zoom, m.bearing, m.width as f64, m.height as f64, m.pixel_ratio);
        for n in warp.pixel_world() {
            let s = t.world_to_screen([n[0] * t.world_size, n[1] * t.world_size]);
            assert!(
                s[0] >= 0.0 && s[0] <= m.width as f64 && s[1] >= 0.0 && s[1] <= m.height as f64,
                "{n:?} at {s:?} of {m:?}"
            );
        }
    }

    #[test]
    fn tiles_of_a_grid_level_share_their_zoom() {
        // Polar stereographic tiles at 70°N and 71°N: their local Mercator scales differ. Near the
        // pole the Mercator picture is coarser instead (its area is bounded), not the zoom.
        let warp = |x: f64, y: f64, side: f64| {
            let view = ProjectedView {
                projjson: test_crs::projected(
                    "Polar Stereographic (variant B)",
                    test_crs::WGS84,
                    &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
                ),
                bbox: [x, y, x + side, y + side],
                bearing: 0.0,
                width: 256,
                height: 256,
                pixel_ratio: 2.0,
                margin: 64,
                tiled: false,
            };
            let (warp, mercator) = Warp::new(&view).unwrap();
            (mercator.unwrap().zoom, warp.picture_ratio)
        };
        assert_eq!(warp(500e3, -2.2e6, 50e3).0, warp(500e3, -2.1e6, 50e3).0);
        let (far, near_pole) = (warp(500e3, -2.2e6, 500e3), warp(0.0, -500e3, 500e3));
        assert_eq!(far, (near_pole.0, 2.0));
        assert!(near_pole.1 < 2.0);
    }

    #[test]
    fn exact_pixels_reuse_invalid_results_and_bound_storage() {
        let cache = ExactPixels::default();
        let nodes = MAX_EXACT_SLOTS + 1;
        let get = |key, x, y, value| ExactCell::sample(cache.cell(key, nodes), x, y, || [value, 0.0])[0];
        assert!(get(0, 0, 0, f64::NAN).is_nan());
        assert!(get(0, 0, 0, 1.).is_nan());
        assert_eq!(get(0, GRID - 1, GRID - 1, 2.), 2.);
        // A different cell mapping to the same slot cannot read or evict the first.
        assert_eq!(get(MAX_EXACT_SLOTS, 0, 0, 3.), 3.);
        assert!(get(0, 0, 0, 4.).is_nan());
        for key in 1..MAX_EXACT_CELLS {
            get(key, 0, 0, 5.);
        }
        assert_eq!(get(MAX_EXACT_CELLS, 0, 0, 6.), 6.);
        assert_eq!(get(MAX_EXACT_CELLS, 0, 0, 7.), 7.);
        assert_eq!(get(0, GRID - 1, GRID - 1, 8.), 2.);
        assert_eq!(cache.count.get(), MAX_EXACT_CELLS);
        assert_eq!(cache.slots.get().unwrap().len(), MAX_EXACT_SLOTS);
    }

    #[test]
    fn globe_background_runs_match_pixel_world_for_both_margin_views() {
        // Include fractional device sizes, a cropped limb, both mesh
        // resolutions and the analytic disk at higher zooms.
        for (latitude, zoom, ratio, width, height, bearing) in [
            (0., 0., 1., 267, 205, 31.),
            (78., -0.5, 1.5, 267, 205, 31.),
            (-25., 1., 2., 267, 205, 31.),
            (0., 1.31, 1.25, 531, 211, 0.),
            (-63., 0.25, 0.8, 401, 247, 79.),
            (16., 3., 1., 731, 227, 125.),
            (0., 4., 1., 831, 113, 90.),
        ] {
            let view = View {
                center: [-175., latitude],
                zoom,
                bearing,
                width,
                height,
                pixel_ratio: ratio,
                margin: 17,
                tiled: false,
            };
            let (full, _) = Warp::new_globe(&view, 1.);
            let small = full.without_margin();
            for warp in [&small, &full, &full.without_margin()] {
                let expected: Vec<_> = warp.pixel_world().map(|p| p[0].is_finite()).collect();
                let mut actual = vec![false; expected.len()];
                for run in warp.globe_coverage() {
                    assert!(!run.is_empty());
                    assert!(actual[run.clone()].iter().all(|p| !*p));
                    actual[run.clone()].fill(true);
                }
                assert!(expected == actual, "latitude {latitude}, zoom {zoom}, DPR {ratio}, size {:?}", warp.size);
            }
            assert!(std::ptr::eq(small.globe_coverage(), full.without_margin().globe_coverage()));
        }
    }

    #[test]
    fn cropped_globe_uses_full_grid_for_the_limb_and_empty_cells() {
        let view = View {
            center: [12., 20.],
            zoom: 0.,
            bearing: 17.,
            width: 263,
            height: 241,
            pixel_ratio: 2.,
            margin: 37,
            tiled: false,
        };
        let (mut padded, _) = Warp::new_globe(&view, 1.);
        for empty in [false, true] {
            if empty {
                // Force the exact fallback used by cells with no visible corner.
                padded.nodes = Rc::new(Vec::new());
            }
            let compact = padded.without_margin();
            assert!(Rc::ptr_eq(&compact.limb, &padded.limb));
            assert!(Rc::ptr_eq(&compact.exact, &padded.exact));
            let m = padded.margin;
            for y in 0..compact.size[1] {
                let expected = padded.world_row(y + m, m, m + compact.size[0]);
                let actual = compact.world_row(y + compact.offset, compact.offset, compact.offset + compact.size[0]);
                assert!(
                    expected.map(|p| p.map(f64::to_bits)).eq(actual.map(|p| p.map(f64::to_bits))),
                    "row {y}, empty={empty}"
                );
            }
        }
    }

    #[test]
    fn without_margin_matches_cropped_padded_warp() {
        let views = [
            ProjectedView {
                projjson: test_crs::projected(
                    "Polar Stereographic (variant B)",
                    test_crs::WGS84,
                    &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
                ),
                bbox: [0.0, -3e6, 2e6, -2e6],
                bearing: 17.0,
                width: 63,
                height: 41,
                pixel_ratio: 1.5,
                margin: 13,
                tiled: false,
            },
            ProjectedView {
                projjson: test_crs::projected(
                    "Orthographic",
                    test_crs::WGS84,
                    &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 139.0)],
                ),
                bbox: [-8e6, -8e6, 8e6, 8e6],
                bearing: 23.0,
                width: 48,
                height: 48,
                pixel_ratio: 1.0,
                margin: 11,
                tiled: false,
            },
        ];
        for view in views {
            let (padded, _) = Warp::new(&view).unwrap();
            let compact = padded.without_margin();
            let m = padded.margin;
            assert_eq!(compact.size, [padded.size[0] - 2 * m, padded.size[1] - 2 * m]);
            assert_eq!(compact.margin, 0);
            let expected_world: Vec<[f64; 2]> = padded.inner_pixels().map(|(_, p)| p).collect();
            let actual_world: Vec<[f64; 2]> = compact.pixel_world().collect();
            assert_eq!(expected_world.len(), actual_world.len());
            for (e, a) in expected_world.iter().zip(&actual_world) {
                assert_eq!(e[0].to_bits(), a[0].to_bits());
                assert_eq!(e[1].to_bits(), a[1].to_bits());
            }
            let owner = |p: [f64; 2]| {
                if !p[0].is_finite() {
                    u32::MAX
                } else {
                    (((p[0] * 16.0).floor() as i32 & 0xff) as u32) << 8 | (((p[1] * 16.0).floor() as i32 & 0xff) as u32)
                }
            };
            let padded_owners: Vec<u32> = padded.owners(4, owner).collect();
            let expected_owners: Vec<u32> = (m..padded.size[1] - m)
                .flat_map(|y| {
                    padded_owners[y * padded.size[0] + m..y * padded.size[0] + padded.size[0] - m].iter().copied()
                })
                .collect();
            let actual_owners: Vec<u32> = compact.owners(4, owner).collect();
            assert_eq!(actual_owners, expected_owners);
            for p in [[0.5, 0.5], [0.42, 0.35], [0.88, 0.39]] {
                let s0 = padded.world_to_screen(p);
                let s1 = compact.world_to_screen(p);
                if s0[0].is_finite() {
                    assert_eq!((s0[0] - m as f64).to_bits(), s1[0].to_bits());
                    assert_eq!((s0[1] - m as f64).to_bits(), s1[1].to_bits());
                } else {
                    assert!(!s1[0].is_finite());
                }
            }
        }
    }

    #[test]
    fn interior_cells_emit_one_run_per_row() {
        let (warp, _) = Warp::new(&ProjectedView {
            projjson: test_crs::geographic(),
            bbox: [10., 10., 11., 11.],
            bearing: 0.,
            width: 139,
            height: 51,
            pixel_ratio: 1.,
            margin: 3,
            tiled: false,
        })
        .unwrap();
        let warp = warp.without_margin();
        let mut runs = Vec::new();
        warp.for_each_owner_run(1, |_| 7, |y, x, end, id| runs.push((y, x, end, id)));
        assert_eq!(runs, (0..51).map(|y| (y, 0, 139, 7)).collect::<Vec<_>>());
    }

    #[test]
    fn owner_runs_match_pixel_owners_and_masks() {
        let views = [
            Warp::new(&ProjectedView {
                projjson: test_crs::projected(
                    "Polar Stereographic (variant B)",
                    test_crs::WGS84,
                    &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
                ),
                bbox: [0.0, -3e6, 2e6, -2e6],
                bearing: 33.0,
                width: 113,
                height: 97,
                pixel_ratio: 1.0,
                margin: 9,
                tiled: false,
            })
            .unwrap()
            .0,
            Warp::new_globe(
                &View {
                    center: [15.0, 45.0],
                    zoom: 1.5,
                    bearing: 17.0,
                    width: 109,
                    height: 91,
                    pixel_ratio: 1.0,
                    margin: 7,
                    tiled: false,
                },
                1.0,
            )
            .0
            .without_margin(),
            // Entirely empty cells on both sides, with partial cells along the limb.
            Warp::new_globe(
                &View {
                    center: [179.0, 8.0],
                    zoom: 0.25,
                    bearing: 37.0,
                    width: 313,
                    height: 157,
                    pixel_ratio: 1.5,
                    margin: 11,
                    tiled: false,
                },
                1.0,
            )
            .0
            .without_margin(),
        ];
        for warp in &views {
            let [w, h] = warp.size;
            let count = 16usize;
            let lookup = |p: [f64; 2]| {
                if !p[0].is_finite() {
                    u32::MAX
                } else {
                    let tx = (p[0] * 16.0).floor() as i32;
                    let ty = (p[1] * 16.0).floor() as i32;
                    ((tx.rem_euclid(4) * 4 + ty.rem_euclid(4)) as u32) % count as u32
                }
            };
            let expected: Vec<u32> = warp.owners(4, lookup).collect();
            let mut from_runs = vec![u32::MAX; w * h];
            warp.for_each_owner_run(4, lookup, |y, x0, x1, id| {
                assert!(x0 < x1 && x1 <= w && y < h);
                from_runs[y * w + x0..y * w + x1].fill(id);
            });
            assert_eq!(from_runs, expected);
            let masks_expected = crate::render::raster::Mask::from_owners(w, h, count, expected.iter().copied());
            let masks_actual = crate::render::raster::Mask::from_owner_runs(w, h, count, |emit| {
                warp.for_each_owner_run(4, lookup, emit);
            });
            for id in 0..count {
                for y in 0..h {
                    for x in 0..w {
                        assert_eq!(masks_actual[id].get(x, y), masks_expected[id].get(x, y));
                    }
                }
            }
        }
    }

    #[test]
    fn cell_corner_bbox_matches_full_pixel_scan() {
        let cases = [
            Warp::new(&ProjectedView {
                projjson: test_crs::projected(
                    "Polar Stereographic (variant B)",
                    test_crs::WGS84,
                    &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
                ),
                bbox: [0.0, -3e6, 2e6, -2e6],
                bearing: 37.0,
                width: 131,
                height: 117,
                pixel_ratio: 1.0,
                margin: 5,
                tiled: false,
            })
            .unwrap(),
            Warp::new_globe(
                &View {
                    center: [13.4, 52.5],
                    zoom: 2.0,
                    bearing: 25.0,
                    width: 125,
                    height: 103,
                    pixel_ratio: 1.0,
                    margin: 6,
                    tiled: false,
                },
                1.0,
            ),
        ];
        // North-up rows near the limb, poles and longitude cut. A fractional
        // pixel ratio and non-grid margin also exercise partial mesh cells.
        let north_up = [([36.5, 19.3], 1.31), ([179.95, 0.], 0.7), ([-179.9, -38.], 0.85), ([15., 70.], -0.5)].map(
            |(center, zoom)| {
                Warp::new_globe(
                    &View {
                        center,
                        zoom,
                        bearing: 0.,
                        width: 357,
                        height: 191,
                        pixel_ratio: 1.5,
                        margin: 7,
                        tiled: false,
                    },
                    1.,
                )
            },
        );
        for (warp, merc) in cases.into_iter().chain(north_up) {
            let m = merc.unwrap();
            let (sin, cos) = (-m.bearing.to_radians()).sin_cos();
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            let mut all_valid = true;
            for n in warp.pixel_world() {
                if !n[0].is_finite() {
                    all_valid = false;
                    continue;
                }
                let r = [n[0] * cos - n[1] * sin, n[0] * sin + n[1] * cos];
                (x0, y0, x1, y1) = (x0.min(r[0]), y0.min(r[1]), x1.max(r[0]), y1.max(r[1]));
            }
            assert_eq!(warp.all_valid, all_valid);
            let (w, h) = ((x1 - x0) * 512.0 * 2f64.powf(m.zoom), (y1 - y0) * 512.0 * 2f64.powf(m.zoom));
            let max_area = MAX_PICTURE_AREA * warp.css_size[0] * warp.css_size[1];
            let scale = if w * h > max_area { (max_area / (w * h)).sqrt() } else { 1.0 };
            let pad = 2 * (1.0 / scale).ceil() as u32;
            assert_eq!(m.width, w.ceil() as u32 + pad);
            assert_eq!(m.height, h.ceil() as u32 + pad);
            let (rx, ry) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            let (mx, my) = (rx * cos + ry * sin, ry * cos - rx * sin);
            assert!((m.center[0] - (mx * 360.0 - 180.0)).abs() < 1e-12);
            assert!((m.center[1] - tile::mercator_lat(my)).abs() < 1e-12);
        }
    }

    #[test]
    fn coarse_to_fine_mesh_stays_within_subpixel_tolerance() {
        let laea = test_crs::projected(
            "Lambert Azimuthal Equal Area",
            test_crs::WGS84,
            &[("Latitude of natural origin", 52.0), ("Longitude of natural origin", 10.0)],
        );
        let polar = test_crs::projected(
            "Polar Stereographic (variant B)",
            test_crs::WGS84,
            &[("Latitude of standard parallel", 70.0), ("Longitude of origin", -45.0)],
        );
        let views = [
            ProjectedView {
                projjson: laea,
                bbox: [220_000.0, 50_000.0, 224_000.0, 54_000.0],
                bearing: 17.0,
                width: 256,
                height: 256,
                pixel_ratio: 1.0,
                margin: 16,
                tiled: false,
            },
            ProjectedView {
                projjson: polar,
                bbox: [0.0, -3e6, 2e6, -2e6],
                bearing: 37.0,
                width: 192,
                height: 160,
                pixel_ratio: 1.0,
                margin: 8,
                tiled: false,
            },
        ];
        for view in views {
            let (warp, merc) = Warp::new(&view).unwrap();
            let m = merc.unwrap();
            let px_per_world = 512.0 * 2f64.powf(m.zoom) * warp.pixel_ratio;
            let rows = warp.nodes.len() / warp.cols;
            for j in 0..rows {
                for i in 0..warp.cols {
                    let stored = warp.nodes[j * warp.cols + i];
                    let exact = warp.merc((i * GRID) as f64, (j * GRID) as f64);
                    assert_eq!(stored[0].is_finite(), exact[0].is_finite());
                    if exact[0].is_finite() {
                        let err_px = (stored[0] - exact[0]).hypot(stored[1] - exact[1]) * px_per_world;
                        assert!(err_px <= 0.01, "node ({i},{j}) err_px={err_px}");
                    }
                }
            }
        }
    }

    #[test]
    fn projected_coverage_matches_pixel_samples_and_unpruned_boundary() {
        for (ellipsoid, lat, bearing, ratio) in [
            (r#""radius":6378137"#, 0.0, 0.0, 1.0),
            (r#""radius":6378137"#, 84.0, 31.0, 1.5),
            (r#""radius":6378137"#, -45.0, -137.0, 2.0),
            (test_crs::WGS84, 35.0, 23.0, 1.0),
        ] {
            let view = ProjectedView {
                projjson: test_crs::projected(
                    "Orthographic",
                    ellipsoid,
                    &[
                        ("Latitude of natural origin", lat),
                        ("Longitude of natural origin", 179.99),
                        ("False easting", 500_000.0),
                        ("False northing", -350_000.0),
                    ],
                ),
                bbox: [-9e6, -6e6, 7e6, 8e6],
                bearing,
                width: 131,
                height: 93,
                pixel_ratio: ratio,
                margin: 11,
                tiled: false,
            };
            let (full, _) = Warp::new(&view).unwrap();
            for warp in [&full, &full.without_margin()] {
                assert_eq!(warp.orthographic_sphere().is_some(), ellipsoid != test_crs::WGS84);
                let mut covered = vec![false; warp.size[0] * warp.size[1]];
                warp.for_each_covered_run(|run| {
                    assert!(!run.is_empty());
                    for i in run {
                        assert!(!covered[i], "duplicate coverage at {i}");
                        covered[i] = true;
                    }
                });
                assert!(covered.iter().copied().eq(warp.pixel_world().map(|p| p[0].is_finite())));
                let reference = warp.sample_boundary(None);
                assert!(!reference.is_empty());
                assert_eq!(warp.boundary_pixels(), reference);
            }
        }
    }

    #[test]
    fn boundary_skips_no_pixel_of_any_domain() {
        // Every pixel of the view, without skipping cells.
        for (method, lat, bbox) in [
            ("Orthographic", Some(35.0), [-9e6, -7e6, 8e6, 9e6]),
            ("Lambert Azimuthal Equal Area", Some(52.0), [-1.6e7, -1.4e7, 1.5e7, 1.6e7]),
            ("Azimuthal Equidistant", Some(30.0), [-2.4e7, -2.2e7, 2.3e7, 2.5e7]),
            ("Robinson", None, [-2e7, -1.1e7, 1.9e7, 1.2e7]),
            ("Mollweide", None, [-2.1e7, -1.1e7, 1.9e7, 1.2e7]),
            ("Sinusoidal", None, [-2.2e7, -1.2e7, 2.1e7, 1.1e7]),
        ] {
            let mut params = vec![("Longitude of natural origin", 20.0)];
            params.extend(lat.map(|v| ("Latitude of natural origin", v)));
            for (bearing, zoom) in [(0.0, 1.0), (33.0, 1.0), (0.0, 0.15)] {
                let view = ProjectedView {
                    projjson: test_crs::projected(method, test_crs::WGS84, &params),
                    bbox: bbox.map(|v| v / zoom),
                    bearing,
                    width: 150,
                    height: 110,
                    pixel_ratio: 1.0,
                    margin: 5,
                    tiled: false,
                };
                let (warp, _) = Warp::new(&view).unwrap();
                let ([w, h], m, o) = (warp.size, warp.margin, warp.offset);
                let inside = |x: f64, y: f64| warp.projected_lnglat(x + o as f64, y + o as f64).is_some();
                let mut expected = Vec::new();
                for y in m..h - m {
                    for x in m..w - m {
                        let [fx, fy] = [x as f64, y as f64];
                        let center = inside(fx + 0.5, fy + 0.5);
                        if [(0., 0.), (1., 0.), (0., 1.), (1., 1.)].iter().all(|d| inside(fx + d.0, fy + d.1) == center)
                        {
                            continue;
                        }
                        let samples = (0..16)
                            .filter(|i| inside(fx + ((i % 4) as f64 + 0.5) / 4.0, fy + ((i / 4) as f64 + 0.5) / 4.0))
                            .count() as u8;
                        if samples != if center { 16 } else { 0 } {
                            expected.push((y * w + x, samples, center));
                        }
                    }
                }
                assert!(!expected.is_empty(), "{method}");
                let mut actual: Vec<_> =
                    warp.boundary_pixels().iter().map(|b| (b.idx, b.cov16, b.center_inside)).collect();
                actual.sort_unstable();
                assert_eq!(actual, expected, "{method} {bearing} {zoom}");
            }
        }
    }

    #[test]
    fn boundary_aa_preserves_translucent_surface_opacity_across_horizon() {
        let ortho = test_crs::projected(
            "Orthographic",
            test_crs::WGS84,
            &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0)],
        );
        let e = 7_000_000.0;
        let view = ProjectedView {
            projjson: ortho,
            bbox: [-e, -e, e, e],
            bearing: 0.0,
            width: 128,
            height: 128,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        // Uniform 50%-opaque premultiplied surface spanning both sides of the horizon (e.g. heatmap).
        let mut target = Target::cleared(128, 128, [128, 0, 0, 128]);
        warp.apply_boundary_aa(&mut target);
        let pixels = warp.boundary_pixels();
        assert!(pixels.iter().any(|bp| !bp.center_inside && bp.cov16 > 0));
        for bp in pixels {
            let expected = (128.0 * (bp.cov16 as f32 / 16.0)).round() as u8;
            let got = target.px[bp.idx][3];
            assert!(
                got.abs_diff(expected) <= 1,
                "cov16={} center_inside={}: expected alpha ~{expected}, got {got}",
                bp.cov16,
                bp.center_inside
            );
        }
    }

    #[test]
    fn orthographic_limb_without_valid_pixel_centers_is_empty() {
        let projjson = test_crs::projected(
            "Orthographic",
            test_crs::WGS84,
            &[("Latitude of natural origin", 0.0), ("Longitude of natural origin", 0.0)],
        );
        let r = 6_378_137.0;
        // 8x8 at 100 m/px starting 1 m inside the limb on y = 0: grid corner (0, 0) is inside the
        // disk (x = R - 1, y = 0), while every pixel center has x >= R + 49 and falls outside.
        let outside = ProjectedView {
            projjson: projjson.clone(),
            bbox: [r - 1.0, -800.0, r + 799.0, 0.0],
            bearing: 0.0,
            width: 8,
            height: 8,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (empty, merc) = Warp::new(&outside).unwrap();
        assert!(empty.is_empty());
        assert!(merc.is_none());

        // Shifting 100 m inward brings the leftmost column of 8 pixel centers inside the limb.
        let inside = ProjectedView { bbox: [r - 101.0, -800.0, r + 699.0, 0.0], ..outside };
        let (warp, merc) = Warp::new(&inside).unwrap();
        assert!(!warp.is_empty());
        assert!(merc.is_some());
        let valid: Vec<usize> =
            warp.pixel_world().enumerate().filter_map(|(i, p)| p[0].is_finite().then_some(i)).collect();
        assert_eq!(valid, (0..8).map(|y| y * 8).collect::<Vec<_>>());
    }

    #[test]
    fn globe_fast_helpers_match_separate_projection_methods() {
        for (center, zoom, bearing, globeness) in [
            ([0.0, 0.0], 1.6, 0.0, 1.0),
            ([0.0, 60.0], 1.6, 27.0, 1.0),
            ([170.0, -30.0], 3.0, -15.0, 1.0),
            ([10.0, 45.0], 5.5, 12.0, 0.5),
        ] {
            let view =
                View { center, zoom, bearing, width: 512, height: 512, pixel_ratio: 1.0, margin: 0, tiled: false };
            let (warp, _) = Warp::new_globe(&view, globeness);
            for mx in [-0.2, 0.05, 0.25, 0.45, 0.5, 0.55, 0.75, 0.95, 1.2] {
                for my in [0.05, 0.25, 0.5, 0.75, 0.95] {
                    let p = [mx, my];
                    let (dr, occ, corr) = warp.globe_perspective_info(p);
                    let ref_dr = warp.globe_perspective_scale(p);
                    let (vertex, inv_depth) = warp.globe_symbol_vertex(p);
                    let screen = warp.world_to_screen(p);
                    assert_eq!(vertex.map(f64::is_finite), screen.map(f64::is_finite));
                    if screen[0].is_finite() {
                        assert_eq!(vertex, screen);
                        assert!((inv_depth as f64 - ref_dr).abs() < 1e-6);
                    }
                    let ref_occ = warp.on_map(p).is_none();
                    let ref_corr = warp.globe_pitched_correction(p);
                    assert!((dr - ref_dr).abs() < 1e-11, "dr mismatch at {p:?}: {dr} vs {ref_dr}");
                    assert_eq!(occ, ref_occ, "occ mismatch at {p:?} (g={globeness})");
                    assert!((corr - ref_corr).abs() < 1e-11, "corr mismatch at {p:?}: {corr} vs {ref_corr}");
                    if globeness == 1.0 {
                        let (scr, vis) = warp.globe_pure_project_screen(p);
                        let ref_vis = warp.in_domain(p);
                        assert_eq!(vis, ref_vis, "vis mismatch at {p:?}");
                        let (clip, _) = warp.globe_rotate_clip(p, 0., 0.).unwrap();
                        let ref_scr = warp.globe_clip_to_screen(clip);
                        assert!(
                            (scr[0] - ref_scr[0]).abs() < 1e-9 && (scr[1] - ref_scr[1]).abs() < 1e-9,
                            "screen mismatch at {p:?}: {scr:?} vs {ref_scr:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn globe_interior_skip_matches_full_pixel_scan() {
        for globeness in [0.1, 0.5, 1.0] {
            for lat in [-85.0, 0.0, 80.0] {
                for lon in [-179.5, 15.0] {
                    for zoom in [-0.5, 1.0] {
                        for bearing in [0.0, 37.0, 90.0] {
                            let view = View {
                                center: [lon, lat],
                                zoom,
                                bearing,
                                width: 96,
                                height: 96,
                                pixel_ratio: 1.0,
                                margin: 0,
                                tiled: false,
                            };
                            let (warp, merc) = Warp::new_globe(&view, globeness);
                            let (sin, cos) = (-bearing.to_radians()).sin_cos();
                            let (mut fx0, mut fy0, mut fx1, mut fy1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                            let mut f_all_valid = true;
                            for p in warp.pixel_world() {
                                if !p[0].is_finite() {
                                    f_all_valid = false;
                                    continue;
                                }
                                let r = [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos];
                                (fx0, fy0, fx1, fy1) = (fx0.min(r[0]), fy0.min(r[1]), fx1.max(r[0]), fy1.max(r[1]));
                            }
                            assert_eq!(
                                warp.all_valid, f_all_valid,
                                "all_valid mismatch g={globeness} lat={lat} lon={lon} z={zoom} b={bearing}"
                            );
                            if let Some(m) = merc {
                                let z_eff = zoom.max(tile::MIN_ZOOM);
                                let fw = (fx1 - fx0) * 512.0 * 2f64.powf(z_eff);
                                let fh = (fy1 - fy0) * 512.0 * 2f64.powf(z_eff);
                                let max_area = MAX_PICTURE_AREA * 96.0 * 96.0;
                                let scale = if fw * fh > max_area { (max_area / (fw * fh)).sqrt() } else { 1.0 };
                                let pad = ((1.0 / scale).ceil() as u32).saturating_mul(2);
                                let expected_w = (fw.ceil() as u32).saturating_add(pad);
                                let expected_h = (fh.ceil() as u32).saturating_add(pad);
                                let (rx, ry) = ((fx0 + fx1) / 2.0, (fy0 + fy1) / 2.0);
                                let (mx, my) = (rx * cos + ry * sin, ry * cos - rx * sin);
                                let expected_center = [mx * 360.0 - 180.0, tile::mercator_lat(my)];
                                assert_eq!(
                                    (m.width, m.height),
                                    (expected_w, expected_h),
                                    "merc size mismatch g={globeness} lat={lat} lon={lon} z={zoom} b={bearing}"
                                );
                                assert!(
                                    (m.center[0] - expected_center[0]).abs() < 1e-12
                                        && (m.center[1] - expected_center[1]).abs() < 1e-12,
                                    "merc center mismatch g={globeness} lat={lat} lon={lon} z={zoom} b={bearing}: {:?} vs {:?}",
                                    m.center,
                                    expected_center,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
