//! Tile IDs, Web Mercator math, visible tile covering and tile URL templates.

use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl TileId {
    pub fn parent_at(&self, z: u8) -> TileId {
        let d = self.z - z;
        TileId { z, x: self.x >> d, y: self.y >> d }
    }
}

/// A tile as rendered: `canonical` data drawn at `overscaled_z`, shifted by `wrap` worlds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RenderTile {
    pub overscaled_z: u8,
    pub wrap: i32,
    pub canonical: TileId,
}

pub fn mercator_x(lng: f64) -> f64 {
    (180.0 + lng) / 360.0
}

pub fn mercator_y(lat: f64) -> f64 {
    (180.0 - (180.0 / PI) * (PI / 4.0 + lat * PI / 360.0).tan().ln()) / 360.0
}

pub use ml2d_projection::mercator_lat;

/// Linear X coordinate in unit world space for the built-in `identity` projection (`-90..90` → `0..1`).
pub fn identity_x(lng: f64) -> f64 {
    (lng + 90.0) / 180.0
}

/// Linear Y coordinate in unit world space for the built-in `identity` projection (`90..-90` → `0..1`).
pub fn identity_y(lat: f64) -> f64 {
    (90.0 - lat) / 180.0
}

pub const MAX_LAT: f64 = 85.051129;
/// MapLibre's minimum zoom: views are clamped to it.
pub const MIN_ZOOM: f64 = -2.0;
/// Highest tile zoom whose world width (`1i32 << z`) fits in a signed 32-bit integer.
pub const MAX_TILE_ZOOM: u8 = 30;

/// A fixed Mercator world origin in CSS pixels and an absolute device pixel
/// offset. Keep the two apart until after scaling, including at fractional DPR.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PixelPan {
    pub origin: [f64; 2],
    pub offset: [i32; 2],
}

impl PixelPan {
    pub fn center(self, ratio: f64) -> [f64; 2] {
        std::array::from_fn(|i| self.origin[i] + self.offset[i] as f64 / ratio)
    }
}

/// The ground that a tilted camera shows beyond the view from above.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reach {
    /// Whole output pixels that the picture of the ground has more on each side in both directions.
    pub(crate) margin: [f64; 2],
    /// The corners of the ground that shows, in pixels of that picture. They go around it clockwise.
    pub(crate) corners: Vec<[f64; 2]>,
}

impl PartialEq for Transform {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            zoom,
            world_size,
            center,
            pan,
            bearing_deg,
            bearing_rad,
            roll_deg,
            width,
            height,
            pixel_ratio,
            viewport_size,
            reach,
            rot,
            warp,
            identity,
        } = self;
        *zoom == other.zoom
            && *world_size == other.world_size
            && *center == other.center
            && *pan == other.pan
            && *bearing_deg == other.bearing_deg
            && *bearing_rad == other.bearing_rad
            && *roll_deg == other.roll_deg
            && *width == other.width
            && *height == other.height
            && *pixel_ratio == other.pixel_ratio
            && *viewport_size == other.viewport_size
            && *reach == other.reach
            && *rot == other.rot
            && *identity == other.identity
            // Another warp can differ in anything.
            && match (warp, &other.warp) {
                (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b),
                (a, b) => a.is_none() && b.is_none(),
            }
    }
}

/// Camera for a 2D Web Mercator map: world coordinates are in CSS pixels at `zoom`
/// (world is `512 * 2^zoom` wide), screen coordinates in device pixels.
#[derive(Debug, Clone)]
pub struct Transform {
    pub zoom: f64,
    pub world_size: f64,
    /// World-pixel position of the screen center.
    pub center: [f64; 2],
    pub(crate) pan: Option<PixelPan>,
    /// How far the map is turned on the screen: the bearing and the roll. What GL JS calls the bearing is `heading_deg`.
    pub bearing_deg: f64,
    /// The negative of `bearing_deg`.
    pub bearing_rad: f64,
    /// The part of `bearing_deg` that turns the screen after the camera is tilted.
    pub roll_deg: f64,
    pub width: f64,
    pub height: f64,
    pub pixel_ratio: f64,
    /// Original viewport size, preserved for raster pixel alignment when adding coverage.
    pub(crate) viewport_size: [f64; 2],
    /// With it, `width` and `height` are those of the picture of the ground.
    pub(crate) reach: Option<Reach>,
    /// `sin_cos` of `bearing_rad` and of `-bearing_rad`, for per-point projections.
    rot: [(f64, f64); 2],
    /// Set on the transform symbols are placed and drawn with in a projected view: world
    /// positions then map to the projected output instead (see `crate::reproject`).
    warp: Option<std::rc::Rc<crate::reproject::Warp>>,
    /// True for the built-in `identity` projection (`[-90..90]×[-90..90]` square, no wrapping).
    pub identity: bool,
}

impl Transform {
    /// The same view with `roll` of its turn after the tilt.
    pub(crate) fn rolled(self, roll_deg: f64) -> Self {
        Self { roll_deg, ..self }
    }

    /// The bearing of the camera, for style filters and for what follows the viewport on the ground.
    pub fn heading_deg(&self) -> f64 {
        self.bearing_deg - self.roll_deg
    }

    /// The negative of `heading_deg`, like `bearing_rad`.
    pub fn heading_rad(&self) -> f64 {
        if self.roll_deg == 0. { self.bearing_rad } else { self.bearing_rad + self.roll_deg.to_radians() }
    }

    pub fn new(center: [f64; 2], zoom: f64, bearing_deg: f64, width: f64, height: f64, pixel_ratio: f64) -> Transform {
        let mut t = Transform::unconstrained(center, zoom, bearing_deg, width, height, pixel_ratio);
        // Like MapLibre's `_constrain` for an unrotated mercator map: keep the world filling
        // the viewport vertically when it is tall enough.
        let (world_size, c) = (t.world_size, &mut t.center);
        if world_size >= height {
            let half = height / 2.0;
            c[1] = c[1].clamp(half, world_size - half);
        } else {
            c[1] = world_size / 2.0;
        }
        t
    }

    pub fn new_identity(
        center: [f64; 2],
        zoom: f64,
        bearing_deg: f64,
        width: f64,
        height: f64,
        pixel_ratio: f64,
    ) -> Transform {
        let world_size = 512.0 * 2f64.powf(zoom);
        let c = [identity_x(center[0]) * world_size, identity_y(center[1]) * world_size];
        let bearing_rad = -bearing_deg.to_radians();
        let rot = [bearing_rad.sin_cos(), (-bearing_rad).sin_cos()];
        Transform {
            zoom,
            world_size,
            center: c,
            pan: None,
            bearing_deg,
            bearing_rad,
            roll_deg: 0.,
            width,
            height,
            pixel_ratio,
            viewport_size: [width, height],
            reach: None,
            rot,
            warp: None,
            identity: true,
        }
    }

    /// `new` centered where asked, for the Mercator picture of a projected view: it covers the
    /// output's Mercator positions, which a constrained camera would move off.
    pub fn unconstrained(
        center: [f64; 2],
        zoom: f64,
        bearing_deg: f64,
        width: f64,
        height: f64,
        pixel_ratio: f64,
    ) -> Transform {
        let world_size = 512.0 * 2f64.powf(zoom);
        let lat = center[1].clamp(-MAX_LAT, MAX_LAT);
        let c = [mercator_x(center[0]) * world_size, mercator_y(lat) * world_size];
        let bearing_rad = -bearing_deg.to_radians();
        let rot = [bearing_rad.sin_cos(), (-bearing_rad).sin_cos()];
        Transform {
            zoom,
            world_size,
            center: c,
            pan: None,
            bearing_deg,
            bearing_rad,
            roll_deg: 0.,
            width,
            height,
            pixel_ratio,
            viewport_size: [width, height],
            reach: None,
            rot,
            warp: None,
            identity: false,
        }
    }

    /// CSS px drawn on each side of the requested output (`width` and `height` include them).
    pub fn margin(&self) -> f64 {
        match &self.warp {
            // A projected output's size includes its margin.
            Some(w) => w.margin as f64 / self.pixel_ratio,
            // All of the ground shows.
            None if self.reach.is_some() => 0.,
            None => (self.width - self.viewport_size[0]) / 2.0,
        }
    }

    /// Without the margin that extends the coverage.
    #[cfg(feature = "cpu-extrusion")]
    pub(crate) fn viewport_height_px(&self) -> f64 {
        (self.viewport_size[1] * self.pixel_ratio).round()
    }

    /// Round the viewport before adding the integer pixel margins. Converting
    /// a padded CSS size back to pixels can move an exact half below the tie.
    pub(crate) fn pixel_size(&self) -> [usize; 2] {
        if let Some(warp) = &self.warp {
            return warp.size;
        }
        let padding = 2.0 * (self.margin() * self.pixel_ratio).round();
        let [mx, my] = self.ground_margin().map(|m| 2. * m);
        let [w, h] = self.viewport_size.map(|css| (css * self.pixel_ratio).round() + padding);
        [(w + mx) as usize, (h + my) as usize]
    }

    /// Output pixels between the edges of the picture of the ground and those of the view.
    pub(crate) fn ground_margin(&self) -> [f64; 2] {
        self.reach.as_ref().map_or([0.; 2], |reach| reach.margin)
    }

    /// Cover the ground that a tilted camera shows. The center stays in the middle.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn set_reach(&mut self, reach: Option<Reach>) {
        self.reach = reach;
        let [x, y] = self.ground_margin().map(|m| 2. * m / self.pixel_ratio);
        (self.width, self.height) = (self.viewport_size[0] + x, self.viewport_size[1] + y);
    }

    /// Leave out the tiles at `z` outside a convex shape in the world, whose corners go around it clockwise.
    pub(crate) fn retain_shown(&self, z: i32, corners: &[[f64; 2]], tiles: &mut Vec<(i32, i32, i32)>) {
        let shows = Self::shows_tiles(corners);
        let count = 2f64.powi(z);
        let side = self.world_size / count;
        tiles.retain(|&(x, y, wrap)| {
            shows([(f64::from(wrap) * count + f64::from(x)) * side, f64::from(y) * side], side)
        });
    }

    /// Tells whether a square reaches into such a shape, from its top left corner and its side.
    pub(crate) fn shows_tiles(corners: &[[f64; 2]]) -> impl Fn([f64; 2], f64) -> bool {
        let edges: Vec<_> = (0..corners.len())
            .map(|i| {
                let ([x, y], [u, v]) = (corners[i], corners[(i + 1) % corners.len()]);
                let length = (u - x).hypot(v - y);
                ([(v - y) / length, (x - u) / length], [x, y])
            })
            .chain([[1., 0.], [-1., 0.], [0., 1.], [0., -1.]].map(|n| {
                let far = |p: &[f64; 2]| p[0] * n[0] + p[1] * n[1];
                (n, corners.iter().copied().max_by(|a, b| far(a).total_cmp(&far(b))).expect("corners"))
            }))
            .collect();
        move |corner, side| {
            // Rasters are moved by up to a pixel.
            edges.iter().all(|([a, b], [u, v])| {
                let near = |i: usize, n: f64| if n > 0. { corner[i] } else { corner[i] + side };
                (near(0, *a) - u) * a + (near(1, *b) - v) * b < 1.
            })
        }
    }

    /// Extend coverage without constraining the camera again or shifting its pixel grid.
    pub fn set_margin(&mut self, margin: u32) {
        let margin = (margin as f64 * self.pixel_ratio).round() / self.pixel_ratio;
        self.width = self.viewport_size[0] + 2.0 * margin;
        self.height = self.viewport_size[1] + 2.0 * margin;
    }

    /// This Mercator camera's world drawn into `warp`'s projected output, for the layers drawn
    /// from vertices (background, fill, line, circle, heatmap, symbol).
    pub fn reprojected(&self, warp: std::rc::Rc<crate::reproject::Warp>) -> Transform {
        let [width, height] = warp.css_size;
        let pixel_ratio = warp.pixel_ratio;
        let viewport_size = [width, height];
        Transform { width, height, viewport_size, pixel_ratio, reach: None, warp: Some(warp), ..self.clone() }
    }

    /// The view of a tilted flat map before it is tilted around its center, and the sine and cosine of the pitch.
    #[cfg(feature = "cpu-extrusion")]
    pub(crate) fn before_tilt(&self) -> Option<(Transform, [f64; 2])> {
        let warp = self.warp.as_deref().filter(|w| w.globeness() == 0.)?;
        let ([lng, lat], (pitch, ..)) = (warp.globe_center()?, warp.tilt()?);
        let [w, h] = warp.size.map(|n| (n - 2 * warp.margin) as f64 / self.pixel_ratio);
        let mut t = Transform::unconstrained([lng, lat], self.zoom, self.bearing_deg, w, h, self.pixel_ratio)
            .rolled(self.roll_deg);
        let margin = 2. * warp.margin as f64 / self.pixel_ratio;
        (t.width, t.height) = (w + margin, h + margin);
        Some((t, pitch))
    }

    /// Whether world positions map to a projected output (`reprojected`), where straight
    /// segments curve and pixel lengths need `local_frame`.
    pub fn is_projected(&self) -> bool {
        self.warp.is_some()
    }

    /// The projected output's mapping (`reprojected`).
    pub fn warp(&self) -> Option<&crate::reproject::Warp> {
        self.warp.as_deref()
    }

    /// `Warp::crs_key` of a projected output.
    pub fn crs_key(&self) -> Option<u64> {
        self.warp.as_ref().map(|w| w.crs_key)
    }

    /// The copy of the world that a mesh of `tile` is for. A tilted flat map shows each in its own perspective, so they
    /// cannot share meshes. Elsewhere they can.
    pub(crate) fn world_copy(&self, tile: &RenderTile) -> i32 {
        if self.warp.as_ref().is_some_and(|w| w.is_tilted_plane()) { tile.wrap } else { 0 }
    }

    /// See `Warp::pixel_grid`.
    pub fn pixel_grid(&self) -> Option<crate::reproject::PixelGrid> {
        self.warp.as_ref().map(|w| w.pixel_grid())
    }

    /// See `Warp::central_x`.
    pub fn central_x(&self) -> Option<f64> {
        self.warp.as_ref().and_then(|w| w.central_x())
    }

    /// Whether world point `p` is on a projected output's map (see `Warp::in_domain`); always for
    /// Mercator.
    pub fn in_domain(&self, p: [f64; 2]) -> bool {
        self.warp.as_ref().is_none_or(|w| w.in_domain([p[0] / self.world_size, p[1] / self.world_size]))
    }

    /// `world_to_screen` of world point `p` if it is `in_domain`, projecting it once.
    pub fn on_map(&self, p: [f64; 2]) -> Option<[f64; 2]> {
        match &self.warp {
            Some(w) => w.on_map([p[0] / self.world_size, p[1] / self.world_size]),
            None => Some(self.world_to_screen(p)),
        }
    }

    /// Screen position of world point `p` and the rotation (sin, cos) from world to screen
    /// directions there: in a projected output, the rotation nearest the projection's local
    /// Jacobian, for offsets given in screen pixels (line widths) around projected points.
    pub fn local_frame(&self, p: [f64; 2]) -> ([f64; 2], (f64, f64)) {
        let s = self.world_to_screen(p);
        if self.warp.is_none() {
            return (s, self.rot[0]);
        }
        let (ex, ey) = (self.world_to_screen([p[0] + 1.0, p[1]]), self.world_to_screen([p[0], p[1] + 1.0]));
        let (a, c, b, d) = (ex[0] - s[0], ex[1] - s[1], ey[0] - s[0], ey[1] - s[1]);
        let angle = (c - b).atan2(a + d);
        (s, if angle.is_finite() { angle.sin_cos() } else { (0.0, 1.0) })
    }

    /// `world_to_screen` of each point, in place.
    pub fn world_to_screen_batch(&self, points: &mut [[f64; 2]]) {
        match &self.warp {
            Some(w) => w.world_to_screen_batch_scaled(points, self.world_size),
            None => {
                for p in points.iter_mut() {
                    *p = self.world_to_screen(*p);
                }
            }
        }
    }

    /// World pixel (CSS) → screen device pixel.
    #[inline]
    pub fn world_to_screen(&self, p: [f64; 2]) -> [f64; 2] {
        if let Some(w) = &self.warp {
            return self.warped_to_screen(w, p);
        }
        if let Some(pan) = self.pan {
            return [
                (p[0] - pan.origin[0] + self.width / 2.) * self.pixel_ratio - pan.offset[0] as f64,
                (p[1] - pan.origin[1] + self.height / 2.) * self.pixel_ratio - pan.offset[1] as f64,
            ];
        }
        let dx = p[0] - self.center[0];
        let dy = p[1] - self.center[1];
        let (s, c) = self.rot[0];
        [
            (dx * c - dy * s + self.width / 2.0) * self.pixel_ratio,
            (dx * s + dy * c + self.height / 2.0) * self.pixel_ratio,
        ]
    }

    /// The warped branch of `world_to_screen`, kept out of line so that the Mercator
    /// branch stays small enough to inline into per-vertex loops.
    #[inline(never)]
    fn warped_to_screen(&self, w: &crate::reproject::Warp, p: [f64; 2]) -> [f64; 2] {
        w.world_to_screen([p[0] / self.world_size, p[1] / self.world_size])
    }

    /// World pixel (CSS) raised by `height_m` meters → `(screen_px, dist_ratio, occluded, pitched_correction)`.
    pub(crate) fn world_to_screen_elevated(
        &self,
        p: [f64; 2],
        height_m: f64,
        absolute: bool,
    ) -> ([f64; 2], f64, bool, f64) {
        if let Some(w) = &self.warp {
            return w.project_elevated([p[0] / self.world_size, p[1] / self.world_size], height_m, absolute);
        }
        let base = self.world_to_screen(p);
        if height_m == 0.0 || !height_m.is_finite() {
            return (base, 1.0, false, 1.0);
        }
        let cos_lat = mercator_lat(p[1] / self.world_size).to_radians().cos().max(1e-6);
        let h_px = height_m * self.world_size / (std::f64::consts::TAU * crate::projection::EARTH_RADIUS_M * cos_lat);
        let dist = 1.5 * self.viewport_size[1];
        let w = dist - h_px;
        if w <= dist * 0.01 {
            return ([f64::NAN; 2], 0.0, true, 1.0);
        }
        let s = dist / w;
        let cx = self.width * 0.5 * self.pixel_ratio;
        let cy = self.height * 0.5 * self.pixel_ratio;
        ([cx + (base[0] - cx) * s, cy + (base[1] - cy) * s], s, false, 1.0)
    }

    /// World-space shift of MapLibre's pixel-aligned projection (`_alignedProjMatrix`), used
    /// for rasters: rounds the center to the pixel grid, with half-pixel corrections for odd
    /// viewport sizes rotated by the bearing.
    pub fn aligned_offset(&self) -> [f64; 2] {
        let round = crate::expression::js::round;
        let (x, y) = (self.center[0], self.center[1]);
        let (x_shift, y_shift) = ((self.viewport_size[0] % 2.0) / 2.0, (self.viewport_size[1] % 2.0) / 2.0);
        let bearing = -self.bearing_rad;
        let (cos, sin) = (bearing.cos(), (-bearing).sin());
        let dx = x - round(x) + cos * x_shift + sin * y_shift;
        let dy = y - round(y) + cos * y_shift + sin * x_shift;
        [if dx > 0.5 { dx - 1.0 } else { dx }, if dy > 0.5 { dy - 1.0 } else { dy }]
    }

    /// Screen device pixel → world pixel (CSS).
    pub fn screen_to_world(&self, p: [f64; 2]) -> [f64; 2] {
        let x = p[0] / self.pixel_ratio - self.width / 2.0;
        let y = p[1] / self.pixel_ratio - self.height / 2.0;
        let (s, c) = self.rot[1];
        [x * c - y * s + self.center[0], x * s + y * c + self.center[1]]
    }

    /// How far the corner of a tile that is closest to a tilted camera lies below a point of the world, in CSS pixels
    /// of the view without a tilt or roll.
    pub(crate) fn lowest(&self, tile: TileId, wrap: i32, center: [f64; 2]) -> f64 {
        let side = self.world_size / 2f64.powi(tile.z.into());
        let (s, c) = (-self.heading_rad()).sin_cos();
        let [x, y] = [f64::from(wrap) * self.world_size + f64::from(tile.x) * side, f64::from(tile.y) * side];
        let below = |dx: f64, dy: f64| (y + dy - center[1]) * c - (x + dx - center[0]) * s;
        [below(0., 0.), below(side, 0.), below(0., side), below(side, side)].into_iter().fold(f64::MIN, f64::max)
    }

    /// Tile zoom for a source with `tile_size` (MapLibre `coveringZoomLevel`).
    pub fn covering_zoom(&self, tile_size: f64, round: bool) -> i32 {
        let tile_size = if tile_size.is_finite() && tile_size >= 1.0 { tile_size } else { 512.0 };
        let z = self.zoom + (512.0 / tile_size).log2();
        let z = if round { z.round() } else { z.floor() };
        if !z.is_finite() { 0 } else { z.clamp(0.0, MAX_TILE_ZOOM as f64) as i32 }
    }

    /// Tiles at `z` (unclamped, possibly wrapped x) intersecting the viewport.
    pub fn covering_tiles(&self, z: i32) -> Vec<(i32, i32, i32)> {
        let (w, h) = (self.width * self.pixel_ratio, self.height * self.pixel_ratio);
        self.covering_tiles_of(z, [0.0, 0.0, w, h], [0.0; 2])
    }

    // Comparing two covers does not need the individual tile coordinates.
    pub(crate) fn tile_bounds(&self, z: i32, b: [f64; 4], shift: [f64; 2]) -> Option<[i64; 4]> {
        let z = z.clamp(0, MAX_TILE_ZOOM as i32);
        let corners = [[b[0], b[1]], [b[2], b[1]], [b[0], b[3]], [b[2], b[3]]].map(|p| {
            let [x, y] = self.screen_to_world(p);
            [x + shift[0], y + shift[1]]
        });
        let scale = 2f64.powi(z) / self.world_size;
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for c in corners {
            x0 = x0.min(c[0] * scale);
            y0 = y0.min(c[1] * scale);
            x1 = x1.max(c[0] * scale);
            y1 = y1.max(c[1] * scale);
        }
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return None;
        }
        let n = 1i64 << z;
        let ty0 = (y0.floor() as i64).max(0);
        let ty1 = (y1.ceil() as i64).saturating_sub(1).min(n - 1);
        let (tx0, tx1) = if self.identity {
            ((x0.floor() as i64).max(0), (x1.ceil() as i64).saturating_sub(1).min(n - 1))
        } else {
            (x0.floor() as i64, (x1.ceil() as i64).saturating_sub(1))
        };
        Some([tx0, ty0, tx1, ty1])
    }

    /// The tiles at zoom `z` under the box `b` ([x0, y0, x1, y1] device pixels), with its world positions
    /// moved by `shift` (CSS pixels).
    pub fn covering_tiles_of(&self, z: i32, b: [f64; 4], shift: [f64; 2]) -> Vec<(i32, i32, i32)> {
        let Some([tx0, ty0, tx1, ty1]) = self.tile_bounds(z, b, shift) else { return Vec::new() };
        let n = 1i64 << z.clamp(0, MAX_TILE_ZOOM as i32);
        let mut out = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                if self.identity {
                    out.push((tx as i32, ty as i32, 0));
                } else if let Ok(wrap) = i32::try_from(tx.div_euclid(n)) {
                    out.push((tx.rem_euclid(n) as i32, ty as i32, wrap));
                }
            }
        }
        out
    }
}

/// Fill a tile URL template.
pub fn tile_url(templates: &[String], id: TileId, scheme_tms: bool, hidpi: bool) -> String {
    tile_url_in(templates, id, scheme_tms, hidpi, false)
}

pub(crate) fn tile_url_in(templates: &[String], id: TileId, scheme_tms: bool, hidpi: bool, identity: bool) -> String {
    let t = &templates[((id.x + id.y) as usize) % templates.len().max(1)];
    let y = if scheme_tms { (1u32 << id.z) - 1 - id.y } else { id.y };
    let mut quadkey = String::new();
    for z in (1..=id.z).rev() {
        let mask = 1 << (z - 1);
        quadkey.push(char::from(b'0' + ((id.x & mask != 0) as u8) + 2 * ((id.y & mask != 0) as u8)));
    }
    let bbox = {
        let size = 2.0 * PI * 6378137.0 / (1u64 << id.z) as f64;
        let min_x = id.x as f64 * size - PI * 6378137.0;
        let max_y = PI * 6378137.0 - id.y as f64 * size;
        format!("{},{},{},{}", min_x, max_y - size, min_x + size, max_y)
    };
    // The requested tile grid defines the units. An output warp still
    // fetches Mercator tiles. Identity uses the square [-90, 90] on each axis.
    let local = if identity && t.contains("{bbox}") {
        let size = 180. / (1u64 << id.z) as f64;
        let x = f64::from(id.x) * size - 90.;
        let y = 90. - f64::from(id.y) * size;
        Some(format!("{},{},{},{}", x, y - size, x + size, y))
    } else {
        None
    };
    t.replace("{prefix}", &format!("{:x}{:x}", id.x % 16, id.y % 16))
        .replace("{z}", &id.z.to_string())
        .replace("{x}", &id.x.to_string())
        .replace("{y}", &y.to_string())
        .replace("{quadkey}", &quadkey)
        .replace("{bbox-epsg-3857}", &bbox)
        .replace("{bbox}", local.as_ref().unwrap_or(&bbox))
        .replace("{ratio}", if hidpi { "@2x" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_roundtrip() {
        let t = Transform::new([10.0, 20.0], 3.5, 30.0, 512.0, 256.0, 2.0);
        let w = [1234.5, 987.25];
        let s = t.world_to_screen(w);
        let back = t.screen_to_world(s);
        assert!((back[0] - w[0]).abs() < 1e-6 && (back[1] - w[1]).abs() < 1e-6);
        let c = t.world_to_screen(t.center);
        assert!((c[0] - 512.0).abs() < 1e-9 && (c[1] - 256.0).abs() < 1e-9);
    }

    #[test]
    fn margin_preserves_projection_and_raster_alignment() {
        for ratio in [1.0, 1.25, 1.5, 2.0] {
            for bearing in [0.0, 30.0] {
                let plain = Transform::new([10.0, 85.0], 3.5, bearing, 511.0, 257.0, ratio);
                let mut padded = plain.clone();
                padded.set_margin(31);
                assert_eq!(plain.center, padded.center);
                assert_eq!(plain.aligned_offset(), padded.aligned_offset());
                let point = [1234.5, 987.25];
                let a = plain.world_to_screen(point);
                let b = padded.world_to_screen(point);
                let offset = (31.0 * ratio).round();
                for axis in 0..2 {
                    assert!((b[axis] - a[axis] - offset).abs() < 1e-9);
                }
            }
        }
    }

    #[test]
    fn urls() {
        let id = TileId { z: 3, x: 1, y: 2 };
        assert_eq!(tile_url_in(&["{bbox}".into()], id, true, false, true), "-67.5,22.5,-45,45");
        assert_eq!(tile_url(&["t/{z}/{x}/{y}.pbf".into()], id, false, false), "t/3/1/2.pbf");
        assert_eq!(tile_url(&["{z}-{x}-{y}".into()], id, true, false), "3-1-5");
        assert_eq!(tile_url(&["{quadkey}".into()], id, false, false), "021");
        assert_eq!(
            tile_url(&["{bbox}".into()], id, true, true),
            tile_url(&["{bbox-epsg-3857}".into()], id, false, false)
        );
    }

    #[test]
    fn coverage_limits() {
        let t = Transform::new([180.0, 0.0], 30.0, 0.0, 256.0, 256.0, 1.0);
        // 256 px tiles at z=30 would request z=31; clamp to MAX_TILE_ZOOM (30) and cover both sides
        // of the antimeridian without signed 32-bit overflow.
        let z = t.covering_zoom(256.0, false);
        assert_eq!(z, MAX_TILE_ZOOM as i32);
        let tiles = t.covering_tiles(z);
        assert_eq!(tiles.len(), 4);
        let n = 1i32 << MAX_TILE_ZOOM;
        assert_eq!(tiles.iter().filter(|&&(x, _, w)| x == n - 1 && w == 0).count(), 2);
        assert_eq!(tiles.iter().filter(|&&(x, _, w)| x == 0 && w == 1).count(), 2);

        // Direct calls past MAX_TILE_ZOOM or with sub-pixel tileSize stay safe and clamped.
        assert_eq!(t.covering_tiles(31), tiles);
        assert_eq!(t.covering_zoom(0.0, false), MAX_TILE_ZOOM as i32);
        assert_eq!(t.covering_zoom(0.5, true), MAX_TILE_ZOOM as i32);
        assert_eq!(t.covering_zoom(-10.0, false), MAX_TILE_ZOOM as i32);
        let low = Transform::new([0.0, 0.0], 2.0, 0.0, 256.0, 256.0, 1.0);
        assert_eq!(low.covering_zoom(0.5, false), 2);
    }
}
