//! Static camera calculations shared by the host bindings. All dimensions are CSS pixels.
//! Pixel ratio and margin apply after fitting the box.

use crate::{View, tile};

impl View {
    /// The XYZ tile `z/x/y` rendered as a `tile_size`-pixel square image (`tiled`).
    pub fn tile(z: u8, x: u32, y: u32, tile_size: u32) -> Self {
        let n = (1u64 << z) as f64;
        let lng = (x as f64 + 0.5) / n * 360.0 - 180.0;
        let lat = tile::mercator_lat((y as f64 + 0.5) / n);
        Self {
            center: [lng, lat],
            zoom: z as f64 + (tile_size as f64 / 512.0).log2(),
            bearing: 0.0,
            width: tile_size,
            height: tile_size,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: true,
        }
    }

    /// A square XYZ tile if the coordinates and size are in the renderer's range.
    pub fn checked_tile(z: u32, x: u32, y: u32, size: u32) -> Option<Self> {
        if z > u32::from(tile::MAX_TILE_ZOOM) || x >= 1 << z || y >= 1 << z || size == 0 {
            return None;
        }
        Some(Self::tile(z as u8, x, y, size))
    }

    /// Fit [west, south, east, north] in Web Mercator, with `size` CSS pixels on the long side.
    /// West greater than east crosses the antimeridian. Empty projected extents have no view.
    pub fn fit_lng_lat([west, south, mut east, north]: [f64; 4], size: u32) -> Option<Self> {
        if east < west {
            east += 360.0;
        }
        // Clamp to the exact edge of a Web Mercator world before measuring the extent.
        const LIMIT: f64 = 85.0511287798066;
        let y0 = tile::mercator_y(north.clamp(-LIMIT, LIMIT));
        let y1 = tile::mercator_y(south.clamp(-LIMIT, LIMIT));
        let (dx, dy) = ((east - west) / 360.0, y1 - y0);
        if !(dx > 0.0 && dx.is_finite() && dy > 0.0 && size > 0) {
            return None;
        }
        let (width, height, scale) = fit_size(dx, dy, size);
        let lng = (west + east) / 2.0;
        Some(Self {
            center: [if lng > 180.0 { lng - 360.0 } else { lng }, tile::mercator_lat((y0 + y1) / 2.0)],
            zoom: (scale / 512.0).log2(),
            bearing: 0.0,
            width,
            height,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        })
    }
}

/// Preserve the unrounded scale for zoom even when the short side rounds up to one pixel.
pub(crate) fn fit_size(dx: f64, dy: f64, size: u32) -> (u32, u32, f64) {
    let scale = size as f64 / dx.max(dy);
    // Half-pixel ties can fall just below the boundary after Mercator projection.
    // Apply the same tolerance in CSS pixels for all hosts and projected boxes.
    const SIDE_TOLERANCE: f64 = 1e-3;
    let side = |d: f64| ((d * scale + SIDE_TOLERANCE).round() as u32).max(size.min(1));
    (side(dx), side(dy), scale)
}
