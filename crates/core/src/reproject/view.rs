//! [`ProjectedView`] builders for target-CRS rendering.

use crate::projection::Projection;
use crate::{Error, View};
use ml2d_projection::TileMatrixSet;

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
