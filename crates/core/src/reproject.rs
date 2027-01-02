//! Rendering into a projected CRS. Buckets are built in tile space as usual; layers drawn from
//! vertices (fill, line, circle, heatmap, symbol, background) are drawn straight into the target
//! grid with their vertices projected ([`Warp::world_to_screen`]), segments split so that they
//! curve, and pixel lengths (line widths, radii, text) extruded in screen space. Image patterns
//! and dashes repeat evenly on the output's pixels ([`Warp::pixel_grid`]). Rasters and DEMs are
//! drawn in Web Mercator and the picture is warped into the target grid ([`Warp::composite`]).
//! Tile clipping uses the Mercator position of each output pixel
//! ([`Warp::pixel_world`]), as tile boundaries curve.

#[cfg(test)]
use crate::mvt;
use crate::projection::Projection;
use crate::render::raster::{Rgba, Target};
use crate::tile::{self, Transform};
use crate::{Error, View};

mod clip;
mod flat;
mod limb;
mod mesh;
mod view;

pub(super) use clip::clip_if_needed;
#[cfg(test)]
use clip::mvt_order;
use flat::Flat;
use limb::{BoundaryPixel, Limb};
use mesh::{bilerp, cell_fraction};
pub use ml2d_projection::{TileMatrix, TileMatrixSet};
pub use view::ProjectedView;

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
#[cfg(feature = "gpu-prototype")]
type OwnedPixels = (Vec<tile::RenderTile>, Rc<Vec<crate::render::raster::Mask>>);

/// Bound of the Mercator picture's area, in output areas.
const MAX_PICTURE_AREA: f64 = 16.0;

/// Above this area, also in output areas, source tiles are only as fine as shows (`Warp::tile_ratio`).
const FULL_TILE_AREA: f64 = 4.0;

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
    /// Precomputed `full_size / bbox_span` for division-free CRS → full-pixel mapping.
    crs_scale: [f64; 2],
    /// Precomputed `bbox_span / full_size` for division-free full-pixel → CRS mapping.
    crs_pixel: [f64; 2],
    /// `full_size / 2.0`, used when applying or inverting `turn`.
    half_size: [f64; 2],
    /// (sin, cos) of the turn of a bearing, from the pixels of `bbox` to the output's (as
    /// `Transform`'s for a Mercator camera).
    turn: Option<(f64, f64)>,
    /// The part of the turn, in degrees, that follows the tilt of a globe or a flat map.
    pub(crate) roll: f64,
    /// Tilt of an explicit CRS plane. A globe applies its tilt in the projection itself.
    perspective: Option<crate::query::Plane>,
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
    /// The resolution of the raster tiles to read: `picture_ratio`, or less where all of the
    /// output shrinks them further, so that finer tiles would only be averaged away.
    pub tile_ratio: f64,
    /// True for MapLibre GL JS's globe / vertical-perspective projection (with polar caps and
    /// style-native zoom), false for PROJJSON `ProjectedView`.
    globe: bool,
    /// `globeness` in `(0, 1]` when `globe` is true, else `0.0`.
    globeness: f64,
    /// `cos(min(|center.lat|, MAX_LAT))` when `globe` is true, else `1.0`.
    planet_scale: f64,
    /// For a tilted flat map.
    flat: Option<Flat>,
    /// Screen device pixel of the north/south pole when visible on a globe (`globeness > 0.98`).
    north_pole: Option<[f64; 2]>,
    south_pole: Option<[f64; 2]>,
    /// Whether a PROJJSON view shows the map past Mercator's north/south limit, up to the pole.
    /// Not where the projection puts the pole at infinity. False on a globe, which has its own caps.
    caps: [bool; 2],
    /// `Limb::new`, computed once and shared across `without_margin`.
    limb: Rc<std::cell::OnceCell<Option<Limb>>>,
    /// `Warp::disk_rows`, computed once and shared across `without_margin`.
    disk_rows: Rc<std::cell::OnceCell<Option<Vec<DiskRow>>>>,
    /// The pixels of tiles in the picture of the ground of a globe, which stays while the camera does.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) owned: Rc<std::cell::RefCell<Vec<OwnedPixels>>>,
    // The padded and compact views share the projection but have different pixel indices.
    coverage: Rc<[std::cell::OnceCell<Vec<std::ops::Range<usize>>>; 2]>,
    /// Boundary pixels (`0 < cov < 1`) along non-globe projection domain edges for subpixel AA.
    boundary_aa: Rc<[std::cell::OnceCell<Vec<BoundaryPixel>>; 2]>,
    /// The heights of a flat map, for what stands on it.
    #[cfg(feature = "gpu-prototype")]
    relief: Option<Rc<crate::gpu::relief::Relief>>,
    /// The height of the view in output pixels, if this shows more than the view.
    #[cfg(feature = "gpu-prototype")]
    view_height: Option<f64>,
}

/// The pixels of a row that may show a tilted globe, and those in between that certainly do.
#[derive(Debug)]
struct DiskRow {
    outer: std::ops::Range<u32>,
    inner: std::ops::Range<u32>,
}

/// How far past Mercator's edge (world = 1) a polar cap reaches: within millimeters of the pole.
const POLE: f64 = 3.0;

/// Whether `Warp::merc` clamped this y into a polar cap.
pub(crate) fn in_cap(y: f64) -> bool {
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
        crate::sort_cold_by(&mut ts, f64::total_cmp);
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
    /// Only the tilted Mercator shader scales line widths in perspective.
    /// Explicit CRS strokes keep their screen-space width.
    pub(crate) fn plane(&self) -> Option<crate::query::Plane> {
        let ([sin, cos], ..) = self.proj.tilt().filter(|_| self.globe && self.globeness == 0.)?;
        let plane = crate::query::Plane::new(self.size, [sin, cos], self.roll);
        #[cfg(feature = "gpu-prototype")]
        if let Some(height) = self.view_height {
            return Some(crate::query::Plane { center: self.crs_to_screen([0.; 2]), focal: 1.5 * height, ..plane });
        }
        Some(plane)
    }

    pub(crate) fn has_crs_pitch(&self, pitch: f64) -> bool {
        self.perspective.map(|p| p.pitch) == Self::crs_pitch(pitch)
    }

    /// Whether this shows more than the view.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn is_larger(&self) -> bool {
        self.view_height.is_some()
    }

    fn crs_pitch(pitch: f64) -> Option<[f64; 2]> {
        (pitch != 0.).then(|| pitch.to_radians().sin_cos().into())
    }

    /// Whether every pixel of the output is in the tile that its place on a level, untilted map has.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn shows_plain_tiles(&self) -> bool {
        // A place past the latitudes of Mercator has exactly the last one here.
        let inside = |p: &[f64; 2]| 0. < p[1] && p[1] < 1.;
        self.all_valid
            && !self.globe
            && self.perspective.is_none()
            && self.relief.is_none()
            && self.nodes.iter().all(inside)
    }

    /// Whether this warp renders MapLibre's globe / vertical-perspective projection.
    pub fn is_globe(&self) -> bool {
        self.globe
    }

    /// The shared surface camera applies pitch after adding elevation.
    /// Its input and local height scale must both be measured before tilt.
    #[cfg(feature = "gpu-prototype")]
    fn surface_xy(&self, p: [f64; 2]) -> [f64; 2] {
        self.crs_to_plane_pixel(self.world_to_crs(p)).map(|x| x - self.offset as f64)
    }

    /// The output center can differ from the center of the Mercator source cover.
    /// Return its normalized Mercator position and the local device pixels per meter.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn surface_focus(&self, circumference: f64) -> Option<([f64; 2], f64)> {
        let [x, y] = self.half_size;
        let p = self.merc(x, y);
        if !p.iter().all(|v| v.is_finite()) {
            return None;
        }
        let scale = if self.globe {
            self.globe_radius_px() * self.pixel_ratio * std::f64::consts::TAU / circumference
        } else {
            // The square root of the Jacobian determinant gives a single vertical
            // scale even for non-conformal projections and non-square pixels.
            let step = 1e-7;
            let axis = |i: usize| {
                let mut a = p;
                let mut b = p;
                a[i] -= step;
                b[i] += step;
                let (a, b) = (self.surface_xy(a), self.surface_xy(b));
                [b[0] - a[0], b[1] - a[1]]
            };
            let ([xx, xy], [yx, yy]) = (axis(0), axis(1));
            let meters = 2. * step * circumference / ((0.5 - p[1]) * std::f64::consts::TAU).cosh();
            (xx * yy - xy * yx).abs().sqrt() / meters
        };
        (scale.is_finite() && scale > 0.).then_some((p, scale))
    }

    /// Device coordinates before pitch and perspective. Elevation is relative to
    /// sea level. The caller subtracts the target's elevation along its own vertical.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn surface_point(&self, p: [f64; 2], elevation: f64) -> Option<[f64; 3]> {
        let (xy, z) = if self.globe {
            let [x, y, z] =
                self.proj.globe_surface(p[0] * 360. - 180., tile::mercator_lat(p[1]), elevation / self.pixel_ratio)?;
            (self.crs_to_screen([x, y]), z * self.pixel_ratio)
        } else {
            (self.surface_xy(p), elevation)
        };
        let point = [xy[0], xy[1], z];
        point.iter().all(|v| v.is_finite()).then_some(point)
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
        self.perspective.map(|p| p.pitch.map(f64::to_bits)).hash(&mut h);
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
        if self.globe || self.perspective.is_some() || self.proj.edge_at_infinity() || self.is_empty() {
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

    /// Mercator `y` range `[min_y, max_y]` (world = 1) outside which every point is behind a pure
    /// globe's horizon at all longitudes. `None` except on a pure globe.
    pub(crate) fn globe_visible_y_range(&self) -> Option<[f64; 2]> {
        self.proj.globe_visible_y_range()
    }

    /// Whether the view may show part of the Mercator `tile` ([x0, y0, x1, y1], world = 1), with `pad`
    /// more device pixels around it. Only tells for a pure globe.
    pub(crate) fn globe_shows(&self, tile: [f64; 4], pad: f64) -> bool {
        let [o, x, y] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]].map(|p| self.crs_to_full_pixel(p));
        let [w, h] = self.full_size.map(|n| n as f64);
        let axis = |k: usize, size: f64| {
            let (a, b) = (x[k] - o[k], y[k] - o[k]);
            [[a, b, size + pad - o[k]], [-a, -b, o[k] + pad]]
        };
        let ([right, left], [bottom, top]) = (axis(0, w), axis(1, h));
        self.proj.globe_shows(tile, [right, left, bottom, top])
    }

    /// The inverse of a globe's projection, if the globe has no relief.
    pub(crate) fn globe_inverse(&self) -> Option<crate::projection::GlobeInverse> {
        #[cfg(feature = "gpu-prototype")]
        if self.relief.is_some() {
            return None;
        }
        self.proj.globe_inverse()
    }

    /// `planetScaleAtLatitude(center.lat)` for a globe warp, or `1.0` otherwise.
    pub fn planet_scale(&self) -> f64 {
        self.planet_scale
    }

    /// The camera of a map whose ground has heights. It has places, sizes and what is hidden, which is all that
    /// labels and circles that face the camera need.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn lifted(view: &View, pitch: f64, relief: crate::gpu::relief::Relief) -> Self {
        Self { relief: Some(Rc::new(relief)), ..Self::new_tilted_globe(view, 0., pitch).0 }
    }

    /// Share the CRS, domain and inverse grid of the ground.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn with_relief(&self, relief: crate::gpu::relief::Relief) -> Self {
        debug_assert_eq!(self.margin, 0);
        Self { relief: Some(Rc::new(relief)), ..self.without_margin() }
    }

    /// Markers that need perspective scaling and a visibility test at their anchor.
    pub(crate) fn perspective_marks(&self) -> bool {
        #[cfg(feature = "gpu-prototype")]
        if self.relief.is_some() {
            return true;
        }
        self.is_globe()
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn relief(&self) -> Option<&crate::gpu::relief::Relief> {
        self.relief.as_deref()
    }

    /// Whether the ground hides what stands at `p`. Not for a globe, whose hidden points have no place.
    pub(crate) fn hides(&self, _p: [f64; 2]) -> bool {
        #[cfg(feature = "gpu-prototype")]
        if let Some(relief) = &self.relief {
            return relief.hides(_p);
        }
        false
    }

    /// Perspective scale factor `camera_to_center / clip_w` at Mercator world point `p` (world = 1).
    pub fn globe_perspective_scale(&self, p: [f64; 2]) -> f64 {
        #[cfg(feature = "gpu-prototype")]
        if let Some(relief) = &self.relief {
            return relief.size(p);
        }
        self.proj.globe_perspective_scale(p[0] * 360.0 - 180.0, tile::mercator_lat(p[1]))
    }

    /// `getPitchedTextCorrection` (`planetScaleAtLatitude(center.lat) / cos(lat)` blended by `globeness`).
    pub fn globe_pitched_correction(&self, p: [f64; 2]) -> f64 {
        #[cfg(feature = "gpu-prototype")]
        if let Some(relief) = &self.relief {
            return relief.correction(p);
        }
        let cos_lat = tile::mercator_lat(p[1]).to_radians().cos().max(1e-6);
        (1.0 - self.globeness) + self.globeness * (self.planet_scale / cos_lat)
    }

    /// `(dist_ratio, occluded, pitched_correction)` at Mercator world point `p` (world = 1) in one pass.
    pub fn globe_perspective_info(&self, p: [f64; 2]) -> (f64, bool, f64) {
        #[cfg(feature = "gpu-prototype")]
        if let Some(relief) = &self.relief {
            return (relief.size(p), relief.hides(p), relief.correction(p));
        }
        let in_meridian = !self.central_x.is_some_and(|c| (p[0] - c).abs() > 0.5);
        let (dist_ratio, in_front, cos_lat) = self.proj.globe_perspective_info(p[0] * 360.0 - 180.0, p[1], &self.rows);
        let corr = (1.0 - self.globeness) + self.globeness * (self.planet_scale / cos_lat.max(1e-6));
        (dist_ratio, !(in_meridian && in_front), corr)
    }

    /// Project Mercator world point `p` (world = 1) raised by `height_m` meters to output device pixels.
    /// Returns `(screen_px, dist_ratio, occluded, pitched_correction)`.
    pub fn project_elevated(&self, p: [f64; 2], height_m: f64, absolute: bool) -> ([f64; 2], f64, bool, f64) {
        #[cfg(feature = "gpu-prototype")]
        if let Some(relief) = &self.relief {
            return relief.project_elevated(p, height_m, absolute);
        }
        let _ = absolute;
        if !self.globe {
            return (self.world_to_screen(p), 1.0, false, 1.0);
        }
        let in_meridian = !self.central_x.is_some_and(|c| (p[0] - c).abs() > 0.5);
        let (crs, dist_ratio, in_front, cos_lat) =
            self.proj.globe_project_elevated(p[0] * 360.0 - 180.0, p[1], height_m, &self.rows);
        let corr = (1.0 - self.globeness) + self.globeness * (self.planet_scale / cos_lat.max(1e-6));
        let screen = if crs[0].is_finite() && crs[1].is_finite() { self.crs_to_screen(crs) } else { [f64::NAN; 2] };
        let occluded = !(in_meridian && in_front && screen[0].is_finite() && screen[1].is_finite());
        (screen, dist_ratio, occluded, corr)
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

    /// The same for a longitude and latitude, which can be past the edge of Mercator, with the distances in
    /// front of the horizon and in front of a tilted camera.
    pub(crate) fn globe_clip(&self, [lng, lat]: [f64; 2]) -> Option<([f64; 3], [f64; 2])> {
        self.proj.globe_rotate_clip_limits(lng, lat, 0.0, 0.0)
    }

    /// Whether this is a flat map under a tilted camera, for which `globe_clip_at` is affine.
    pub(crate) fn is_flat_ground(&self) -> bool {
        #[cfg(feature = "gpu-prototype")]
        if self.relief.is_some() {
            return false;
        }
        self.globe && self.globeness == 0.0 && self.tilt().is_some()
    }

    /// The same for Mercator `p` (world = 1).
    pub(crate) fn globe_clip_at(&self, p: [f64; 2]) -> Option<([f64; 3], [f64; 2])> {
        self.proj.flat_clip(p).or_else(|| self.globe_clip([p[0] * 360.0 - 180.0, tile::mercator_lat(p[1])]))
    }

    /// Whether Mercator `p` (world = 1) is too close to a tilted camera to show, or behind it.
    pub(crate) fn behind_camera(&self, p: [f64; 2]) -> bool {
        self.proj.behind_camera(p[0] * 360.0 - 180.0, tile::mercator_lat(p[1]))
    }

    /// How far in output pixels a short arc of a globe, in radians, rises above its chord.
    pub(crate) fn globe_arc_height(&self, angle: f64) -> f64 {
        self.globe_radius_px() * self.pixel_ratio * angle * angle / 8.0
    }

    /// Width and height in pixels, with the margin.
    pub(crate) fn output_size(&self) -> [usize; 2] {
        self.size
    }

    /// Whether fills go on from Mercator's edge to the north (`side` 1) or south (-1) pole of a globe:
    /// it is in front of the horizon, even if it is behind a tilted camera.
    pub(crate) fn has_pole(&self, side: f64) -> bool {
        let pole = if side > 0.0 { self.north_pole } else { self.south_pole };
        pole.is_some() || self.globeness > 0.98 && self.proj.behind_camera(self.proj.center()[0], side * 90.0)
    }

    /// Convert clip-space `[x_clip, y_clip, w_clip]` from `globe_rotate_clip` to output device pixels.
    pub fn globe_clip_to_screen(&self, [xc, yc, wc]: [f64; 3]) -> [f64; 2] {
        self.crs_to_screen([xc / wc, yc / wc])
    }

    // The analytic projection also serves pointer and marker queries without
    // building or retaining the render mesh.
    pub(crate) fn globe_projection(view: &View, globeness: f64, pitch: f64) -> (Projection, f64, f64, f64) {
        let zoom = view.zoom.max(tile::MIN_ZOOM);
        let world_size = 512.0 * 2f64.powf(zoom);
        // `planetScaleAtLatitude`: cosine clamped at Web Mercator's latitude limit.
        let planet_scale = view.center[1].abs().min(85.0511287798066).to_radians().cos();
        let radius_px = world_size / (2.0 * std::f64::consts::PI) / planet_scale;
        // GL JS default FOV `atan(3/4)` => `0.5 / tan(fov / 2) = 1.5`.
        let dist_px = 1.5 * view.height as f64;
        let proj =
            Projection::globe(view.center, radius_px, dist_px, world_size, globeness).tilted(pitch, view.bearing);
        (proj, radius_px, dist_px, planet_scale)
    }

    /// Globe / vertical-perspective warp for a MapLibre `View` at `globeness` in `(0, 1]`.
    pub fn new_globe(view: &View, globeness: f64) -> (Warp, Option<View>) {
        Self::new_tilted_globe(view, globeness, 0.0)
    }

    /// The same with a camera that is tilted by a pitch in degrees.
    pub(crate) fn new_tilted_globe(view: &View, globeness: f64, pitch: f64) -> (Warp, Option<View>) {
        Self::new_rolled_globe(view, globeness, pitch, 0., [0.; 4])
    }

    /// The same with an output that is turned by a roll in degrees after the tilt. So is the returned view.
    /// `more` is how many more output pixels there are on the left, at the top, on the right and at the bottom.
    pub(crate) fn new_rolled_globe(
        view: &View,
        globeness: f64,
        pitch: f64,
        roll: f64,
        more: [f64; 4],
    ) -> (Warp, Option<View>) {
        debug_assert!(roll == 0. || more == [0.; 4]);
        let zoom = view.zoom.max(tile::MIN_ZOOM);
        let (proj, radius_px, dist_px, planet_scale) = Self::globe_projection(view, globeness, pitch);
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
            // The projection of a tilted camera also depends on the bearing.
            (pitch != 0.0).then_some([pitch, view.bearing].map(f64::to_bits)).hash(&mut h);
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
            view.bearing + roll,
            out,
            margin,
            view.pixel_ratio,
            Some(zoom),
            true,
            globeness,
            0.,
            roll,
            more,
        );
        warp.planet_scale = planet_scale;
        warp.find_poles(view);
        (warp, mercator)
    }

    /// The bounds and the size in pixels of an output with so many more pixels on the left, at the top, on the right and
    /// at the bottom.
    fn enlarged(b: [f64; 4], bearing: f64, out: [usize; 2], [l, t, r, d]: [f64; 4]) -> ([f64; 4], [usize; 2]) {
        let unit = [0, 1].map(|i| (b[i + 2] - b[i]) / out[i] as f64);
        // The output turns around its middle, which is no longer the center of the view.
        let (sin, cos) = (-bearing.to_radians()).sin_cos();
        let [x, y] = [(r - l) / 2., (d - t) / 2.];
        let move_by = [x * cos + y * sin, x * sin - y * cos];
        let out = [out[0] + (l + r) as usize, out[1] + (t + d) as usize];
        let middle = [0, 1].map(|i| (b[i] + b[i + 2]) / 2. + move_by[i] * unit[i]);
        let half = [0, 1].map(|i| out[i] as f64 / 2. * unit[i]);
        ([middle[0] - half[0], middle[1] - half[1], middle[0] + half[0], middle[1] + half[1]], out)
    }

    fn find_poles(&mut self, view: &View) {
        if self.globeness > 0.98 {
            let pole = |lat: f64| {
                let c = self.proj.forward_continuous(view.center[0], lat);
                c[0].is_finite().then(|| self.crs_to_screen(c))
            };
            (self.north_pole, self.south_pole) = (pole(90.0), pole(-90.0));
        }
    }

    /// The picture of the ground of a globe, which is seen from above and has a size in output pixels. It has places,
    /// but `with_pixels` adds what the pixels of each tile are found with.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn from_above(view: &View, globeness: f64, size: [usize; 2]) -> Self {
        let css = size.map(|n| n as f64 / view.pixel_ratio);
        let (_, radius, _, planet_scale) = Self::globe_projection(view, globeness, 0.);
        let world_size = 512. * 2f64.powf(view.zoom.max(tile::MIN_ZOOM));
        let proj = Projection::globe(view.center, radius, 1.5 * css[1], world_size, globeness).tilted(0., view.bearing);
        let bounds = [-css[0] / 2., -css[1] / 2., css[0] / 2., css[1] / 2.];
        let mut warp = Self::frame(Rc::new(proj), 0, bounds, view.bearing, size, 0, view.pixel_ratio, true, globeness);
        let center = tile::mercator_x(view.center[0]);
        (warp.reference_lng, warp.central_x) = (view.center[0], Some(center));
        warp.folds = warp.meets_itself();
        // Not empty.
        warp.nodes = Rc::new(vec![[center, tile::mercator_y(view.center[1])]]);
        warp.planet_scale = planet_scale;
        warp.find_poles(view);
        warp
    }

    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn lacks_pixels(&self) -> bool {
        !self.is_empty() && self.nodes.len() < (self.size[1].div_ceil(GRID) + 1) * self.cols
    }

    /// The same as `from_above` with the places of its pixels, unless this has them.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn with_pixels(&self) -> Option<Self> {
        let rows = self.size[1].div_ceil(GRID) + 1;
        self.lacks_pixels().then(|| {
            let mut warp = self.without_margin();
            warp.nodes = Rc::new(self.mesh(rows, 0.));
            warp
        })
    }

    /// The warp for `view` and the Mercator view to render for it, at the zoom of the view's CRS
    /// units per pixel, covering the whole output. No Mercator view when nothing
    /// of `view` is in the projection's domain (the output is then transparent).
    pub fn new(view: &ProjectedView) -> Result<(Warp, Option<View>), Error> {
        Self::for_camera(view, None, 0., [0.; 4])
    }

    // The caller compares the full PROJJSON before sharing CRS-dependent data.
    /// `more` is how many more output pixels there are on the left, at the top, on the right and at the bottom.
    pub(crate) fn for_camera(
        view: &ProjectedView,
        previous: Option<&Warp>,
        pitch: f64,
        more: [f64; 4],
    ) -> Result<(Warp, Option<View>), Error> {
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
        let (mut warp, camera) = Self::build(
            proj,
            crs_key,
            b,
            view.bearing,
            out,
            margin,
            view.pixel_ratio,
            None,
            false,
            0.0,
            pitch,
            0.,
            more,
        );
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

    #[expect(clippy::too_many_arguments)]
    fn build(
        proj: Rc<Projection>,
        crs_key: u64,
        [x0, y0, x1, y1]: [f64; 4],
        bearing: f64,
        out: [usize; 2],
        margin: usize,
        pixel_ratio: f64,
        fixed_zoom: Option<f64>,
        globe: bool,
        globeness: f64,
        pitch: f64,
        roll: f64,
        more: [f64; 4],
    ) -> (Warp, Option<View>) {
        let larger = more != [0.; 4];
        let (bounds, size) =
            if larger { Self::enlarged([x0, y0, x1, y1], bearing, out, more) } else { ([x0, y0, x1, y1], out) };
        let mut warp = Self::frame(proj, crs_key, bounds, bearing, size, margin, pixel_ratio, globe, globeness);
        #[cfg(feature = "gpu-prototype")]
        if larger {
            warp.view_height = Some(out[1] as f64);
        }
        warp.roll = roll;
        warp.flat = fixed_zoom.and_then(|zoom| Flat::new(&warp, zoom, bearing));
        // The Mercator camera's rotation (`Transform::new`), and the Mercator view below has it too.
        let (sin, cos) = (-bearing.to_radians()).sin_cos();
        let (rows, css_size) = (warp.size[1].div_ceil(GRID) + 1, warp.css_size);
        let (ux, uy) = ((x1 - x0) / out[0] as f64, (y1 - y0) / out[1] as f64);
        if !globe {
            warp.caps = [1.0, -1.0].map(|side| warp.proj.reaches_pole(side));
        }
        // The inverse mesh and source cover must see the tilted footprint too.
        warp.perspective = Self::crs_pitch(pitch).map(|p| {
            let plane = crate::query::Plane::new([0, 1].map(|i| out[i] + 2 * margin), p, 0.);
            let [x, y] = plane.center;
            crate::query::Plane { center: [x + more[0], y + more[1]], ..plane }
        });
        let Some([reference_lng, _]) = warp.reference_point(rows) else {
            return (warp, None);
        };
        warp.reference_lng = reference_lng;
        // The central meridian itself (not a world copy of it): `world_to_screen` measures
        // longitudes from it.
        // A tilted flat map goes on with copies of the world.
        let ends = !globe || globeness > 0.;
        warp.central_x = warp.proj.central_meridian().filter(|_| ends).map(tile::mercator_x);
        warp.folds = warp.meets_itself();
        // The zoom styles are evaluated and tiles are chosen at: CRS units per pixel read as Web
        // Mercator at the equator (OGC scale denominators), so all tiles of a grid level share it
        // wherever they are. A local scale would change across the view and seam neighboring tiles.
        let zoom = fixed_zoom
            .unwrap_or_else(|| {
                let z = (warp.proj.units_per_turn() / (512.0 * (ux * uy).sqrt() * pixel_ratio)).log2();
                // Subtracting rounded bbox edges can put neighbors on opposite sides of minzoom.
                // Estimate the relative error of each span before adding the margin.
                let error = |lo: f64, hi: f64| f64::EPSILON * lo.abs().max(hi.abs()) / (hi - lo);
                let tolerance = error(x0, x1) + error(y0, y1) + f64::EPSILON * (4.0 + z.abs());
                let nearest = z.round();
                if (z - nearest).abs() <= tolerance.min(1e-6) { nearest } else { z }
            })
            .max(tile::MIN_ZOOM);
        let px_per_world = 512.0 * 2f64.powf(zoom);
        warp.nodes = Rc::new(warp.mesh(rows, px_per_world * pixel_ratio));
        // ponytail: one picture resolution for the whole view; far from the center (e.g. continental
        // or polar views) it is resampled up or down. Coarser instead of a lower zoom where it is
        // large, so the zoom (and the vector tiles) stay the grid level's.
        let picture = warp.picture_box((sin, cos)).and_then(|([x0, y0, x1, y1], all_valid)| {
            let (w, h) = ((x1 - x0) * px_per_world, (y1 - y0) * px_per_world);
            let max_area = MAX_PICTURE_AREA * css_size[0] * css_size[1];
            let area = w * h;
            let scale = if area > max_area { (max_area / area).sqrt() } else { 1.0 };
            let usable = w.is_finite() && h.is_finite() && scale > 0.0 && scale.is_finite();
            // GL JS chooses a globe's tiles by its own rules.
            let shrunk = !globe && area > FULL_TILE_AREA * css_size[0] * css_size[1];
            let shows = if shrunk { (warp.least_shrinking() * px_per_world).max(1.0).recip() } else { 1.0 };
            usable.then_some(([w, h], [(x0 + x1) / 2.0, (y0 + y1) / 2.0], (scale, scale.min(shows)), all_valid))
        });
        let Some(([w, h], [rx, ry], (scale, shows), all_valid)) = picture else {
            warp.nodes = Rc::new(Vec::new());
            return (warp, None);
        };
        warp.all_valid = all_valid;
        warp.picture_ratio = pixel_ratio * scale;
        warp.tile_ratio = pixel_ratio * shows;
        // A pixel of padding on each side for bilinear sampling (at least one of the picture's).
        let pad = ((1.0 / scale).ceil() as u32).saturating_mul(2);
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

    /// The Mercator distance (of a world 1 wide) that an output pixel spans, along the direction it
    /// spans most, where that is least. Textures are sampled by that direction (`rho` in GL), so
    /// tiles with a pixel per that distance have all the detail that shows.
    fn least_shrinking(&self) -> f64 {
        let known = |i: usize| self.nodes.get(i).filter(|n| n[0].is_finite() && !in_cap(n[1]));
        let mut least = f64::INFINITY;
        for i in 0..self.nodes.len() {
            if (i + 1) % self.cols == 0 {
                continue;
            }
            if let (Some(p), Some(right), Some(below)) = (known(i), known(i + 1), known(i + self.cols)) {
                let span = |q: &[f64; 2]| (q[0] - p[0]).hypot(q[1] - p[1]);
                least = least.min(span(right).max(span(below)));
            }
        }
        if least.is_finite() { least / GRID as f64 } else { 0.0 }
    }

    /// The same without what depends on the points that the view shows.
    #[expect(clippy::too_many_arguments)]
    fn frame(
        proj: Rc<Projection>,
        crs_key: u64,
        b: [f64; 4],
        bearing: f64,
        out: [usize; 2],
        margin: usize,
        pixel_ratio: f64,
        globe: bool,
        globeness: f64,
    ) -> Warp {
        let (sin, cos) = (-bearing.to_radians()).sin_cos();
        let size = [out[0] + 2 * margin, out[1] + 2 * margin];
        let (ux, uy) = ((b[2] - b[0]) / out[0] as f64, (b[3] - b[1]) / out[1] as f64);
        let m = margin as f64;
        let b = [b[0] - m * ux, b[1] - m * uy, b[2] + m * ux, b[3] + m * uy];
        let cols = size[0].div_ceil(GRID) + 1;
        let css_size = [size[0] as f64 / pixel_ratio, size[1] as f64 / pixel_ratio];
        let crs_scale = [size[0] as f64 / (b[2] - b[0]), size[1] as f64 / (b[3] - b[1])];
        let crs_pixel = [(b[2] - b[0]) / size[0] as f64, (b[3] - b[1]) / size[1] as f64];
        let half_size = [size[0] as f64 / 2.0, size[1] as f64 / 2.0];
        Warp {
            proj,
            crs_key,
            bbox: b,
            crs_scale,
            crs_pixel,
            half_size,
            turn: (bearing % 360.0 != 0.0).then_some((sin, cos)),
            roll: 0.,
            perspective: None,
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
            tile_ratio: pixel_ratio,
            globe,
            globeness,
            planet_scale: 1.0,
            flat: None,
            north_pole: None,
            limb: Default::default(),
            disk_rows: Default::default(),
            #[cfg(feature = "gpu-prototype")]
            owned: Default::default(),
            coverage: Default::default(),
            boundary_aa: Default::default(),
            south_pole: None,
            caps: [false; 2],
            #[cfg(feature = "gpu-prototype")]
            relief: None,
            #[cfg(feature = "gpu-prototype")]
            view_height: None,
        }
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
            crs_scale: self.crs_scale,
            crs_pixel: self.crs_pixel,
            half_size: self.half_size,
            turn: self.turn,
            roll: self.roll,
            perspective: self.perspective,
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
            disk_rows: Rc::clone(&self.disk_rows),
            #[cfg(feature = "gpu-prototype")]
            owned: Default::default(),
            coverage: Rc::clone(&self.coverage),
            boundary_aa: Rc::clone(&self.boundary_aa),
            pixel_ratio: self.pixel_ratio,
            picture_ratio: self.picture_ratio,
            tile_ratio: self.tile_ratio,
            globe: self.globe,
            globeness: self.globeness,
            planet_scale: self.planet_scale,
            flat: self.flat,
            north_pole: self.north_pole.map(|[x, y]| [x - m as f64, y - m as f64]),
            south_pole: self.south_pole.map(|[x, y]| [x - m as f64, y - m as f64]),
            caps: self.caps,
            #[cfg(feature = "gpu-prototype")]
            relief: self.relief.clone(),
            #[cfg(feature = "gpu-prototype")]
            view_height: self.view_height,
        }
    }

    /// A pixel position in the output at bearing 0 → in the output.
    #[inline]
    fn turned(&self, p: [f64; 2]) -> [f64; 2] {
        let Some((s, c)) = self.turn else { return p };
        let [hx, hy] = self.half_size;
        let (dx, dy) = (p[0] - hx, p[1] - hy);
        [dx * c - dy * s + hx, dx * s + dy * c + hy]
    }

    /// The inverse of `turned`.
    #[inline]
    fn unturned(&self, p: [f64; 2]) -> [f64; 2] {
        let Some((s, c)) = self.turn else { return p };
        let [hx, hy] = self.half_size;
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

    #[inline]
    fn pixel_crs(&self, x: f64, y: f64) -> [f64; 2] {
        let p = match self.perspective {
            Some(plane) => {
                let [u, v] = plane.untilted([x, y]);
                [u + plane.center[0], v + plane.center[1]]
            }
            None => [x, y],
        };
        let [x, y] = self.unturned(p);
        let b = self.bbox;
        [b[0] + x * self.crs_pixel[0], b[3] - y * self.crs_pixel[1]]
    }

    /// Mercator coordinates (world = 1) at an output pixel position; NaN where there are none.
    fn merc(&self, x: f64, y: f64) -> [f64; 2] {
        if let Some(flat) = &self.flat {
            return flat.at(x, y);
        }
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
    ///
    /// Between a flat map and a globe, a point more than half a world from the center would show again
    /// on this side of the globe. There, a tile of any zoom ends where the world does.
    pub fn world_range(&self, tile: &crate::tile::RenderTile) -> Option<[f64; 2]> {
        use crate::render::EXTENT;
        if let Some(c) = self.central_x.filter(|_| self.globe && self.globeness < 0.9999) {
            let count = (1u64 << tile.canonical.z) as f64;
            let left = tile.wrap as f64 + tile.canonical.x as f64 / count;
            let [lo, hi] = [-0.5, 0.5].map(|d| (c + d - left) * count * EXTENT);
            // What the tile and its buffer can hold.
            let [low, high] = if tile.canonical.z == 0 { [0.0, EXTENT] } else { [-EXTENT, 2.0 * EXTENT] };
            (tile.canonical.z == 0 || lo > low || hi < high).then_some([lo.max(low), hi.min(high)])
        } else if tile.canonical.z != 0 {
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

    /// A smooth projection can still fold buffered labels onto another world.
    pub(crate) fn within_branch(&self, x: f64) -> bool {
        self.central_x.is_none_or(|c| (x - c).abs() <= 0.5)
    }

    /// Whether a Mercator point (world = 1) is on the map: within 180° of the central meridian
    /// (not a world copy past the antimeridian) and projectable.
    pub fn in_domain(&self, p: [f64; 2]) -> bool {
        self.on_map(p).is_some()
    }

    /// `world_to_screen` of a Mercator point that is `in_domain`.
    pub fn on_map(&self, p: [f64; 2]) -> Option<[f64; 2]> {
        if !self.within_branch(p[0]) {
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
        #[cfg(feature = "gpu-prototype")]
        if let Some(relief) = &self.relief {
            return relief.screen(p);
        }
        self.crs_to_screen(self.world_to_crs(p))
    }

    pub(crate) fn middle(&self) -> [f64; 2] {
        [f64::midpoint(self.bbox[0], self.bbox[2]), f64::midpoint(self.bbox[1], self.bbox[3])]
    }

    /// CRS coordinates of the output pixel position (0, 0), and the steps from there to the right and down.
    pub(crate) fn pixels_to_crs(&self) -> [[f64; 2]; 3] {
        let b = self.bbox;
        let corner = self.crs_to_screen([b[0], b[3]]);
        let toward = |p, d: f64| {
            let q = self.crs_to_screen(p);
            [(q[0] - corner[0]) / d, (q[1] - corner[1]) / d]
        };
        let (e, n) = (toward([b[2], b[3]], b[2] - b[0]), toward([b[0], b[1]], b[1] - b[3]));
        let det = e[0] * n[1] - n[0] * e[1];
        let (right, down) = ([n[1] / det, -e[1] / det], [-n[0] / det, e[0] / det]);
        let start = [0, 1].map(|k| [b[0], b[3]][k] - right[k] * corner[0] - down[k] * corner[1]);
        [start, right, down]
    }

    /// Metres of an output pixel at the center of the view, on the sphere of Web Mercator. `None` off the map.
    #[cfg(feature = "cpu-extrusion")]
    pub(crate) fn meters_per_pixel(&self) -> Option<f64> {
        const STEP: f64 = 1e-6;
        let b = self.bbox;
        let [lng, lat] = self.proj.inverse([(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0])?;
        let (x, y) = (lng / 360.0 + 0.5, tile::mercator_y(lat));
        let across = |a, b| {
            let (a, b) = (self.world_to_screen(a), self.world_to_screen(b));
            [(b[0] - a[0]) / (2.0 * STEP), (b[1] - a[1]) / (2.0 * STEP)]
        };
        let (e, s) = (across([x - STEP, y], [x + STEP, y]), across([x, y - STEP], [x, y + STEP]));
        let scale = (e[0] * s[1] - s[0] * e[1]).abs().sqrt();
        let meters = std::f64::consts::TAU * 6_378_137.0 * lat.to_radians().cos() / scale;
        (meters.is_finite() && meters > 0.0).then_some(meters)
    }

    /// CRS units of a CSS pixel at `zoom`, as the view's zoom reads them (OGC scale denominators).
    pub fn css_pixel(&self, zoom: f64) -> f64 {
        self.proj.units_per_turn() / (512.0 * 2f64.powf(zoom))
    }

    /// `world_to_screen` of each point, in place. Supported projections process pairs on Wasm SIMD.
    pub fn world_to_screen_batch(&self, points: &mut [[f64; 2]]) {
        self.world_to_screen_batch_scaled(points, 1.0);
    }

    /// `world_to_screen` of each point divided by `world_size` (world CSS pixels → output
    /// device pixels), in place. Dividing rather than multiplying by `360 / world_size` keeps
    /// points on the antimeridian (`p[0] == world_size`) exact at `180.0°`.
    pub(crate) fn world_to_screen_batch_scaled(&self, points: &mut [[f64; 2]], world_size: f64) {
        #[cfg(test)]
        crate::cache_profile::record(|c| c.projected_points += points.len());
        if points.is_empty() {
            return;
        }
        #[cfg(feature = "gpu-prototype")]
        if let Some(relief) = &self.relief {
            points.iter_mut().for_each(|p| *p = relief.screen(p.map(|v| v / world_size)));
            return;
        }
        if world_size == 1.0 {
            for p in points.iter_mut() {
                p[0] = p[0] * 360.0 - 180.0;
            }
        } else {
            for p in points.iter_mut() {
                p[0] = (p[0] / world_size) * 360.0 - 180.0;
                p[1] /= world_size;
            }
        }
        self.proj.project_world_rows(points, &self.rows);
        if self.perspective.is_some() {
            points.iter_mut().for_each(|p| *p = self.crs_to_screen(*p));
            return;
        }
        let [b0, _, _, b3] = self.bbox;
        let [sx, sy] = self.crs_scale;
        let o = self.offset as f64;
        match self.turn {
            None => {
                for p in points.iter_mut() {
                    *p = [(p[0] - b0) * sx - o, (b3 - p[1]) * sy - o];
                }
            }
            Some((s, c)) => {
                let [hx, hy] = self.half_size;
                let (ox, oy) = (hx - o, hy - o);
                for p in points.iter_mut() {
                    let dx = (p[0] - b0) * sx - hx;
                    let dy = (b3 - p[1]) * sy - hy;
                    *p = [dx * c - dy * s + ox, dx * s + dy * c + oy];
                }
            }
        }
    }

    /// Whether this is a flat Mercator map under a tilted camera.
    pub(crate) fn is_tilted_plane(&self) -> bool {
        self.globe && self.globeness == 0.
    }

    /// The world copy of a tile that is on the map, whatever `tile.wrap` is. A tilted flat map has them all.
    pub(crate) fn tile_wrap(&self, tile: &crate::tile::RenderTile) -> f64 {
        if self.is_tilted_plane() {
            return tile.wrap.into();
        }
        let n = (1u64 << tile.canonical.z) as f64;
        self.central_x().map_or(0.0, |c| (c - (tile.canonical.x as f64 + 0.5) / n).round())
    }

    /// Mercator (world = 1) → CRS coordinates, unfolded like `world_to_screen`.
    pub fn world_to_crs(&self, p: [f64; 2]) -> [f64; 2] {
        #[cfg(test)]
        crate::cache_profile::record(|c| c.projected_points += 1);
        self.proj.project_world_row(p[0] * 360.0 - 180.0, p[1], &self.rows)
    }

    #[inline]
    fn crs_to_plane_pixel(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let b = self.bbox;
        self.turned([(x - b[0]) * self.crs_scale[0], (b[3] - y) * self.crs_scale[1]])
    }

    /// CRS coordinates → device pixel of `full_size`, as `Warp::merc` takes them.
    #[inline]
    fn crs_to_full_pixel(&self, crs: [f64; 2]) -> [f64; 2] {
        let p = self.crs_to_plane_pixel(crs);
        self.perspective.map_or(p, |plane| plane.project(p))
    }

    /// CRS coordinates → output device pixel.
    #[inline]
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

    /// Mercator coordinates (world = 1) for pixels `x0..x1` of output row `y`.
    pub(crate) fn pixel_world_row(&self, y: usize, x0: usize, x1: usize) -> impl Iterator<Item = [f64; 2]> + '_ {
        let o = self.offset;
        self.world_row(y + o, x0 + o, x1 + o)
    }

    /// `pixel_world` of some rows, with the pixels' indices.
    pub(crate) fn pixel_world_rows(
        &self,
        rows: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (usize, [f64; 2])> + '_ {
        let ([w, _], o) = (self.size, self.offset);
        rows.flat_map(move |y| (y * w..).zip(self.world_row(y + o, o, o + w)))
    }

    // A cell can straddle the limb even if all four corners miss the disk.
    // Use full-frame coordinates, including for a cropped warp.
    #[inline]
    fn cell_touches_globe(&self, i: usize, j: usize) -> bool {
        if !self.globe {
            return false;
        }
        if let Some(rows) = self.disk_rows() {
            let [left, top] = [i, j].map(|cell| cell * GRID);
            let rows = rows.iter().skip(top).take(GRID);
            return rows.map(|r| &r.outer).any(|r| (r.start as usize) < left + GRID && left < r.end as usize);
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

    /// What each row of the full output shows of the globe below a tilted camera, or `None` for other views.
    fn disk_rows(&self) -> Option<&[DiskRow]> {
        let rows = self.disk_rows.get_or_init(|| {
            let [w, h] = self.full_size;
            let width = w as f64;
            let span = |y: f64| {
                let [from, to] = [0.0, width].map(|x| self.pixel_crs(x, y));
                let span = self.proj.tilted_globe_span(from, [to[0] - from[0], to[1] - from[1]])?;
                Some(span.start * width..span.end * width)
            };
            // Leave a pixel for rounding on every side: also take the rows above and below into account.
            let spans: Option<Vec<_>> = (-1..=h as i64).map(|y| span(y as f64 + 0.5)).collect();
            let pixels = |start: f64, end: f64| {
                let [start, end] = [start, end].map(|x| x.clamp(0.0, width) as u32);
                start..end.max(start)
            };
            let spans = spans?;
            let rows = spans.array_windows::<3>().map(|near| {
                let shown = near.iter().filter(|r| r.start < r.end);
                let low = shown.clone().map(|r| r.start).fold(f64::INFINITY, f64::min);
                let high = shown.clone().map(|r| r.end).fold(f64::NEG_INFINITY, f64::max);
                let outer = if low < high { pixels((low - 1.5).floor(), (high + 1.5).ceil()) } else { 0..0 };
                let inner = if shown.count() == near.len() {
                    let low = near.iter().map(|r| r.start).fold(f64::NEG_INFINITY, f64::max);
                    let high = near.iter().map(|r| r.end).fold(f64::INFINITY, f64::min);
                    pixels((low + 1.5).ceil(), (high - 1.5).floor())
                } else {
                    0..0
                };
                DiskRow { outer, inner }
            });
            Some(rows.collect())
        });
        rows.as_deref()
    }

    /// Emit owned runs `(y, x0, x1, owner)` in increasing x order within each row.
    /// Missing coordinates have no owner (`u32::MAX`) and may skip lookup entirely.
    pub fn for_each_owner_run(
        &self,
        zoom: u8,
        lookup: impl FnMut([f64; 2]) -> u32,
        mut emit: impl FnMut(usize, usize, usize, u32),
    ) {
        self.for_each_owner_block(zoom, lookup, |y0, y1, x0, x1, id| {
            for y in y0..y1 {
                emit(y, x0, x1, id);
            }
        });
    }

    /// Emit owned rectangular blocks `(y0, y1, x0, x1, owner)` in increasing x order per band.
    /// Missing coordinates have no owner (`u32::MAX`) and may skip lookup entirely.
    pub(crate) fn for_each_owner_block(
        &self,
        zoom: u8,
        mut lookup: impl FnMut([f64; 2]) -> u32,
        mut emit: impl FnMut(usize, usize, usize, usize, u32),
    ) {
        let [w, h] = self.size;
        let o = self.offset;
        let n = (1u64 << zoom) as f64;
        let empty = self.is_empty();
        let all_valid = self.all_valid;
        let central_x = self.central_x;
        let cols = self.cols;
        let nodes_slice = self.nodes.as_slice();
        let mut last_cell: Option<((i64, i64), u32)> = None;
        let mut y = 0usize;
        while y < h {
            let fy = y + o;
            let rows = (GRID - fy % GRID).min(h - y);
            let row_cell = fy / GRID;
            // A strip of adjacent interior cells usually belongs to one tile.
            // Emit it once per band, keeping mixed cells on the exact path.
            let mut pending: Option<(usize, usize, u32)> = None;
            let row0 = row_cell * cols;
            let row1 = row0 + cols;
            for i in o / GRID..(o + w).div_ceil(GRID) {
                let x = (i * GRID).saturating_sub(o);
                let right = ((i + 1) * GRID - o).min(w);
                let common = if empty {
                    None
                } else {
                    let a = nodes_slice[row0 + i];
                    let b = nodes_slice[row0 + i + 1];
                    let c = nodes_slice[row1 + i];
                    let d = nodes_slice[row1 + i + 1];
                    // world_row yields only missing coordinates throughout this cell.
                    if !all_valid
                        && a[0].is_nan()
                        && b[0].is_nan()
                        && c[0].is_nan()
                        && d[0].is_nan()
                        && !self.cell_touches_globe(i, row_cell)
                    {
                        continue;
                    }
                    let guard = 32.0 * f64::EPSILON * a[0].abs().max(a[1].abs()).max(1.0);
                    let eps = guard * n;
                    let ax = a[0] * n;
                    let ay = a[1] * n;
                    let tx = ax.floor();
                    let ty = ay.floor();
                    let dx_lim = 0.25 - guard;
                    let cx_lim = 0.5 - guard;
                    let lo_x = tx + eps;
                    let hi_x = tx + 1.0 - eps;
                    let lo_y = ty + eps;
                    let hi_y = ty + 1.0 - eps;
                    let safe = central_x.is_none_or(|cx| {
                        (a[0] - cx).abs() < cx_lim
                            && (b[0] - cx).abs() < cx_lim
                            && (c[0] - cx).abs() < cx_lim
                            && (d[0] - cx).abs() < cx_lim
                    }) && ax > lo_x
                        && ax < hi_x
                        && ay > lo_y
                        && ay < hi_y
                        && [b, c, d].into_iter().all(|p| {
                            (p[0] - a[0]).abs() < dx_lim && {
                                let px = p[0] * n;
                                let py = p[1] * n;
                                px > lo_x && px < hi_x && py > lo_y && py < hi_y
                            }
                        });
                    if safe {
                        let key = (tx as i64, ty as i64);
                        let id = match last_cell {
                            Some((k, id)) if k == key => id,
                            _ => {
                                let id = lookup(a);
                                last_cell = Some((key, id));
                                id
                            }
                        };
                        Some(id)
                    } else {
                        None
                    }
                };
                if let Some((_, end, id)) = &mut pending
                    && *end == x
                    && common == Some(*id)
                {
                    *end = right;
                    continue;
                }
                if let Some((left, right, id)) = pending.take() {
                    emit(y, y + rows, left, right, id);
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
                                    emit(y + j, y + j + 1, run_start, cur, run_id);
                                }
                                run_start = cur;
                                run_id = id;
                            }
                        }
                        if run_id != u32::MAX && right > run_start {
                            emit(y + j, y + j + 1, run_start, right, run_id);
                        }
                    }
                }
            }
            if let Some((left, right, id)) = pending {
                emit(y, y + rows, left, right, id);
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

    /// `Projection::tilt`.
    pub(crate) fn tilt(&self) -> Option<([f64; 2], [f64; 2], f64)> {
        self.proj.tilt()
    }

    /// The requested center, even when the tile cover is centered in another world.
    pub(crate) fn globe_center(&self) -> Option<[f64; 2]> {
        self.is_globe().then(|| self.proj.center())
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
            let inner = if radius.is_finite() { (inside.min(radius * self.pixel_ratio) - guard).max(0.) } else { 0. };
            let outer = radius * sx.max(sy) + guard;
            let tilted = self.disk_rows();
            let mut runs = Vec::with_capacity(h);
            for y in 0..h {
                let ((left, right), (l, r)) = if let Some(rows) = tilted {
                    let inside = |x: u32| (x as usize).saturating_sub(o).min(w);
                    let DiskRow { outer, inner } = &rows[y + o];
                    ((inside(outer.start), inside(outer.end)), (inside(inner.start), inside(inner.end)))
                } else {
                    let dy = (y + o) as f64 + 0.5 - fh / 2.;
                    if dy.abs() >= outer {
                        continue;
                    }
                    let span = |r: f64| {
                        let dx = (r * r - dy * dy).max(0.).sqrt();
                        let cx = fw / 2. - o as f64;
                        (((cx - dx).ceil() as usize).min(w), ((cx + dx).floor() as usize).min(w))
                    };
                    (span(outer), span(inner))
                };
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
        let corners = if self.is_empty() { [[f64::NAN; 2]; 4] } else { self.corners(i, j) };
        let linear = self.is_linear(corners);
        let flat = self.flat;
        let any = corners.iter().any(|p| p[0].is_finite()) || self.cell_touches_globe(i, j);
        let exact = flat.is_none() && !linear && any;
        let cell = if exact { self.exact.cell(k, self.nodes.len()) } else { None };
        let sample = move |x, y| {
            if !any {
                return [f64::NAN; 2];
            }
            if let Some(flat) = flat {
                return flat.at(x as f64 + 0.5, y as f64 + 0.5);
            }
            if linear {
                return bilerp(corners, cell_fraction(x), cell_fraction(y));
            }
            ExactCell::sample(cell, x, y, || self.merc(x as f64 + 0.5, y as f64 + 0.5))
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

    /// Fill `out` with the Mercator coordinates where rasters and DEMs are read for output row `y` inside the
    /// margin (`m..w - m`).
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
        if let Some(flat) = &self.flat {
            return flat.raster_row(left..right, ry, out);
        }
        let inv_grid = 1.0 / GRID as f64;
        let gy = (ry as f64 + 0.5) * inv_grid;
        let (j, fy) = (gy as usize, gy.fract());
        let fy1 = 1.0 - fy;
        for i in left / GRID..right.div_ceil(GRID) {
            let corners @ [a, b, c, d] = self.corners(i, j);
            let base = i * GRID;
            let x0 = base.max(left);
            let x1 = (base + GRID).min(right);
            if self.is_linear(corners) {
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
            let any = corners.iter().any(|p| p[0].is_finite()) || self.cell_touches_globe(i, j);
            if any {
                let cell = self.exact.cell(j * self.cols + i, self.nodes.len());
                let y_mid = ry as f64 + 0.5;
                for x in x0..x1 {
                    out.push(ExactCell::sample(cell, x, ry, || self.merc(x as f64 + 0.5, y_mid)));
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
        let y_max = 1.0 - y_eps;
        let ([w, h], m, o) = (self.size, self.margin, self.offset);
        let (left, right) = (o + m, o + w - m);
        if !self.is_empty() && left < right && m < h - m {
            #[cfg(simd)]
            let (k_simd, bias_simd, mask255_simd, layer_v_simd, max_sx, max_sy) = {
                use crate::render::{v128::*, x4};
                (
                    x4::K::new(),
                    f32x4_splat(hoist(0.5_f32.next_down())),
                    i32x4_splat(hoist(255)),
                    u32x4_splat(dst.layer as u32),
                    src.w.saturating_sub(1) as f64 - 1e-5,
                    src.h.saturating_sub(1) as f64 - 1e-5,
                )
            };
            let inv_grid = 1.0 / GRID as f64;
            for y in m..h - m {
                let ry = y + o;
                let gy = (ry as f64 + 0.5) * inv_grid;
                let (j, fy) = (gy as usize, gy.fract());
                let fy1 = 1.0 - fy;
                let row_base = y * w;
                for i in left / GRID..right.div_ceil(GRID) {
                    let corners @ [a, b, c, d] = self.corners(i, j);
                    let base = i * GRID;
                    let x0 = base.max(left);
                    let x1 = (base + GRID).min(right);
                    if self.flat.is_none() && self.is_linear(corners) {
                        let lx = a[0] * fy1 + c[0] * fy;
                        let ly = a[1] * fy1 + c[1] * fy;
                        let rx = b[0] * fy1 + d[0] * fy;
                        let ry_v = b[1] * fy1 + d[1] * fy;
                        if ly >= y_eps && ly <= y_max && ry_v >= y_eps && ry_v <= y_max {
                            let sl = t.world_to_screen([lx * ws + off[0], ly * ws + off[1]]);
                            let sr = t.world_to_screen([rx * ws + off[0], ry_v * ws + off[1]]);
                            let dsx = (sr[0] - sl[0]) * inv_grid;
                            let dsy = (sr[1] - sl[1]) * inv_grid;
                            let start = (x0 - base) as f64 + 0.5;
                            let mut sx = sl[0] + dsx * start - 0.5;
                            let mut sy = sl[1] + dsy * start - 0.5;
                            let mut x = x0;
                            #[cfg(simd)]
                            if src.w >= 2 && src.h >= 2 {
                                use crate::render::{v128::*, x4};
                                while x + 4 <= x1 {
                                    let sx3 = sx + dsx * 3.0;
                                    let sy3 = sy + dsy * 3.0;
                                    if sx >= 0.0
                                        && sx3 >= 0.0
                                        && sx <= max_sx
                                        && sx3 <= max_sx
                                        && sy >= 0.0
                                        && sy3 >= 0.0
                                        && sy <= max_sy
                                        && sy3 <= max_sy
                                    {
                                        let dst_i = row_base + (x - o);
                                        let keep = if dst.cull {
                                            u32x4_le(x4::occlusion4(dst, dst_i), layer_v_simd)
                                        } else {
                                            k_simd.all_ones
                                        };
                                        if v128_any_true(keep) {
                                            let tx = f32x4(
                                                (sx + 0.5) as f32,
                                                (sx + dsx + 0.5) as f32,
                                                (sx + dsx * 2.0 + 0.5) as f32,
                                                (sx3 + 0.5) as f32,
                                            );
                                            let ty = f32x4(
                                                (sy + 0.5) as f32,
                                                (sy + dsy + 0.5) as f32,
                                                (sy + dsy * 2.0 + 0.5) as f32,
                                                (sy3 + 0.5) as f32,
                                            );
                                            if let Some(c) = x4::sample_linear_texels_norm_skip(
                                                &src.px.data,
                                                src.w,
                                                src.h,
                                                tx,
                                                ty,
                                                &k_simd,
                                            ) {
                                                x4::blend_unit4(
                                                    dst,
                                                    dst_i,
                                                    c,
                                                    keep,
                                                    k_simd.one,
                                                    k_simd.f255,
                                                    bias_simd,
                                                    mask255_simd,
                                                );
                                            }
                                        }
                                        sx += dsx * 4.0;
                                        sy += dsy * 4.0;
                                        x += 4;
                                        continue;
                                    }
                                    for _ in 0..4 {
                                        let px = sample(src, sx, sy);
                                        if px != [0.0; 4] {
                                            dst.blend(row_base + (x - o), px);
                                        }
                                        sx += dsx;
                                        sy += dsy;
                                        x += 1;
                                    }
                                }
                            }
                            while x < x1 {
                                let px = sample(src, sx, sy);
                                if px != [0.0; 4] {
                                    dst.blend(row_base + (x - o), px);
                                }
                                sx += dsx;
                                sy += dsy;
                                x += 1;
                            }
                        } else {
                            let dx = (rx - lx) * inv_grid;
                            let dy = (ry_v - ly) * inv_grid;
                            let start = (x0 - base) as f64 + 0.5;
                            let mut mx = lx + dx * start;
                            let mut my = ly + dy * start;
                            for x in x0..x1 {
                                let [sx, sy] =
                                    t.world_to_screen([mx * ws + off[0], my.clamp(y_eps, y_max) * ws + off[1]]);
                                let px = sample(src, sx - 0.5, sy - 0.5);
                                if px != [0.0; 4] {
                                    dst.blend(row_base + (x - o), px);
                                }
                                mx += dx;
                                my += dy;
                            }
                        }
                        continue;
                    }
                    let any = corners.iter().any(|p| p[0].is_finite()) || self.cell_touches_globe(i, j);
                    if !any {
                        continue;
                    }
                    let cell = self.exact.cell(j * self.cols + i, self.nodes.len());
                    let y_mid = ry as f64 + 0.5;
                    for x in x0..x1 {
                        let pt = ExactCell::sample(cell, x, ry, || self.merc(x as f64 + 0.5, y_mid));
                        if pt[0].is_nan() {
                            continue;
                        }
                        let [sx, sy] =
                            t.world_to_screen([pt[0] * ws + off[0], pt[1].clamp(y_eps, y_max) * ws + off[1]]);
                        let px = sample(src, sx - 0.5, sy - 0.5);
                        if px != [0.0; 4] {
                            dst.blend(row_base + (x - o), px);
                        }
                    }
                }
            }
        }
        src.px.data.fill([0; 4]);
    }
}

/// Bilinear sample of a premultiplied target at pixel-center coordinates; transparent outside.
#[inline]
fn sample(t: &Target, x: f64, y: f64) -> Rgba {
    const INV_255: f32 = 1.0 / 255.0;
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
    let (fx1, fy1) = (1.0 - fx, 1.0 - fy);
    let (w00, w10, w01, w11) = (fx1 * fy1 * INV_255, fx * fy1 * INV_255, fx1 * fy * INV_255, fx * fy * INV_255);
    if x0 >= 0.0 && y0 >= 0.0 && x0 + 1.0 < t.w as f64 && y0 + 1.0 < t.h as f64 {
        let row0 = y0 as usize * t.w + x0 as usize;
        let a = t.px[row0];
        let b = t.px[row0 + 1];
        let c = t.px[row0 + t.w];
        let d = t.px[row0 + t.w + 1];
        if (u32::from_ne_bytes(a) | u32::from_ne_bytes(b) | u32::from_ne_bytes(c) | u32::from_ne_bytes(d)) == 0 {
            return [0.0; 4];
        }
        return std::array::from_fn(|k| a[k] as f32 * w00 + b[k] as f32 * w10 + c[k] as f32 * w01 + d[k] as f32 * w11);
    }
    let at = |xi: f64, yi: f64| -> [u8; 4] {
        if xi < 0.0 || yi < 0.0 || xi >= t.w as f64 || yi >= t.h as f64 {
            return [0; 4];
        }
        t.px[yi as usize * t.w + xi as usize]
    };
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1.0, y0), at(x0, y0 + 1.0), at(x0 + 1.0, y0 + 1.0));
    std::array::from_fn(|k| a[k] as f32 * w00 + b[k] as f32 * w10 + c[k] as f32 * w01 + d[k] as f32 * w11)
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
            r.array_windows().map(|[a, b]| a[0] as i64 * b[1] as i64 - b[0] as i64 * a[1] as i64).sum::<i64>()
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
            r.array_windows().map(|[a, b]| a[0] as i64 * b[1] as i64 - b[0] as i64 * a[1] as i64).sum::<i64>() / 2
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
                    |r: &[[f64; 2]]| r.array_windows().map(|[a, b]| a[0] * b[1] - b[0] * a[1]).sum::<f64>() / 2.0;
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
            r.array_windows().map(|[a, b]| a[0] as i64 * b[1] as i64 - b[0] as i64 * a[1] as i64).sum::<i64>() / 2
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
            r.array_windows().map(|[a, b]| a[0] as i64 * b[1] as i64 - b[0] as i64 * a[1] as i64).sum::<i64>()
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

    proptest::proptest! {
        #![proptest_config(crate::proptests::cases(192))]

        /// Skipping what is outside the disk of a tilted globe, and not asking for what is inside, finds the same
        /// pixels as the inverse projection of each.
        #[test]
        fn tilted_globes_cover_the_pixels_with_a_position(
            center in [-200f64..200., -85f64..85.],
            zoom in proptest::prop_oneof![-1f64..4., 4f64..11.],
            size in [1u32..220, 1u32..220],
            (pitch, roll, bearing) in (0.1f64..84.9, angle(), angle()),
            pixel_ratio in proptest::prop_oneof![proptest::prelude::Just(1.), 0.6f64..2.5],
            margin in proptest::prop_oneof![proptest::prelude::Just(0), 1u32..40],
        ) {
            let [width, height] = size;
            let view = View { center, zoom, bearing, width, height, pixel_ratio, margin, tiled: false };
            let (full, _) = Warp::new_rolled_globe(&view, 1., pitch, roll, [0.; 4]);
            proptest::prop_assert!(full.disk_rows().is_some());
            for warp in [&full, &full.without_margin()] {
                let ([w, h], o) = (warp.size, warp.offset);
                let centers = (0..h).flat_map(|y| (0..w).map(move |x| [x, y].map(|v| (v + o) as f64 + 0.5)));
                let exact: Vec<_> = centers.map(|[x, y]| warp.merc(x, y)[0].is_finite()).collect();
                let mut covered = vec![false; w * h];
                for run in warp.globe_coverage() {
                    covered[run.clone()].fill(true);
                }
                proptest::prop_assert!(covered == exact);
                if !full.is_empty() {
                    let found: Vec<_> = warp.pixel_world().map(|p| p[0].is_finite()).collect();
                    proptest::prop_assert!(found == exact);
                }
                proptest::prop_assert!(!warp.all_valid || exact.iter().all(|e| *e));
            }
        }
    }

    fn angle() -> impl proptest::strategy::Strategy<Value = f64> {
        use proptest::prelude::*;
        prop_oneof![1 => Just(0.), 1 => Just(90.), 1 => Just(-90.), 1 => Just(180.), 4 => -180f64..180.]
    }

    #[test]
    fn tilted_disk_rows_leave_few_pixels_to_check() {
        let view = View { zoom: 1., width: 512, height: 512, tiled: false, ..View::tile(0, 0, 0, 512) };
        for (pitch, roll) in [(20., 0.), (60., 30.), (80., 90.)] {
            let (warp, _) = Warp::new_rolled_globe(&view, 1., pitch, roll, [0.; 4]);
            let rows = warp.disk_rows().unwrap();
            let count = |r: &std::ops::Range<u32>| r.len();
            let [outer, inner] =
                [rows.iter().map(|r| count(&r.outer)).sum::<usize>(), rows.iter().map(|r| count(&r.inner)).sum()];
            assert!(inner > 1000 && outer < 512 * 512, "{pitch} {roll}: {inner} {outer}");
            assert!(outer - inner < 12 * 512, "{pitch} {roll}: {inner} {outer}");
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

    #[test]
    fn world_to_screen_batch_matches_scalar_with_and_without_bearing() {
        for projjson in [
            test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
            test_crs::projected(
                "Lambert Azimuthal Equal Area",
                test_crs::WGS84,
                &[("Latitude of natural origin", 90.0)],
            ),
        ] {
            for bearing in [0.0, 37.0] {
                for margin in [0, 8] {
                    let view = ProjectedView {
                        projjson: projjson.clone(),
                        bbox: [-1.2e7, -8e6, 1.2e7, 8e6],
                        bearing,
                        width: 128,
                        height: 96,
                        pixel_ratio: 1.5,
                        margin,
                        tiled: false,
                    };
                    let (warp, merc) = Warp::new(&view).unwrap();
                    let merc = merc.unwrap();
                    let t = Transform::new(
                        merc.center,
                        merc.zoom,
                        merc.bearing,
                        merc.width as f64,
                        merc.height as f64,
                        warp.picture_ratio,
                    )
                    .reprojected(Rc::new(warp));
                    let pts: Vec<[f64; 2]> = (-4..=4)
                        .flat_map(|iy| {
                            (-6..=6).map(move |ix| {
                                [
                                    tile::mercator_x(ix as f64 * 25.0) * t.world_size,
                                    tile::mercator_y(iy as f64 * 18.0) * t.world_size,
                                ]
                            })
                        })
                        .collect();
                    let expected: Vec<[f64; 2]> = pts.iter().map(|&p| t.world_to_screen(p)).collect();
                    let mut actual = pts;
                    t.world_to_screen_batch(&mut actual);
                    for (e, a) in expected.iter().zip(&actual) {
                        assert!(
                            (e[0] - a[0]).abs() < 1e-10 && (e[1] - a[1]).abs() < 1e-10,
                            "bearing={bearing} margin={margin}: expected {e:?}, got {a:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn composite_matches_reference_across_bearing_edges_and_polar_caps() {
        let ref_sample = |t: &Target, x: f64, y: f64| -> Rgba {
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
        };
        for (projjson, bbox) in [
            (test_crs::projected("Equal Earth", test_crs::WGS84, &[]), [-1.8e7, -9e6, 1.8e7, 9e6]),
            (
                test_crs::projected(
                    "Lambert Azimuthal Equal Area",
                    test_crs::WGS84,
                    &[("Latitude of natural origin", 90.0)],
                ),
                [-6e6, -6e6, 6e6, 6e6],
            ),
        ] {
            for bearing in [0.0, 35.0] {
                let view = ProjectedView {
                    projjson: projjson.clone(),
                    bbox,
                    bearing,
                    width: 96,
                    height: 64,
                    pixel_ratio: 1.0,
                    margin: 4,
                    tiled: false,
                };
                let (warp, merc) = Warp::new(&view).unwrap();
                let merc = merc.unwrap();
                let t = Transform::new(
                    merc.center,
                    merc.zoom,
                    merc.bearing,
                    merc.width as f64,
                    merc.height as f64,
                    warp.picture_ratio,
                );
                let sw = (merc.width as f64 * warp.picture_ratio).round().max(1.0) as usize;
                let sh = (merc.height as f64 * warp.picture_ratio).round().max(1.0) as usize;
                let mut src = Target::new(sw, sh);
                for y in 0..sh {
                    for x in 0..sw {
                        // Mix opaque, translucent, and transparent pixels.
                        if (x + y) % 7 != 0 {
                            let a = (((x * 13 + y * 29) % 200) + 55) as u8;
                            let r = (((x * 5) % 256) * a as usize / 255) as u8;
                            let g = (((y * 7) % 256) * a as usize / 255) as u8;
                            let b = ((((x ^ y) * 3) % 256) * a as usize / 255) as u8;
                            src.px[y * sw + x] = [r, g, b, a];
                        }
                    }
                }
                let mut expected = Target::cleared(warp.size[0], warp.size[1], [40, 60, 80, 255]);
                let (ws, off) = (t.world_size, t.aligned_offset());
                let y_eps = 0.5 / (ws * t.pixel_ratio).max(1.0);
                for (i, m) in warp.inner_pixels() {
                    if m[0].is_nan() {
                        continue;
                    }
                    let my = m[1].clamp(y_eps, 1.0 - y_eps);
                    let [sx, sy] = t.world_to_screen([m[0] * ws + off[0], my * ws + off[1]]);
                    let px = ref_sample(&src, sx - 0.5, sy - 0.5);
                    if px != [0.0; 4] {
                        expected.blend(i, px);
                    }
                }
                let mut actual = Target::cleared(warp.size[0], warp.size[1], [40, 60, 80, 255]);
                warp.composite(&mut src, &t, &mut actual);
                assert!(src.px.iter().all(|&p| p == [0; 4]), "src must be cleared");
                for (idx, (e, a)) in expected.px.iter().zip(&actual.px.data).enumerate() {
                    for ch in 0..4 {
                        assert!(
                            e[ch].abs_diff(a[ch]) <= 1,
                            "bearing={bearing} px={idx} ch={ch}: expected {e:?}, got {a:?}"
                        );
                    }
                }
            }
        }
    }
}
