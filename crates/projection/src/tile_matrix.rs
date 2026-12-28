//! OGC 2D TileMatrixSet and MapLibre quad tile grids.

use crate::projjson::northing_first;
use crate::{Error, unsupported};
use serde_json::Value as J;

/// The tile grid of a CRS, which a CRS does not have by itself: tiles `z/x/y` (x east, y south)
/// and the zoom-0 scale for a MapLibre camera.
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
        let bad = |m: &str| unsupported(format!("tile matrix set: {m}"));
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
            _ => northing_first(projjson),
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

    /// The box of tile `z/x/y` in CRS units (`[min_x, min_y, max_x, max_y]`), and its height over
    /// its width.
    pub fn tile(&self, z: u32, x: u32, y: u32) -> Result<([f64; 4], f64), Error> {
        let outside = || unsupported(format!("tile {z}/{x}/{y} is not of the grid"));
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

    /// CRS units of a CSS pixel of a MapLibre camera at zoom 0, where a tile of the first level is
    /// 512 CSS pixels wide (tile 0/0/0 of GL JS's grid).
    pub fn unit_at_zoom0(&self) -> f64 {
        match self {
            TileMatrixSet::Quad { extent_at_zoom0, .. } => extent_at_zoom0 / 512.0,
            TileMatrixSet::Matrices(levels) => levels[0].cell_size * levels[0].tile_width as f64 / 512.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TileMatrixSet;
    use crate::test_crs;

    #[test]
    fn quad_grid_tiles_and_bounds() {
        let grid = TileMatrixSet::parse(r#"{"origin":[130,42],"extentAtZoom0":8}"#, "").unwrap();
        assert_eq!(grid.tile(2, 1, 3).unwrap(), ([132.0, 34.0, 134.0, 36.0], 1.0));
        assert_eq!(grid.unit_at_zoom0(), 8.0 / 512.0);
        assert!(grid.tile(2, 4, 0).is_err());
        assert!(grid.tile(31, 0, 0).is_err());
    }

    #[test]
    fn ogc_grid_axes_and_compound_crs() {
        let geographic = test_crs::geographic();
        let level = |z: u32| {
            let n = 1u64 << z;
            format!(
                r#"{{"id":"{z}","cellSize":{},"pointOfOrigin":[-180,90],"tileWidth":256,"tileHeight":256,"matrixWidth":{},"matrixHeight":{n}}}"#,
                0.703125 / n as f64,
                2 * n
            )
        };
        let crs84 = format!(r#"{{"orderedAxes":["Lon","Lat"],"tileMatrices":[{},{}]}}"#, level(0), level(1));
        let grid = TileMatrixSet::parse(&crs84, &geographic).unwrap();
        assert_eq!(grid.tile(0, 1, 0).unwrap(), ([0.0, -90.0, 180.0, 90.0], 1.0));
        assert_eq!(grid.tile(1, 3, 1).unwrap().0, [90.0, -90.0, 180.0, 0.0]);
        assert!(grid.tile(0, 2, 0).is_err() && grid.tile(0, 0, 1).is_err() && grid.tile(2, 0, 0).is_err());
        assert_eq!(grid.unit_at_zoom0(), 180.0 / 512.0);

        // CompoundCRS and BoundCRS unwrap to the horizontal CRS before inspecting axis direction.
        let m = r#"{"tileMatrices":[{"cellSize":1,"pointOfOrigin":[-90,-180],"cornerOfOrigin":"bottomLeft","tileWidth":10,"tileHeight":20,"matrixWidth":36,"matrixHeight":9}]}"#;
        let compound = r#"{"type":"CompoundCRS","components":[{"type":"GeographicCRS","coordinate_system":{"axis":[{"direction":"north"},{"direction":"east"}]}},{"type":"VerticalCRS"}]}"#;
        let bound = r#"{"type":"BoundCRS","source_crs":{"type":"ProjectedCRS","coordinate_system":{"axis":[{"direction":"north"},{"direction":"east"}]}}}"#;
        for crs in [compound, bound] {
            let grid = TileMatrixSet::parse(m, crs).unwrap();
            assert_eq!(grid.tile(0, 2, 1).unwrap(), ([-160.0, -70.0, -150.0, -50.0], 2.0));
        }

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
}
