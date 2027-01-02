//! Prototype: tiles on a sphere for a GPU.
//!
//! The geometry stays that of a flat map, cut along a grid of cells, and the shader puts each vertex on the
//! sphere. A turn of the globe then sends no geometry, and an edited feature replaces only its own part.
use super::{EXTENT, HashMap, Layer};
use crate::expression::style::LayerType;
use crate::tile::{RenderTile, Transform, mercator_lat};
use std::f64::consts::TAU;

/// How far a cell may be from the sphere, in CSS pixels.
const SAGITTA: f64 = 0.25;
/// Zooms by which a tile is larger than usual, from where the middle of the tile is too far away for 32 bits.
const LARGE: u8 = 8;
const MAX_CELLS: u32 = 128;
const EARTH: f64 = 6_371_008.8;
/// How close to the camera a building shows, by the distance of the center of the view.
const NEAR: f64 = 0.01;
/// The y of a vertex at the north pole. That of the south pole is its opposite.
pub(crate) const POLE: f64 = -32768.;
/// Numbers of a tile for the shader.
pub(crate) const NUMBERS: usize = 36;
/// The poles to which the tile goes on, one for the north and two for the south, plus four if the anchor is not the
/// middle of the tile, and the tangent of a quarter of the roll, whose sine and cosine are exact fractions of it.
pub(crate) const CELLS: usize = 24;
const POLES: usize = 25;
/// Those that say where the world ends in the tile: `GlobeCamera::end`, and how far a cell may go beyond it. Without
/// such an end, the first is the farthest ground that a flat map shows, in distances of the center of the view.
const END: usize = 28;
/// The cosine and the sine of the pitch, and the distance of the camera in radii of the globe.
const TILT: usize = 32;

/// The camera of a globe, or of its transition from or to a flat map. The view is that of
/// `projection::Globe`.
pub(crate) struct GlobeCamera {
    center: [f64; 2],
    bearing: f64,
    /// The sine and the cosine of the pitch.
    pitch: [f64; 2],
    /// In radians from -π to π.
    roll: f64,
    size: [f64; 2],
    /// The radius of the globe and the distance of the camera from the center of the view, in CSS pixels.
    radius: f64,
    distance: f64,
    /// `cos` of the center's latitude, by which the globe is larger than the flat map.
    planet: f64,
    /// The weight of the globe. The rest is flat.
    pub(crate) globeness: f64,
    /// Whether the globe hides everything behind it.
    pub(crate) covers_view: bool,
    /// The flat map with the same center and scale.
    pub(crate) flat: Transform,
    /// How high above the center of the view the camera aims, in radii of the globe.
    focus: f64,
}

/// Where a tile is, for `raise` and the shaders.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub(crate) numbers: [f32; NUMBERS],
    pub(crate) turn: [f64; 2],
    pub(crate) to_screen: [f64; 4],
}

impl Place {
    /// Whether a point of `GlobeCamera::raise` is in front of the camera, and not behind the horizon.
    pub(crate) fn shows(&self, &[_, _, z, _, below, height]: &[f64; 6]) -> bool {
        let [globeness, cos, distance, focus] = [19, 32, 34, 35].map(|i| f64::from(self.numbers[i]));
        // The square of the distance of the camera from the center of the globe.
        let far = 1. + distance * (distance + 2. * cos) + focus * (2. + 2. * distance * cos + focus);
        z >= 0. && (globeness <= 0.2 || below <= 0. || below * below * far <= height * (2. + height) * (far - 1.))
    }
}

/// How a tile's geometry is cut. The same for everything in the tile, so that all parts meet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Grid {
    /// Cells on each side. A flat map has one, which cuts nothing.
    pub(crate) cells: u32,
    /// Whether the tile goes on to a pole.
    pub(crate) north: bool,
    pub(crate) south: bool,
    /// Whether the tile's buffer is the tile itself on the other side.
    pub(crate) whole: bool,
}

impl Grid {
    /// That of a tile on a globe, or on a flat map that only the camera tilts.
    pub(crate) fn at(tile: &RenderTile, globeness: f64) -> Self {
        if globeness == 0. { Self { cells: 1, ..Self::default() } } else { Self::of(tile) }
    }

    /// Cells for the largest scale at which the tile shows. A chord of an angle `a` is up to
    /// `radius * a² / 8` from its arc. That falls with the zoom, and with the square of the cells.
    fn of(tile: &RenderTile) -> Self {
        let (z, y) = (i32::from(tile.canonical.z), tile.canonical.y);
        let radius = 512. * 2f64.powi(i32::from(tile.overscaled_z) + 1) / TAU;
        let angle = TAU / 2f64.powi(z);
        let cells = (radius * angle * angle / 8. / SAGITTA).sqrt().ceil().max(1.) as u32;
        // The CPU and GL JS cut low zooms at least this often (`Granularity::Fill`).
        let cells = cells.max(MAX_CELLS >> z.min(31));
        Self {
            cells: cells.next_power_of_two().min(MAX_CELLS),
            north: y == 0,
            south: y == (1u32 << z) - 1,
            whole: z == 0,
        }
    }

    pub(crate) fn cuts(self) -> bool {
        self.cells > 1 || self.north || self.south || self.whole
    }

    pub(crate) fn cell(self) -> f64 {
        EXTENT / f64::from(self.cells.max(1))
    }
}

impl GlobeCamera {
    pub(crate) fn new(view: &crate::View, warp: &crate::reproject::Warp) -> Self {
        let (_, radius, distance, planet) = crate::reproject::Warp::globe_projection(view, warp.globeness(), 0.);
        let size = [view.width, view.height].map(f64::from);
        Self {
            center: view.center,
            bearing: view.bearing,
            pitch: warp.tilt().map_or([0., 1.], |t| t.0),
            roll: (warp.roll - (warp.roll / 360.).round() * 360.).to_radians(),
            size,
            radius,
            distance,
            planet,
            globeness: if warp.globeness() >= 0.9999 { 1. } else { warp.globeness() },
            covers_view: warp.all_valid,
            flat: Transform::unconstrained(view.center, view.zoom, view.bearing, size[0], size[1], view.pixel_ratio),
            focus: 0.,
        }
    }

    /// The globe from above, as large as the picture of the ground. It has all that is seen from there, so nothing
    /// is beside it.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn from_above(view: &crate::View, warp: &crate::reproject::Warp, reach: &crate::tile::Reach) -> Self {
        let mut globe = Self::new(view, warp);
        globe.flat.set_reach(Some(reach.clone()));
        globe.size = globe.flat.pixel_size().map(|n| n as f64 / view.pixel_ratio);
        globe.distance = 1.5 * globe.size[1];
        (globe.pitch, globe.covers_view) = ([0., 1.], true);
        globe
    }

    /// Let the camera aim at the ground above the center, in radii of the globe.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn aim(&mut self, focus: f64) {
        self.focus = focus;
    }

    /// The layers that the shader can put on the sphere.
    pub(crate) fn draws(kind: &LayerType) -> bool {
        matches!(
            kind,
            LayerType::Background
                | LayerType::Fill
                | LayerType::Line
                | LayerType::Circle
                | LayerType::Heatmap
                | LayerType::Symbol
                | LayerType::Raster
                | LayerType::Hillshade
                | LayerType::ColorRelief
                | LayerType::FillExtrusion
        )
    }

    /// What `project` of the shaders needs for a tile that is moved by `shift` CSS pixels.
    ///
    /// A position is its difference from an anchor, the middle of the tile, in a frame in which that lies at a
    /// longitude of zero. Large numbers then only occur here, and 32 bits are enough at any zoom. In a tile that is
    /// many times as large as the view, its anchor is the whole unit next to the center of the view.
    pub(crate) fn numbers(&self, tile: &RenderTile, shift: [f64; 2]) -> [f32; NUMBERS] {
        let middle = EXTENT / 2.;
        if self.globeness == 0. || tile.overscaled_z < tile.canonical.z + LARGE {
            return self.numbers_from(tile, [middle; 2], shift);
        }
        let count = 2f64.powi(tile.canonical.z.into());
        let x = self.turn(self.tile_lng(tile, middle)) / -360. * count * EXTENT + middle;
        let y = (crate::tile::mercator_y(self.center[1]) * count - f64::from(tile.canonical.y)) * EXTENT;
        self.numbers_from(tile, [x, y].map(|v| v.round().clamp(0., EXTENT)), shift)
    }

    fn tile_lng(&self, tile: &RenderTile, x: f64) -> f64 {
        (f64::from(tile.canonical.x) + x / EXTENT) / 2f64.powi(tile.canonical.z.into()) * 360. - 180.
    }

    fn numbers_from(&self, tile: &RenderTile, anchor: P, shift: [f64; 2]) -> [f32; NUMBERS] {
        let mut out = self.numbers_at(tile, self.tile_lng(tile, anchor[0]), anchor, shift);
        self.set_end(&mut out, tile, [0., EXTENT]);
        out
    }

    /// Raised geometry may appear at both ends of the flat map during a transition.
    pub(crate) fn places(&self, ctx: &super::Ctx, tile: &RenderTile, shift: [f64; 2]) -> (Place, Option<Place>) {
        let (turn, to_screen) = super::gpu::placement(ctx, tile, shift);
        // The light is in the frame of the middle of the tile.
        let place = Place { numbers: self.numbers_from(tile, [EXTENT / 2.; 2], shift), turn, to_screen };
        let mut other = place;
        let second = self.other_side(&mut other.numbers, turn, &mut other.to_screen).then_some(other);
        (place, second)
    }

    /// The farthest ground that a flat map shows, in distances of the center of the view.
    fn farthest(&self) -> f64 {
        let altitude = self.pitch[1] * self.distance * crate::projection::EARTH_RADIUS_M / self.radius;
        self.pitch[1] / crate::projection::map_end(self.pitch, altitude)
    }

    /// A few large tiles that cover all of the ground that a tilted camera shows: their zoom, columns and rows. Those of
    /// a flat map are less than 30000 units high, from where the shaders see a pole.
    fn reach(&self) -> (u8, std::ops::RangeInclusive<i64>, std::ops::RangeInclusive<i64>) {
        let world = self.flat.world_size;
        let center = [0, 1].map(|i| self.flat.center[i] / world);
        let mut reach = [0., center[1], center[1]];
        if self.globeness < 1. {
            let far = self.farthest();
            // The tangent of the angle to a corner of the view, which a roll can put at the top.
            let corner = self.size[0].hypot(self.size[1]) / self.size[1] / 3.;
            let [sin, cos] = self.pitch;
            // To the end of the map, or to the top of the view if its rays meet the ground before that.
            let steep = cos - corner * sin;
            let top = if steep > 0. { corner / steep } else { f64::INFINITY };
            let ahead = top.min((far - 1.) / sin.max(1e-6));
            let radius = self.distance / world * (far.min(1. + ahead * sin) * corner).hypot(ahead);
            reach = [radius, center[1] - radius, center[1] + radius];
        }
        if self.globeness > 0. {
            // From the center to the place below the camera, and on to the horizon.
            let k = self.distance / self.radius;
            let (beside, up) = (k * self.pitch[0], 1. + k * self.pitch[1]);
            let angle = beside.atan2(up) + (1. / beside.hypot(up)).acos();
            let lat = self.center[1].to_radians();
            let [north, south] = [lat + angle, lat - angle];
            let y = |lat: f64| crate::tile::mercator_y(lat.to_degrees().clamp(-90., 90.)).clamp(0., 1.);
            let around = north.max(-south) < std::f64::consts::FRAC_PI_2;
            let aside = if around { (angle.sin() / lat.cos()).min(1.).asin() / TAU } else { 0.5 };
            reach = [reach[0].max(aside), reach[1].min(y(north)), reach[2].max(y(south))];
        }
        let side = (2. * reach[0]).max(reach[2] - reach[1]);
        // Tiles of the levels below would end on this side of a globe.
        let (least, most) = if self.globeness == 0. { (0., 2.) } else { (2., 4.) };
        let z = (most / side).log2().floor().clamp(least, self.flat.zoom.max(least)) as u8;
        let count = 2f64.powi(z.into());
        let range = |low: f64, high: f64| (low * count).floor() as i64..=(high * count).floor() as i64;
        let last = count as i64 - 1;
        let rows = range(reach[1].max(0.), reach[2].min(1.));
        let rows = (*rows.start()).min(last)..=(*rows.end()).min(last);
        (z, range(center[0] - reach[0], center[0] + reach[0]), rows)
    }

    fn large_tile(&self, z: u8, x: i64, y: i64) -> RenderTile {
        let count = 1 << z;
        let canonical = crate::tile::TileId { z, x: x.rem_euclid(count) as u32, y: y as u32 };
        let wrap = x.div_euclid(count) as i32;
        RenderTile { overscaled_z: z.max(self.flat.zoom.max(0.) as u8), wrap, canonical }
    }

    /// Those tiles.
    pub(crate) fn ground(&self) -> Vec<RenderTile> {
        let (z, columns, rows) = self.reach();
        let mut tiles =
            rows.flat_map(|y| columns.clone().map(move |x| (x, y))).map(|(x, y)| self.large_tile(z, x, y)).collect();
        self.once(&mut tiles);
        tiles
    }

    /// The same as one square of a flat map: the first tile, and how many there are side by side and one below another.
    pub(crate) fn sheet(&self) -> (RenderTile, [i64; 2]) {
        let (z, columns, rows) = self.reach();
        let size = [&columns, &rows].map(|range| range.end() - range.start() + 1);
        (self.large_tile(z, *columns.start(), *rows.start()), size)
    }

    /// How many cells around a small globe seen from above its outline goes along, which is that of the CPU and GL JS.
    pub(crate) fn outline_cells(&self) -> Option<usize> {
        (self.globeness == 1. && !self.tilted())
            .then(|| crate::projection::outline_cells(self.flat.world_size))
            .flatten()
    }

    /// Whether the camera is tilted.
    pub(crate) fn tilted(&self) -> bool {
        self.pitch[0] != 0.
    }

    /// How far rasters and elevations are moved to meet the pixels. Only a flat map does that.
    pub(crate) fn raster_shift(&self, ctx: &super::Ctx) -> [f64; 2] {
        if self.globeness == 0. { ctx.transform.aligned_offset() } else { [0.; 2] }
    }

    /// How a tile is cut.
    pub(crate) fn grid(&self, tile: &RenderTile) -> Grid {
        Grid::at(tile, self.globeness)
    }

    /// Whether this is a transition, in which the flat map ends in the west and in the east.
    pub(crate) fn has_ends(&self) -> bool {
        0. < self.globeness && self.globeness < 1.
    }

    /// In a transition, the flat map ends half a world from the center of the view. If that is between
    /// two x of a tile, one copy of the tile shows what is before it, and `other_side` the rest.
    pub(crate) fn set_end(&self, numbers: &mut [f32; NUMBERS], tile: &RenderTile, [low, high]: [f64; 2]) {
        let count = 2f64.powi(tile.canonical.z.into());
        let left = f64::from(tile.wrap) + f64::from(tile.canonical.x) / count;
        let center = crate::tile::mercator_x(self.center[0].clamp(-MAX_LNG, MAX_LNG));
        let ends = [(0.5, -1.), (-0.5, 1.)].map(|(half, side)| ((center + half - left) * count * EXTENT, side));
        let end = ends.into_iter().find(|&(x, _)| self.has_ends() && low < x && x < high);
        let (x, side) = end.unwrap_or_else(|| (if self.globeness == 0. { self.farthest() } else { 0. }, 0.));
        numbers[END..TILT].copy_from_slice(&[x as f32, side as f32, self.grid(tile).cell() as f32, 0.]);
    }

    /// Change a draw into that of the tile's copy on the other side of the world, if both show.
    pub(crate) fn other_side(&self, numbers: &mut [f32], turn: [f64; 2], to_screen: &mut [f64; 4]) -> bool {
        let side = f64::from(numbers[END + 1]);
        let world = self.flat.world_size * self.flat.pixel_ratio;
        to_screen[2] += side * world * turn[0];
        to_screen[3] += side * world * turn[1];
        numbers[END + 1] = -numbers[END + 1];
        side != 0.
    }

    /// A mark is on one side of the end only, unlike a cell.
    pub(crate) fn is_mark(numbers: &mut [f32]) {
        numbers[END + 2] = 0.;
    }

    /// Shapes go on to a pole at the very end of a transition, as in GL JS.
    pub(crate) fn has_no_pole(numbers: &mut [f32]) {
        numbers[END + 3] = 1.;
    }

    /// The whole world as a tile, with the center of the view in its middle, so that it ends behind
    /// the globe: `numbers`, `TileShapes::turn` and `TileShapes::to_screen`.
    pub(crate) fn world(&self) -> ([f32; NUMBERS], [f64; 2], [f64; 4]) {
        let world = RenderTile {
            overscaled_z: self.flat.zoom.max(0.) as u8,
            wrap: 0,
            canonical: crate::tile::TileId { z: 0, x: 0, y: 0 },
        };
        let size = self.flat.world_size;
        let corner = |x: f64, y: f64| self.flat.world_to_screen([self.flat.center[0] + (x - 0.5) * size, y * size]);
        let (a, right) = (corner(0., 0.), corner(1., 0.));
        let side = [right[0] - a[0], right[1] - a[1]];
        let length = side[0].hypot(side[1]);
        let scale = length / EXTENT;
        (
            self.numbers_at(&world, self.center[0], [EXTENT / 2.; 2], [0.; 2]),
            side.map(|v| v / length),
            [scale, scale, a[0], a[1]],
        )
    }

    /// The longitude in degrees from the center of the view. It wraps in degrees, where a turn is exact.
    fn turn(&self, lng: f64) -> f64 {
        (lng - self.center[0] + 540.).rem_euclid(360.) - 180.
    }

    /// [east, north, up] at the center of the view, for the axes of the frame of a tile that is `turn` degrees
    /// from there.
    fn axes(&self, turn: f64) -> [[f64; 3]; 3] {
        let (sin_l, cos_l) = turn.to_radians().sin_cos();
        let (sin_c, cos_c) = self.center[1].clamp(-90., 90.).to_radians().sin_cos();
        [[cos_l, 0., sin_l], [sin_l * sin_c, cos_c, -cos_l * sin_c], [-sin_l * cos_c, sin_c, cos_l * cos_c]]
    }

    /// A direction as [east, south, up] at the center of the view, for the axes of the frame of a tile.
    pub(crate) fn in_tile(&self, tile: &RenderTile, [e, s, u]: [f64; 3]) -> [f64; 3] {
        let lng = (f64::from(tile.canonical.x) + 0.5) / 2f64.powi(tile.canonical.z.into()) * 360. - 180.;
        let [east, north, up] = self.axes(self.turn(lng));
        std::array::from_fn(|i| e * east[i] - s * north[i] + u * up[i])
    }

    /// Where a point of a tile shows that is some meters above the ground: x, y and the depth in the output,
    /// before the division by the fourth value, how far it is below the plane through the horizon, and its height in
    /// radii. Also return the local up vector for lighting. `None` is beyond the end of the flat map.
    pub(crate) fn raise(&self, place: &Place, p: P, height: f64) -> Option<([f64; 6], [f64; 3])> {
        let g = place.numbers.map(f64::from);
        // Beyond the end of the flat map.
        if (g[28] - p[0]) * g[29] > g[30] {
            return None;
        }
        let [w, h] = self.flat.pixel_size().map(|n| n as f64);
        let (x, y) = (p[0] * place.to_screen[0], p[1] * place.to_screen[1]);
        let ([cos, sin], [tx, ty]) = (place.turn, [place.to_screen[2], place.to_screen[3]]);
        let flat = [(x * cos - y * sin + tx) / w * 2. - 1., 1. - (x * sin + y * cos + ty) / h * 2.];
        let raised = height / EARTH;
        let up = (raised - g[35]) * 3. / g[34];
        let flat = [flat[0], flat[1] * g[32] + up * g[33], 1. + (flat[1] * g[33] - up * g[32]) / 3.];
        let q = [p[0] + g[22], p[1] + g[23]];
        let (a, b) = ((q[0] - 4096.) * g[16] / 2., (4096. - q[1]) * g[16] / 2.);
        let double = 2. * b.sinh() * b.cosh();
        let grow = 2. * b.sinh().powi(2) + g[17] * double;
        let c = g[18] / (1. + grow);
        let at =
            [2. * a.sin() * a.cos() * c, double * c * g[18], -g[18] * grow / (1. + grow) - 2. * a.sin().powi(2) * c];
        let v = [at[0], at[1] + g[17], at[2] + g[18]];
        let at: [f64; 3] = std::array::from_fn(|i| at[i] + v[i] * raised);
        let row = |i: usize| g[i] * at[0] + g[i + 1] * at[1] + g[i + 2] * at[2] + g[i + 3];
        let [x, y, z] = [row(0), row(4), row(12)];
        let mix = |flat: f64, round: f64| flat + (round - flat) * g[19];
        let depth = mix(flat[2], z);
        let (x, y) = (mix(flat[0], x), mix(flat[1], y));
        let (sin, cos) = (4. * g[POLES + 1].atan()).sin_cos();
        let (x, y) = (x * cos - y * sin * h / w, y * cos + x * sin * w / h);
        Some(([(x + depth) * w / 2., (depth - y) * h / 2., depth - NEAR, depth, -2. * row(8), raised], v))
    }

    fn numbers_at(&self, tile: &RenderTile, lng: f64, [x, y]: P, shift: [f64; 2]) -> [f32; NUMBERS] {
        let count = 2f64.powi(tile.canonical.z.into());
        let lat = mercator_lat((f64::from(tile.canonical.y) + y / EXTENT) / count);
        let units = [x, y].map(|v| EXTENT / 2. - v);
        let (sin_t, cos_t) = lat.to_radians().sin_cos();
        let turn = self.turn(lng);
        let phi = self.center[1].clamp(-90., 90.).to_radians();
        let cos_c = phi.cos();
        let [east, north, near] = self.axes(turn);
        let anchor = |row: [f64; 3]| row[1] * sin_t + row[2] * cos_t;
        // `1 - near` without cancellation around the center of the view.
        let (a, b) = ((lat.to_radians() - phi) / 2., turn.to_radians() / 2.);
        let depth = 2. * (a.sin().powi(2) + cos_t * cos_c * b.sin().powi(2));
        let (sin, cos) = (-self.bearing.to_radians()).sin_cos();
        let scale = self.size.map(|n| 2. * self.radius / n);
        // The turn of the output has y down, and clip space has it up.
        let x: [f64; 3] = std::array::from_fn(|i| scale[0] * (east[i] * cos + north[i] * sin));
        let y: [f64; 3] = std::array::from_fn(|i| scale[1] * (north[i] * cos - east[i] * sin));
        let k = self.distance / self.radius;
        let row = |[a, b, c]: [f64; 3], d: f64| [a, b, c, d];
        let mix =
            |a: [f64; 4], s: f64, b: [f64; 4], t: f64| -> [f64; 4] { std::array::from_fn(|i| a[i] * s + b[i] * t) };
        // The same relative to the center of the view, where all but the last are zero.
        let (x, y, below) = (row(x, anchor(x)), row(y, anchor(y)), row(near.map(|v| -v), depth));
        let one = [0., 0., 0., 1.];
        let ([sin, cos], height) = (self.pitch, self.size[1] / 2.);
        // The height of the camera.
        let up = k * cos + self.focus;
        let far = ((k * sin).powi(2) + (1. + up).powi(2)).sqrt();
        let mut out = [0.; NUMBERS];
        out[..4].copy_from_slice(&x);
        out[4..8].copy_from_slice(&mix(y, cos, below, -scale[1] * sin));
        // Zero at the horizon and less than w in front of it, so that the near plane clips the far side.
        let facing = mix(below, -(1. + up), y, -k * sin * height / self.radius);
        out[8..12].copy_from_slice(&mix(facing, 0.5 / far, one, 0.5 / far * up));
        out[12..16].copy_from_slice(&mix(mix(below, cos * self.radius, y, sin * height), 1. / self.distance, one, 1.));
        out[TILT..].copy_from_slice(&[cos, sin, k, self.focus]);
        if self.globeness == 0. {
            out[END] = self.farthest();
        }
        // The camera is as much higher as what it aims at.
        out[7] -= scale[1] * sin * self.focus;
        out[15] += cos * self.focus / k;
        let tile_px = self.flat.world_size / count;
        let grid = self.grid(tile);
        out[16..END].copy_from_slice(&[
            TAU / count / EXTENT,
            sin_t,
            cos_t,
            self.globeness,
            self.planet,
            EXTENT / tile_px,
            units[0] + shift[0] * EXTENT / tile_px,
            units[1] + shift[1] * EXTENT / tile_px,
            f64::from(grid.cells),
            f64::from(u8::from(grid.north) + 2 * u8::from(grid.south) + 4 * u8::from(units != [0.; 2])),
            (self.roll / 4.).tan(),
            // Of a tile that is the whole world, no part outside shows.
            if grid.whole { 2. } else { 1. },
        ]);
        out.map(|v| v as f32)
    }

    /// A tile in the copies of the world that `view` may show: all of a flat map, and one of a globe. `view`
    /// covers what shows.
    pub(crate) fn copies(&self, tile: &RenderTile, view: &Transform) -> impl Iterator<Item = RenderTile> + use<> {
        let [w, h] = view.pixel_size().map(|v| v as f64);
        let x = [[0., 0.], [w, 0.], [0., h], [w, h]].map(|p| view.screen_to_world(p)[0] / view.world_size);
        let (low, high) = x.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(*v), b.max(*v)));
        // An image may go on beyond its tile.
        let wraps = if self.globeness == 0. { low.floor() as i32 - 1..=high.floor() as i32 + 1 } else { 0..=0 };
        let tile = *tile;
        wraps.map(move |wrap| RenderTile { wrap, ..tile })
    }

    /// Those of the tiles that are left of the cover after `once`.
    pub(crate) fn shown_once<'a>(
        &self,
        cover: &[RenderTile],
        tiles: &[super::TileFeatures<'a>],
    ) -> Vec<super::TileFeatures<'a>> {
        let mut left = cover.to_vec();
        self.once(&mut left);
        tiles.iter().filter(|tf| left.contains(&tf.tile)).copied().collect()
    }

    /// The tiles of a source, each once: a globe has no copies of the world, unlike a flat map.
    pub(crate) fn once(&self, tiles: &mut Vec<RenderTile>) {
        if self.globeness == 0. {
            return;
        }
        let x = |t: &RenderTile| f64::from(t.wrap) + (f64::from(t.canonical.x) + 0.5) / 2f64.powi(t.canonical.z.into());
        let center = crate::tile::mercator_x(self.center[0].clamp(-MAX_LNG, MAX_LNG));
        let mut best: HashMap<_, RenderTile> = HashMap::default();
        for tile in tiles.iter() {
            let kept = best.entry((tile.canonical, tile.overscaled_z)).or_insert(*tile);
            if (x(tile) - center).abs() < (x(kept) - center).abs() {
                *kept = *tile;
            }
        }
        tiles.retain(|t| best[&(t.canonical, t.overscaled_z)] == *t);
    }
}

const MAX_LNG: f64 = 1e6;

/// Whether the lines of a layer are cut before they get their width.
pub(super) fn cuts_paths(layer: &Layer) -> bool {
    *layer.layer_type() == LayerType::Line
}

type P = [f64; 2];

/// To a 64th of a tile unit, so that cells on both sides of an edge find the same point.
fn snap(v: f64) -> f64 {
    (v * 64.).round() / 64.
}

/// Where the segment crosses a line of the grid. The same from either end.
fn crossing(a: P, b: P, axis: usize, at: f64) -> P {
    let (a, b) = if (a[0], a[1]) <= (b[0], b[1]) { (a, b) } else { (b, a) };
    let t = (at - a[axis]) / (b[axis] - a[axis]);
    let other = 1 - axis;
    let mut out = [at; 2];
    out[other] = snap(a[other] + (b[other] - a[other]) * t);
    out
}

/// Add the points at which `a`–`b` crosses the grid, in order, without its ends.
pub(super) fn cut_segment(a: P, b: P, cell: f64, out: &mut Vec<P>) {
    let start = out.len();
    for axis in 0..2 {
        let (low, high) = (a[axis].min(b[axis]), a[axis].max(b[axis]));
        let mut i = (low / cell).floor() + 1.;
        while i * cell < high {
            out.push(crossing(a, b, axis, i * cell));
            i += 1.;
        }
    }
    let along = |p: &P| (p[0] - a[0]) * (b[0] - a[0]) + (p[1] - a[1]) * (b[1] - a[1]);
    out[start..].sort_unstable_by(|p, q| along(p).total_cmp(&along(q)));
    let mut last = a;
    let mut kept = start;
    for i in start..out.len() {
        if out[i] != last && out[i] != b {
            last = out[i];
            out[kept] = last;
            kept += 1;
        }
    }
    out.truncate(kept);
}

/// Like `cut_segment`, for a segment that gets a width. Next to a corner, a piece shorter than the inside of the
/// join overlaps the next one, which shows in a translucent line. So no cut is so close to an end, and a piece
/// can be that much longer than a cell: `moved` in map-shaders.ts allows for it.
#[cfg(feature = "gpu-prototype")]
pub(super) fn cut_line(a: P, b: P, grid: Grid, out: &mut Vec<P>) {
    let start = out.len();
    let cell = grid.cell();
    cut_segment(a, b, cell, out);
    let near = (cell / 8.).min(MAX_JOIN);
    let mut kept = start;
    for i in start..out.len() {
        let p = out[i];
        // Nothing shows beyond the sides of a tile that is the whole world.
        let side = grid.whole && (p[0] == 0. || p[0] == EXTENT);
        if side || [a, b].iter().all(|end| (p[0] - end[0]).hypot(p[1] - end[1]) > near) {
            out[kept] = p;
            kept += 1;
        }
    }
    out.truncate(kept);
}

/// 16 CSS pixels at the zoom of the tile.
#[cfg(feature = "gpu-prototype")]
const MAX_JOIN: f64 = EXTENT / 32.;

/// The part of a convex polygon on one side of a line of the grid.
fn clip(input: &[P], axis: usize, at: f64, above: bool, out: &mut Vec<P>) {
    out.clear();
    let inside = |p: P| if above { p[axis] >= at } else { p[axis] <= at };
    for (i, &p) in input.iter().enumerate() {
        let q = input[(i + 1) % input.len()];
        if inside(p) {
            out.push(p);
        }
        if inside(p) != inside(q) && p[axis] != at && q[axis] != at {
            out.push(crossing(p, q, axis, at));
        }
    }
}

/// Cut a triangle into the cells of the grid, and call `each` for the corners of each part. Nothing
/// is left beyond an edge of the tile where the world ends.
pub(super) fn cut_triangle(triangle: [P; 3], grid: Grid, buffers: &mut [Vec<P>; 4], mut each: impl FnMut(&[P])) {
    let cell = grid.cell();
    let range = |points: &[P], axis: usize, low: bool, high: bool| {
        let (a, b) =
            points.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| (a.min(p[axis]), b.max(p[axis])));
        let a = if low { a.max(0.) } else { a };
        let b = if high { b.min(EXTENT) } else { b };
        ((a / cell).floor() as i64, (b / cell).ceil() as i64)
    };
    let [column, rest, part, spare] = buffers;
    let (x0, x1) = range(&triangle, 0, grid.whole, grid.whole);
    for x in x0..x1 {
        clip(&triangle, 0, x as f64 * cell, true, spare);
        clip(spare, 0, (x + 1) as f64 * cell, false, column);
        if column.len() < 3 {
            continue;
        }
        let (y0, y1) = range(column, 1, grid.north, grid.south);
        for y in y0..y1 {
            clip(column, 1, y as f64 * cell, true, rest);
            clip(rest, 1, (y + 1) as f64 * cell, false, part);
            if part.len() >= 3 {
                each(part);
            }
        }
    }
}

/// Cut a triangle like `cut_triangle`, and call `each` for the triangles on screen of what shows of it:
/// within `range` of x, and where `project` is finite. `middle` is the center of the view on screen.
pub(super) fn show_triangle(
    triangle: [P; 3],
    grid: Grid,
    range: Option<[f64; 2]>,
    (project, middle): (impl Fn(P) -> P, P),
    buffers: &mut [Vec<P>; 4],
    mut each: impl FnMut([P; 3]),
) {
    let (mut kept, mut rest, mut screen) = (Vec::new(), Vec::new(), Vec::new());
    let visible = |p: P| Some(project(p)).filter(|q| q[0].is_finite() && q[1].is_finite());
    cut_triangle(triangle, grid, buffers, |part| {
        kept.clear();
        kept.extend_from_slice(part);
        for (at, above) in range.into_iter().flat_map(|[low, high]| [(low, true), (high, false)]) {
            clip(&kept, 0, at, above, &mut rest);
            std::mem::swap(&mut kept, &mut rest);
        }
        screen.clear();
        for (i, &p) in kept.iter().enumerate() {
            let q = kept[(i + 1) % kept.len()];
            let ends = [visible(p), visible(q)];
            screen.extend(ends[0]);
            // Where the edge goes behind the horizon.
            if ends[0].is_some() != ends[1].is_some() {
                let (mut shown, mut hidden) = if ends[0].is_some() { (p, q) } else { (q, p) };
                for _ in 0..12 {
                    let half = [(shown[0] + hidden[0]) / 2., (shown[1] + hidden[1]) / 2.];
                    *(if visible(half).is_some() { &mut shown } else { &mut hidden }) = half;
                }
                // A chord between two such points is inside the horizon. The masks of the tiles cut what is outside.
                screen.extend(visible(shown).map(|p| {
                    let d = [p[0] - middle[0], p[1] - middle[1]];
                    let length = d[0].hypot(d[1]).max(1.);
                    [p[0] + d[0] / length, p[1] + d[1] / length]
                }));
            }
        }
        for i in 2..screen.len() {
            each([screen[0], screen[i - 1], screen[i]]);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile::MAX_LAT;
    use crate::tile::TileId;

    fn tile(z: u8, x: u32, y: u32) -> RenderTile {
        RenderTile { overscaled_z: z, wrap: 0, canonical: TileId { z, x, y } }
    }

    fn area(points: &[P]) -> f64 {
        (0..points.len())
            .map(|i| {
                let (a, b) = (points[i], points[(i + 1) % points.len()]);
                (a[0] * b[1] - b[0] * a[1]) / 2.
            })
            .sum()
    }

    #[test]
    fn cells_keep_chords_near_the_sphere_and_vanish_at_high_zooms() {
        let cells = |z| Grid::of(&tile(z, 1 << z >> 1, 1 << z >> 1)).cells;
        assert_eq!([0, 2, 4, 6, 8, 10, 12, 16].map(cells), [128, 32, 16, 8, 4, 2, 1, 1]);
        // An old tile below a much larger scale needs more.
        assert_eq!(Grid::of(&RenderTile { overscaled_z: 8, ..tile(2, 1, 1) }).cells, 128);
    }

    #[cfg(feature = "gpu-prototype")]
    #[test]
    fn lines_are_not_cut_next_to_their_corners() {
        let cut = |a, b, grid| {
            let mut out = Vec::new();
            cut_line(a, b, grid, &mut out);
            out
        };
        let grid = Grid { cells: 2, ..Grid::default() };
        assert_eq!(
            cut([100., 50.], [8200., 50.], grid),
            [[4096., 50.]],
            "the edge of the tile is 8 units from the end"
        );
        assert_eq!(cut([100., 50.], [8700., 50.], grid), [[4096., 50.], [8192., 50.]]);
        assert_eq!(cut([4090., 50.], [4100., 50.], grid), [[0.; 2]; 0]);
        let whole = Grid { cells: 64, whole: true, ..Grid::default() };
        assert_eq!(cut([8150., 50.], [8200., 50.], whole), [[8192., 50.]], "the world ends there");
    }

    #[test]
    fn parts_of_a_triangle_cover_it_once_and_stay_in_their_cells() {
        let grid = Grid { cells: 8, ..Grid::default() };
        let mut buffers = Default::default();
        for triangle in [
            [[-300., 40.], [8000., 700.], [2100., 8400.]],
            [[0., 0.], [8192., 0.], [0., 8192.]],
            [[1024., 1024.], [1024., 3000.], [1500., 2048.]],
        ] {
            let mut sum = 0.;
            cut_triangle(triangle, grid, &mut buffers, |part| {
                sum += area(part);
                for axis in 0..2 {
                    let low = part.iter().map(|p| p[axis]).fold(f64::INFINITY, f64::min);
                    let high = part.iter().map(|p| p[axis]).fold(f64::NEG_INFINITY, f64::max);
                    assert_eq!((low / 1024.).floor(), ((high / 1024.).ceil() - 1.).max((low / 1024.).floor()));
                }
            });
            let whole = area(&triangle);
            assert!((sum - whole).abs() < whole.abs() * 1e-4, "{sum} instead of {whole}");
        }
    }

    #[test]
    fn neighbors_meet_at_the_same_points() {
        // Two triangles that share an edge in opposite directions, next to the edge as an outline has it.
        let (a, b) = ([-120.3, 77.7], [8011.1, 6543.2]);
        let grid = Grid { cells: 16, ..Grid::default() };
        let points = |triangle: [P; 3]| {
            let mut out = std::collections::BTreeSet::new();
            cut_triangle(triangle, grid, &mut Default::default(), |part| {
                out.extend(part.iter().map(|p| p.map(|v| (v * 64.).round() as i64)));
            });
            out
        };
        let (upper, lower) = (points([a, b, [8000., 0.]]), points([b, a, [0., 8000.]]));
        for ends in [[a, b], [b, a]] {
            let mut edge = Vec::new();
            cut_segment(ends[0], ends[1], grid.cell(), &mut edge);
            assert!(edge.len() > 25);
            for p in edge {
                let key = p.map(|v| (v * 64.).round() as i64);
                let near = |set: &std::collections::BTreeSet<[i64; 2]>| {
                    set.iter().any(|q| (0..2).all(|i| (q[i] - key[i]).abs() <= 1))
                };
                assert!(near(&upper) && near(&lower), "{p:?}");
            }
        }
    }

    /// The shader's formulas in 32 bits.
    fn project(n: &[f32; NUMBERS], p: [f32; 2]) -> [f32; 4] {
        let [dx, dy] = [(p[0] - 4096. + n[22]) * n[16], (4096. - p[1] - n[23]) * n[16]];
        let (s, c) = (dx / 2.).sin_cos();
        let h = (dy / 2.).sinh();
        let (up, side) = (2. * h * h, 2. * h * (1. + h * h).sqrt());
        let grow = up + n[17] * side;
        let cos = n[18] / (1. + grow);
        let at = [2. * s * c * cos, side * cos * n[18], -n[18] * grow / (1. + grow) - 2. * s * s * cos, 1.];
        std::array::from_fn(|r| (0..4).map(|i| n[r * 4 + i] * at[i]).sum())
    }

    #[test]
    fn single_precision_agrees_with_the_projection_of_the_cpu() {
        for (center, zoom, bearing) in [
            ([10., 20.], 0.5, 0.),
            ([179.9, -70.], 2.3, 35.),
            ([-60., 84.], 5., -120.),
            ([139.7, 35.6], 11.4, 20.),
            ([139.7, 35.6], 16., 70.),
        ] {
            let view = crate::View {
                center,
                zoom,
                bearing,
                width: 640,
                height: 480,
                pixel_ratio: 1.,
                margin: 0,
                tiled: false,
            };
            let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
            let camera = GlobeCamera::new(&view, &warp);
            let z = zoom as u8;
            let n = 2f64.powi(z.into());
            let at = [crate::tile::mercator_x(center[0]), crate::tile::mercator_y(center[1])].map(|v| v * n);
            let mut seen = 0;
            for (i, j) in (-1..=1).flat_map(|i| (-1..=1).map(move |j| (i, j))) {
                let (x, y) = (at[0].floor() as i64 + i, at[1].floor() as i64 + j);
                if !(0..n as i64).contains(&y) {
                    continue;
                }
                let tile = tile(z, x.rem_euclid(n as i64) as u32, y as u32);
                let numbers = camera.numbers(&tile, [0.; 2]);
                for p in [[0., 0.], [8192., 0.], [4096., 4096.], [1234., 7000.], [8192., 8192.]] {
                    let world = [
                        (f64::from(tile.canonical.x) + p[0] / EXTENT) / n,
                        (f64::from(tile.canonical.y) + p[1] / EXTENT) / n,
                    ];
                    let [cx, cy, cz, cw] = project(&numbers, p.map(|v| v as f32)).map(f64::from);
                    // `Warp` can take only one copy of a point.
                    let truth = [-1., 0., 1.]
                        .map(|w| warp.world_to_screen([world[0] + w, world[1]]))
                        .into_iter()
                        .find(|p| p[0].is_finite());
                    let Some(truth) = truth else {
                        assert!(cz < 1e-4, "{view:?} {p:?} is hidden, but not at {cz}");
                        continue;
                    };
                    seen += 1;
                    assert!(cz > -1e-4 && cz <= cw, "{view:?} {p:?} shows, but not at {cz}");
                    let screen = [(cx / cw + 1.) * 320., (1. - cy / cw) * 240.];
                    let error = (screen[0] - truth[0]).hypot(screen[1] - truth[1]);
                    // One part in a million of the distance, and a hundredth of a pixel in the view.
                    let far = (truth[0] - 320.).hypot(truth[1] - 240.);
                    assert!(error < 0.01 + far * 2e-6, "{view:?} {p:?}: {screen:?} instead of {truth:?}");
                }
            }
            assert!(seen > 3);
        }
    }

    /// A source without larger zooms, seen from so close that the middle of its tile is millions of pixels away.
    #[test]
    fn a_tile_much_larger_than_the_view_is_as_exact_near_its_center() {
        for (z, unit) in [(0u8, [4700., 3100.]), (0, [8189., 8191.]), (2, [3., 5000.]), (3, [8000., 17.])] {
            let n = 2f64.powi(z.into());
            let at = [3u32, 1].map(|v| v.min((1 << z) - 1));
            let [x, y] = [0, 1].map(|i| (f64::from(at[i]) + unit[i] / EXTENT) / n);
            for (zoom, pitch) in [(8.5, 0.), (14., 40.), (20., 80.)] {
                let center = [x * 360. - 180., mercator_lat(y)];
                let view = crate::View { center, zoom, width: 640, height: 480, ..crate::View::tile(0, 0, 0, 512) };
                let (warp, _) = crate::reproject::Warp::new_tilted_globe(&view, 1., pitch);
                let camera = GlobeCamera::new(&view, &warp);
                let tile = RenderTile { overscaled_z: zoom as u8, ..tile(z, at[0], at[1]) };
                let [cx, cy, _, cw] = project(&camera.numbers(&tile, [0.; 2]), unit.map(|v| v as f32));
                let off = [cx / cw * 320., cy / cw * 240.];
                assert!(off[0].hypot(off[1]) < 0.02, "{z} {unit:?} {zoom} {pitch}: {off:?}");
            }
        }
    }

    #[test]
    fn large_tiles_cover_all_of_the_ground_that_shows() {
        let mut shown = 0;
        for center in [[10., 20.], [-179.5, -70.], [60., 84.]] {
            for (zoom, pitch, globeness) in [0.5, 4.3, 11.5, 20.]
                .into_iter()
                .flat_map(|zoom| [1e-3, 20., 60., 85.].map(|pitch| (zoom, pitch)))
                .flat_map(|(zoom, pitch)| [0., 0.4, 1.].map(|globeness| (zoom, pitch, globeness)))
            {
                // The ends of a transition are in `has_ends`, and a globe from close up is flat.
                if globeness > 0. && zoom > 12. {
                    continue;
                }
                let bearing = 33.;
                let view =
                    crate::View { center, zoom, bearing, width: 640, height: 480, ..crate::View::tile(0, 0, 0, 512) };
                let (warp, _) = crate::reproject::Warp::new_tilted_globe(&view, globeness, pitch);
                let camera = GlobeCamera::new(&view, &warp);
                let tiles = camera.ground();
                let (first, [columns, rows]) = camera.sheet();
                assert!(globeness > 0. || rows <= 3, "{rows} rows look like a pole");
                assert!(globeness > 0. || columns < 100, "{columns} columns for {zoom} and {pitch}");
                let world = 512. * 2f64.powf(zoom);
                let middle = [crate::tile::mercator_x(center[0]), crate::tile::mercator_y(center[1])];
                for (angle, far) in (0..48).flat_map(|i| (-4..10).map(move |j| (f64::from(i) * TAU / 48., j))) {
                    let far = 100. * 2f64.powi(far) / world;
                    let p = [middle[0] + far * angle.cos(), middle[1] + far * angle.sin()];
                    let on_screen = warp.world_to_screen(p);
                    let shows = (0. ..640.).contains(&on_screen[0]) && (0. ..480.).contains(&on_screen[1]);
                    // A flat map ends below the horizon.
                    let ahead = far
                        * (angle.cos() * f64::to_radians(bearing).sin() - angle.sin() * f64::to_radians(bearing).cos());
                    let depth = 1. + ahead * world / camera.distance * camera.pitch[0];
                    if globeness == 0. && depth > camera.farthest() {
                        continue;
                    }
                    if !shows || !(0. ..1.).contains(&p[1]) || (globeness > 0. && far > 0.5) {
                        continue;
                    }
                    shown += 1;
                    let holds = |x: f64, y: f64, z: u8, [w, h]: [f64; 2]| {
                        let n = 2f64.powi(z.into());
                        let [px, py] = [p[0] * n - x, p[1] * n - y];
                        // A globe has each tile once.
                        let px = if globeness > 0. { px.rem_euclid(n) } else { px };
                        (0. ..=w).contains(&px) && (0. ..=h).contains(&py)
                    };
                    let corner = |t: &RenderTile| {
                        let n = 2f64.powi(t.canonical.z.into());
                        [f64::from(t.wrap) * n + f64::from(t.canonical.x), f64::from(t.canonical.y)]
                    };
                    let on_tile = tiles.iter().any(|t| {
                        let [x, y] = corner(t);
                        holds(x, y, t.canonical.z, [1.; 2])
                    });
                    assert!(on_tile, "{center:?} {zoom} {pitch} {globeness}: {p:?} at {on_screen:?}");
                    if globeness == 0. {
                        let [x, y] = corner(&first);
                        assert!(holds(x, y, first.canonical.z, [columns as f64, rows as f64]), "{p:?}");
                    }
                }
            }
        }
        assert!(shown > 2000, "{shown}");
    }

    #[test]
    fn a_roll_turns_raised_points_around_the_middle_of_the_view() {
        let view = crate::View {
            center: [139.7, 35.6],
            zoom: 5.,
            bearing: 20.,
            width: 640,
            height: 480,
            ..crate::View::tile(0, 0, 0, 512)
        };
        let camera = |roll| {
            let (warp, _) = crate::reproject::Warp::new_rolled_globe(&view, 1., 40., roll, [0.; 4]);
            GlobeCamera::new(&view, &warp)
        };
        let on_screen = |camera: &GlobeCamera, p, height| {
            let place =
                Place { numbers: camera.numbers(&tile(5, 28, 12), [0.; 2]), turn: [1., 0.], to_screen: [1.; 4] };
            let ([x, y, _, w, ..], _) = camera.raise(&place, p, height).unwrap();
            [x / w - 320., y / w - 240.]
        };
        for (p, height) in [([700., 5000.], 0.), ([4000., 300.], 1e5)] {
            let [x, y] = on_screen(&camera(0.), p, height);
            for roll in [30., -100., 180., 400.] {
                let (sin, cos) = f64::to_radians(roll).sin_cos();
                let [rx, ry] = on_screen(&camera(roll), p, height);
                let off = (rx - (x * cos + y * sin)).hypot(ry - (y * cos - x * sin));
                assert!(off < 0.01, "{roll}: {off}");
            }
        }
    }

    #[test]
    fn a_building_rises_away_from_the_center_of_the_globe() {
        let dot = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        for (center, zoom, bearing, pitch) in
            [([10., 20.], 1.2, 0., 0.), ([-60., 71.], 2.6, 40., 50.), ([139.7, 35.6], 5., -120., 30.)]
        {
            let view = crate::View {
                center,
                zoom,
                bearing,
                width: 640,
                height: 480,
                pixel_ratio: 1.,
                margin: 0,
                tiled: false,
            };
            let (warp, _) = crate::reproject::Warp::new_tilted_globe(&view, 1., pitch);
            let camera = GlobeCamera::new(&view, &warp);
            // The same with vectors from the center of the globe.
            let on_sphere = |[lng, lat]: [f64; 2]| {
                let ([sx, cx], [sy, cy]) = ([lng, lat].map(f64::to_radians).map(|v| [v.sin(), v.cos()])).into();
                [cy * cx, cy * sx, sy]
            };
            let mix = |a: f64, u: [f64; 3], b: f64, v: [f64; 3]| std::array::from_fn(|i| a * u[i] + b * v[i]);
            let up = on_sphere(center);
            let north = on_sphere([center[0], center[1] + 90.]);
            let east = on_sphere([center[0] + 90., 0.]);
            let (sin, cos) = f64::to_radians(bearing).sin_cos();
            let (right, ahead) = (mix(cos, east, -sin, north), mix(sin, east, cos, north));
            let (sin, cos) = f64::to_radians(pitch).sin_cos();
            let (forward, above) = (mix(sin, ahead, -cos, up), mix(cos, ahead, sin, up));
            let z = 4;
            let mut seen = [0; 2];
            for (x, y) in (0..16).flat_map(|x| (0..16).map(move |y| (x, y))) {
                let tile = tile(z, x, y);
                let place = Place { numbers: camera.numbers(&tile, [0.; 2]), turn: [1., 0.], to_screen: [1.; 4] };
                let distance = f64::from(place.numbers[34]);
                let eye: [f64; 3] = mix(1., up, -distance, forward);
                for (p, height) in [([700., 5000.], 0.), ([4000., 300.], 9e5), ([8000., 8100.], 3e6)] {
                    let at = [(f64::from(x) + p[0] / EXTENT) / 16., (f64::from(y) + p[1] / EXTENT) / 16.];
                    let ground = on_sphere([at[0] * 360. - 180., mercator_lat(at[1])]);
                    let from_eye: [f64; 3] = mix(1. + height / EARTH, ground, -1., eye);
                    let depth = dot(from_eye, forward);
                    let (raised, _) = camera.raise(&place, p, height).unwrap();
                    // Whether the line from the camera meets the sphere before the point.
                    let (a, b, c) = (dot(from_eye, from_eye), dot(from_eye, eye), dot(eye, eye) - 1.);
                    let root = (b * b - a * c).max(0.).sqrt();
                    let first = (-b - root) / a;
                    let hidden = root > 0. && first > 0. && first < 1. - 1e-5;
                    if (b * b - a * c).abs() < 1e-4 || (depth / distance - NEAR).abs() < 1e-4 {
                        continue;
                    }
                    let shows = depth / distance > NEAR && !hidden;
                    assert_eq!(place.shows(&raised), shows, "{view:?} {tile:?} {p:?}");
                    seen[usize::from(shows)] += 1;
                    if shows {
                        let screen =
                            [320. + dot(from_eye, right) / depth * 720., 240. - dot(from_eye, above) / depth * 720.];
                        let error = (raised[0] / raised[3] - screen[0]).hypot(raised[1] / raised[3] - screen[1]);
                        let far = (screen[0] - 320.).hypot(screen[1] - 240.);
                        assert!(error < 0.01 + far * 1e-4, "{view:?} {tile:?} {p:?} is {error} away from {screen:?}");
                    }
                }
            }
            assert!(seen[0] > 100 && seen[1] > 20, "{seen:?}");
        }
    }

    #[test]
    fn a_globe_shows_each_tile_once() {
        let view = crate::View {
            center: [170., 0.],
            zoom: 1.,
            bearing: 0.,
            width: 512,
            height: 512,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        let camera = GlobeCamera::new(&view, &warp);
        let mut tiles: Vec<_> = [-1, 0, 1].map(|wrap| RenderTile { wrap, ..tile(1, 0, 0) }).into();
        tiles.push(tile(1, 1, 0));
        camera.once(&mut tiles);
        assert_eq!(tiles, [RenderTile { wrap: 1, ..tile(1, 0, 0) }, tile(1, 1, 0)]);
        assert!(camera.center[1].abs() < MAX_LAT);
    }
}
