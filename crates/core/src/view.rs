//! Static camera calculations shared by the host bindings. All dimensions are CSS pixels.
//! Pixel ratio and margin apply after fitting the box.

use crate::{View, tile};
use std::f64::consts::PI;

impl View {
    /// The XYZ tile `z/x/y` rendered as a `tile_size`-pixel square image (`tiled`).
    pub fn tile(z: u8, x: u32, y: u32, tile_size: u32) -> Self {
        MercatorCamera::tile(z, x, y, tile_size).into_view(true)
    }

    /// A square XYZ tile if the coordinates and size are in the renderer's range.
    pub fn checked_tile(z: u32, x: u32, y: u32, size: u32) -> Option<Self> {
        Some(MercatorCamera::checked_tile(z, x, y, size)?.into_view(true))
    }

    /// Fit a geographic box in Web Mercator, crossing the antimeridian when west exceeds east.
    /// `size` is the long side in CSS pixels. Empty projected extents have no view.
    pub fn fit_lng_lat(bbox: [f64; 4], size: u32) -> Option<Self> {
        Some(MercatorCamera::fit_lng_lat(bbox, size)?.into_view(false))
    }
}

/// Intermediate camera for bindings. Leave the inverse Mercator step to the host.
/// A one-ULP change in latitude from a different libm or degrees conversion can
/// move a tile edge across a pixel rounding boundary.
#[doc(hidden)]
pub struct MercatorCamera {
    pub lng: f64,
    /// World coordinate, 0 at the north edge and 1 at the south edge.
    pub y: f64,
    pub zoom: f64,
    pub width: u32,
    pub height: u32,
}

impl MercatorCamera {
    fn into_view(self, tiled: bool) -> View {
        View {
            center: [self.lng, tile::mercator_lat(self.y)],
            zoom: self.zoom,
            bearing: 0.0,
            width: self.width,
            height: self.height,
            pixel_ratio: 1.0,
            margin: 0,
            tiled,
        }
    }

    fn tile(z: u8, x: u32, y: u32, size: u32) -> Self {
        let n = (1u64 << z) as f64;
        Self {
            lng: (x as f64 + 0.5) / n * 360.0 - 180.0,
            y: (y as f64 + 0.5) / n,
            zoom: z as f64 + (size as f64 / 512.0).log2(),
            width: size,
            height: size,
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
        // Keep the operation order of the host fit calculations, including near
        // half-pixel boundaries. The renderer uses a differently rounded form.
        let world_y = |lat: f64| {
            const LIMIT: f64 = 85.0511287798066;
            let lat = lat.clamp(-LIMIT, LIMIT);
            (1.0 - (PI / 4.0 + lat * PI / 360.0).tan().ln() / PI) / 2.0
        };
        let (y0, y1) = (world_y(north), world_y(south));
        let (dx, dy) = ((east - west) / 360.0, y1 - y0);
        if !(dx > 0.0 && dx.is_finite() && dy > 0.0 && size > 0) {
            return None;
        }
        let (width, height, scale) = fit_size(dx, dy, size);
        let lng = (west + east) / 2.0;
        Some(Self {
            lng: if lng > 180.0 { lng - 360.0 } else { lng },
            y: (y0 + y1) / 2.0,
            zoom: (scale / 512.0).log2(),
            width,
            height,
        })
    }
}

/// CSS pixels added to a fitted side before rounding, far above the floating-point error of a box at
/// any tile zoom. Without it a side of exactly n.5 (two tiles at an odd size) rounds up or down with
/// the platform's `tan` and `ln`, so Wasm and native builds return different sizes.
const SIDE_TOLERANCE: f64 = 1e-3;

/// Preserve the unrounded scale for zoom even when the short side rounds up to one pixel.
pub(crate) fn fit_size(dx: f64, dy: f64, size: u32) -> (u32, u32, f64) {
    let scale = size as f64 / dx.max(dy);
    let side = |d: f64| ((d * scale + SIDE_TOLERANCE).round() as u32).max(size.min(1));
    (side(dx), side(dy), scale)
}
