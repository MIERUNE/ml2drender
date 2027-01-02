//! Perspective in the rotated map plane shared by terrain, roofs, walls and their pick triangles.
use crate::projection::Tilt;
use crate::{
    Error,
    render::{EXTENT, TileScreenQuad},
    tile::{RenderTile, Transform, mercator_x, mercator_y},
};

type Point = [f64; 3];

/// Approach a projection cut or horizon from the visible endpoint. Use the
/// same direction on adjacent faces so their shared boundary stays closed.
pub(super) fn boundary<T>(
    mut inside: Point,
    mut outside: Point,
    mut last: T,
    mut project: impl FnMut(Point, f64) -> Option<T>,
) -> T {
    let (mut lo, mut hi) = (0., 1.);
    for _ in 0..20 {
        let mid = std::array::from_fn(|i| (inside[i] + outside[i]) * 0.5);
        let t = (lo + hi) * 0.5;
        if let Some(p) = project(mid, t) {
            (inside, lo, last) = (mid, t, p);
        } else {
            (outside, hi) = (mid, t);
        }
    }
    last
}
const CIRCUMFERENCE: f64 = 2. * std::f64::consts::PI * 6_371_008.8;

/// Row-major samples on a regular Mercator grid. Bounds denote the outermost
/// sample centers. The two triangles in each cell share its NW-SE diagonal.
pub(crate) struct HeightField {
    origin: [f64; 2],
    step: [f64; 2],
    pub(super) size: [usize; 2],
    /// The lowest and the highest sample.
    pub(super) range: [f64; 2],
    blocks: Vec<Block>,
    samples: Vec<f32>,
    /// Whether the first and the last row go on to a pole.
    caps: [bool; 2],
}

/// Inclusive sample bounds, before adding neighbors for normals.
#[derive(Clone, Copy)]
pub(crate) struct GridPatch {
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
}

impl GridPatch {
    pub(super) fn full([cols, rows]: [usize; 2]) -> Self {
        Self { left: 0, right: cols - 1, top: 0, bottom: rows - 1 }
    }

    /// Whether the samples of a new place could have changed. The rest inside the bounds is often the same.
    pub(super) fn tall(&self) -> bool {
        self.bottom - self.top >= 8
    }

    // A changed sample affects the slopes one step away on each axis.
    // Pack long runs into a single write to bound the number of GPU calls.
    pub(super) fn vertex_ranges(self, [w, h]: [usize; 2], mut emit: impl FnMut(std::ops::Range<usize>)) {
        let first = self.top.saturating_sub(1);
        let end = (self.bottom + 2).min(h);
        let left = self.left.saturating_sub(1);
        let right = (self.right + 2).min(w);
        if end - first > 8 || right - left >= w {
            emit(first * w..end * w);
            return;
        }
        for y in first..end {
            let row = y * w;
            if (self.top..=self.bottom).contains(&y) {
                emit(row + left..row + right);
            } else {
                emit(row + self.left..row + self.right + 1);
            }
        }
    }
}

// Each block occupies one contiguous run of indices. Include the shared
// border samples in both blocks so a ridge cannot disappear at a seam.
struct Block {
    start: [usize; 2],
    end: [usize; 2],
    heights: [f64; 2],
}

impl Block {
    fn count(&self) -> usize {
        (self.end[0] - self.start[0]) * (self.end[1] - self.start[1]) * 6
    }
}

/// Units of a tile per meter at its middle, whatever the view.
pub(crate) fn tile_meter(tile: &RenderTile) -> f64 {
    let count = (1u64 << tile.canonical.z) as f64;
    let y = (0.5 - (tile.canonical.y as f64 + 0.5) / count) * std::f64::consts::TAU;
    EXTENT * count * y.cosh() / CIRCUMFERENCE
}

impl HeightField {
    pub(super) fn new([w, s, e, n]: [f64; 4], size: [usize; 2], samples: Vec<f32>) -> Result<Self, Error> {
        if !(-180.0..=180.).contains(&w)
            || !(w..=180.).contains(&e)
            || w == e
            || !(-85.051129..=85.051129).contains(&s)
            || !(s..=85.051129).contains(&n)
            || n == s
            || !size.iter().all(|d| (2..=257).contains(d))
            || samples.len() != size[0] * size[1]
            || samples.iter().any(|z| !z.is_finite())
        {
            return Err(Error::Unsupported("invalid GPU elevation grid".into()));
        }
        let origin = [mercator_x(w), mercator_y(n)];
        let end = [mercator_x(e), mercator_y(s)];
        let step = std::array::from_fn(|i| (end[i] - origin[i]) / (size[i] - 1) as f64);
        if step.iter().any(|&d| d <= 0.) {
            return Err(Error::Unsupported("empty GPU elevation grid".into()));
        }
        Ok(Self::on([origin, step], size, samples))
    }

    /// A grid from its first sample and the distance of two, as parts of the world.
    pub(super) fn on([origin, step]: [[f64; 2]; 2], size: [usize; 2], samples: Vec<f32>) -> Self {
        let range = samples.iter().fold([f64::INFINITY, f64::NEG_INFINITY], |[lo, hi], &h| {
            let h = f64::from(h);
            [lo.min(h), hi.max(h)]
        });
        const SIDE: usize = 8;
        let [cols, rows] = size;
        let mut blocks = Vec::new();
        for y in (0..rows - 1).step_by(SIDE) {
            for x in (0..cols - 1).step_by(SIDE) {
                let end = [(x + SIDE).min(cols - 1), (y + SIDE).min(rows - 1)];
                let mut lo = f32::INFINITY;
                let mut hi = f32::NEG_INFINITY;
                for row in y..=end[1] {
                    for &h in &samples[row * cols + x..=row * cols + end[0]] {
                        lo = lo.min(h);
                        hi = hi.max(h);
                    }
                }
                blocks.push(Block { start: [x, y], end, heights: [lo.into(), hi.into()] });
            }
        }
        Self { origin, step, size, samples, range, blocks, caps: [false; 2] }
    }

    /// The same on a globe, where the ground goes on beyond the edges of the map in the north and south.
    pub(super) fn with_poles(self) -> Self {
        let last = self.point(0, self.size[1] - 1)[1];
        Self { caps: [self.origin[1] < 1e-9, last > 1. - 1e-9], ..self }
    }

    /// What says which cells there are.
    pub(super) fn shape(&self) -> ([usize; 2], [bool; 2]) {
        (self.size, self.caps)
    }

    /// The size of a cell as a part of the world.
    pub(super) fn cells(&self) -> [f64; 2] {
        self.step
    }

    pub(super) fn point(&self, x: usize, y: usize) -> [f64; 2] {
        [self.origin[0] + self.step[0] * x as f64, self.origin[1] + self.step[1] * y as f64]
    }

    /// The first and the last sample of each block on both axes, its heights and the number of its indices.
    pub(super) fn parts(&self) -> impl Iterator<Item = ([usize; 2], [usize; 2], [f64; 2], usize)> + '_ {
        self.blocks.iter().map(|b| (b.start, b.end, b.heights, b.count()))
    }

    pub(super) fn vertex_count(&self) -> usize {
        self.size[0] * self.size[1] + self.size[0] * self.caps.iter().filter(|cap| **cap).count()
    }

    pub(super) fn index_count(&self) -> usize {
        let caps = self.caps.iter().filter(|cap| **cap).count();
        (self.size[0] - 1) * ((self.size[1] - 1) * 6 + caps * 3)
    }

    pub(super) fn z(&self, x: usize, y: usize) -> f64 {
        self.samples[y * self.size[0] + x] as f64
    }

    /// Visit both triangles of each cell with one row of projected vertices.
    /// The distant grid leaves its central cells to the finer grid.
    pub(super) fn triangles<T: Copy>(
        &self,
        skip: Option<[usize; 4]>,
        point: impl Fn(usize, usize) -> T,
        mut emit: impl FnMut([T; 3]),
    ) {
        let [cols, rows] = self.size;
        let mut previous: Vec<_> = (0..cols).map(|x| point(x, 0)).collect();
        for y in 1..rows {
            let mut c = point(0, y);
            let mut a = std::mem::replace(&mut previous[0], c);
            for (x, above) in previous.iter_mut().enumerate().skip(1) {
                let d = point(x, y);
                let b = std::mem::replace(above, d);
                if !skip.is_some_and(|[l, t, r, b]| x > l && x <= r && y > t && y <= b) {
                    emit([a, b, d]);
                    emit([a, d, c]);
                }
                (a, c) = (b, d);
            }
        }
    }

    // One normal per sample, shared across cell diagonals and grid edges.
    // Use one-sided differences on the perimeter and meters on both axes.
    fn gradient(&self, x: usize, y: usize) -> [f64; 2] {
        let (l, r) = (x.saturating_sub(1), (x + 1).min(self.size[0] - 1));
        let (t, b) = (y.saturating_sub(1), (y + 1).min(self.size[1] - 1));
        [(self.z(r, y) - self.z(l, y)) / (r - l) as f64, (self.z(x, b) - self.z(x, t)) / (b - t) as f64]
    }

    pub(super) fn same_layout(&self, other: &Self) -> bool {
        self.size == other.size && self.origin == other.origin && self.step == other.step
    }

    // Grid positions are uniforms. Compare the samples only once, even
    // when several layers use them for building foundations.
    pub(super) fn changes(&self, previous: &Self) -> Option<GridPatch> {
        debug_assert_eq!(self.size, previous.size);
        let w = self.size[0];
        let mut differences = self
            .samples
            .iter()
            .zip(&previous.samples)
            .enumerate()
            .filter(|(_, (a, b))| a.to_bits() != b.to_bits())
            .map(|(i, _)| i);
        let first = differences.next()?;
        let last = differences.next_back().unwrap_or(first);
        let (top, bottom) = (first / w, last / w);
        // For a large change the upload covers whole rows. Avoid scanning
        // the interior of a new landscape just to tighten its x bounds.
        let (left, right) = if bottom - top >= 8 {
            (0, w - 1)
        } else {
            let (a, b) = (first % w, last % w);
            differences.fold((a.min(b), a.max(b)), |(l, r), i| (l.min(i % w), r.max(i % w)))
        };
        Some(GridPatch { left, right, top, bottom })
    }

    pub(super) fn vertices(&self, update: std::ops::Range<usize>) -> Vec<[u32; 4]> {
        let w = self.size[0];
        let mut rows = Vec::with_capacity(update.len());
        let (mut x, mut y) = (update.start % w, update.start / w);
        for i in update {
            let [u, v] = self.gradient(x, y).map(|d| (d as f32).to_bits());
            rows.push([u, v, self.samples[i].to_bits(), (x | (y << 16)) as u32]);
            x += 1;
            if x == w {
                x = 0;
                y += 1;
            }
        }
        rows
    }

    /// The poles, as high as the end of each column. They follow the samples.
    pub(super) fn poles(&self) -> Vec<[u32; 4]> {
        let [w, h] = self.size;
        let mut rows = Vec::new();
        for (_, (y, row)) in self.caps.iter().zip([(0, 0xffff), (h - 1, 0xfffe)]).filter(|(cap, _)| **cap) {
            rows.extend((0..w).map(|x| [0, 0, self.samples[y * w + x].to_bits(), (x | (row << 16)) as u32]));
        }
        rows
    }

    pub(super) fn indices(&self) -> Vec<u32> {
        let [w, h] = self.size.map(|n| n as u32);
        let mut indices = Vec::with_capacity(self.index_count());
        for block in &self.blocks {
            for y in block.start[1]..block.end[1] {
                for x in block.start[0]..block.end[0] {
                    let a = y as u32 * w + x as u32;
                    indices.extend([a, a + 1, a + w + 1, a, a + w + 1, a + w]);
                }
            }
        }
        let mut pole = w * h;
        for (_, edge) in self.caps.iter().zip([0, w * (h - 1)]).filter(|(cap, _)| **cap) {
            indices.extend((0..w - 1).flat_map(|x| [pole + x, edge + x, edge + x + 1]));
            pole += w;
        }
        indices
    }

    pub(super) fn light(&self, x: usize, y: usize, dx: f64, dy: f64) -> f64 {
        let [du, dv] = self.gradient(x, y);
        let (u, v) = (du / dx, dv / dy);
        // Fixed north-west light, scaled so level ground keeps its original color.
        0.55 + 0.45 * ((1. + 0.55 * u + 0.45 * v) / (1. + u * u + v * v).sqrt()).clamp(0., 1.2)
    }

    fn coordinate(&self, i: usize, xy: f64) -> f64 {
        ((xy - self.origin[i]) / self.step[i]).clamp(0., (self.size[i] - 1) as f64)
    }

    /// Whether a point of the world is above the grid.
    pub(super) fn covers(&self, xy: [f64; 2]) -> bool {
        (0..2).all(|i| {
            let cell = (xy[i] - self.origin[i]) / self.step[i];
            (-1e-6..=(self.size[i] - 1) as f64 + 1e-6).contains(&cell)
        })
    }

    pub(super) fn sample(&self, xy: [f64; 2]) -> f64 {
        let cell = |i: usize| {
            let v = self.coordinate(i, xy[i]);
            let k = (v as usize).min(self.size[i] - 2);
            (k, v - k as f64)
        };
        let ((i, u), (j, v)) = (cell(0), cell(1));
        let a = self.z(i, j);
        let d = self.z(i + 1, j + 1);
        if u >= v {
            a * (1. - u) + self.z(i + 1, j) * (u - v) + d * v
        } else {
            a * (1. - v) + self.z(i, j + 1) * (v - u) + d * u
        }
    }
}

/// Inverse of the camera rotation and perspective division. Also sent to
/// the fragment shader so that a point query samples the same map position.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Drape {
    pub(super) parameters: [f64; 4],
    /// Extra pixels of the ground picture on each side of the view.
    margin: [f64; 2],
    /// Explicit CRS pictures already include the perspective of the flat plane.
    pub(super) projected: bool,
    /// The same for a picture of the CPU, which has so many more pixels than the view on the left, at the top, on the
    /// right and at the bottom.
    more: [f64; 4],
}

impl Drape {
    /// For a picture of the flat map that is already tilted.
    #[cfg(feature = "cpu")]
    pub(super) fn of_tilted(self, more: [f64; 4]) -> Self {
        Self { margin: [0.; 2], projected: true, more, ..self }
    }

    /// `map_point` for the pixels of a row, whose place is a quotient of two sums that are linear in the inverse of the
    /// distance.
    #[cfg(feature = "cpu")]
    pub(super) fn row(self, center: [f64; 2], y: f64) -> super::software::Row {
        let [sin, cos, focal, _] = self.parameters;
        let v = (y - center[1]) / focal;
        let (below, scale) =
            if self.projected { ([sin * sin - v * sin * cos, cos * cos], focal * cos) } else { ([0., 1.], focal) };
        super::software::Row {
            middle: center[0],
            center: [0, 1].map(|i| center[i] + self.margin[i] + self.more[i]),
            below,
            above: [(v * cos - sin) * scale, sin * scale],
        }
    }

    /// The point of the picture that shows a place on the ground, which can be outside of it.
    pub(super) fn place(self, center: [f64; 2], screen: [f64; 2], depth: f64) -> [f64; 2] {
        let [sin, cos, focal, near] = self.parameters;
        let w = near / (1. - depth);
        let u = (screen[0] - center[0]) * (w / focal) + center[0];
        let v = (screen[1] - center[1]) * (w / focal) * cos + (focal - w) * sin + center[1];
        // A PROJJSON ground picture already includes the camera pitch. Match DRAPE in executor.ts.
        if self.projected {
            let plane = crate::query::Plane { center, focal, pitch: [sin, cos], roll: [0., 1.] };
            let [x, y] = plane.project([u, v]);
            [x + self.more[0], y + self.more[1]]
        } else {
            [u + self.margin[0], v + self.margin[1]]
        }
    }

    pub(crate) fn map_point(self, center: [f64; 2], screen: [f64; 2], depth: f64) -> Option<[f64; 2]> {
        let p = self.place(center, screen, depth);
        let size = |i: usize| (center[i] + self.margin[i]) * 2. + self.more[i] + self.more[i + 2];
        (0..2).all(|i| (0.0..size(i)).contains(&p[i])).then_some(p)
    }
}

pub(crate) struct Camera<'a> {
    t: &'a Transform,
    grid: Option<&'a HeightField>,
    /// A coarser grid for the distance, and the cells that it leaves to the other.
    far: Option<(&'a HeightField, [usize; 4])>,
    /// The middle of the view.
    center: [f64; 2],
    /// The middle of the picture of the ground, which has the same place in the world.
    middle: [f64; 2],
    pub(super) focus_z: f64,
    /// Output pixels per meter in the middle of the view.
    scale: f64,
    /// Meters around the world at the latitude of the middle of the view.
    span: f64,
    focal: f64,
    pitch: Tilt,
    pub(crate) tiled: bool,
}

/// Only identical grid layouts can exclude buildings by sample bounds.
pub(crate) struct GroundChange<'a> {
    pub(super) before: Camera<'a>,
    pub(super) patch: Option<GridPatch>,
}

impl GroundChange<'_> {
    pub(crate) fn moved(&self, tile: &RenderTile, bounds: [f32; 4], points: &[[f64; 2]], after: &Camera) -> bool {
        if let (Some(patch), Some(grid)) = (self.patch, self.before.grid) {
            // Each vertex samples the cell containing it. Project the outward-
            // rounded bounds with the same arithmetic and edge clamp as sample().
            let count = (1u64 << tile.canonical.z) as f64;
            let corner = [tile.canonical.x as f64 + tile.wrap as f64 * count, tile.canonical.y as f64];
            let at = |i: usize, v: f32| grid.coordinate(i, (corner[i] + f64::from(v) / EXTENT) / count);
            let [l, t, r, b] = bounds;
            if at(0, l) > (patch.right + 1) as f64
                || at(0, r) + 1. < patch.left as f64
                || at(1, t) > (patch.bottom + 1) as f64
                || at(1, b) + 1. < patch.top as f64
            {
                return false;
            }
        }
        self.before.foundation(points, tile) != after.foundation(points, tile)
    }
}

impl<'a> Camera<'a> {
    /// The distance of the near plane, in focal lengths.
    #[cfg(any(feature = "cpu", test))]
    pub(super) const NEAR: f64 = 0.01;

    pub(super) fn new(t: &'a Transform, pitch: f64, grid: Option<&'a HeightField>, tiled: bool) -> Self {
        let (sin, cos) = pitch.to_radians().sin_cos();
        let (focus, scale) = if let Some(warp) = t.warp().filter(|_| !tiled) {
            // A CRS may have no inverse at the center. No surface is valid then.
            warp.surface_focus(CIRCUMFERENCE).unwrap_or(([0.; 2], 0.))
        } else {
            let focus = t.center.map(|v| v / t.world_size);
            let scale =
                t.world_size * t.pixel_ratio * ((0.5 - focus[1]) * std::f64::consts::TAU).cosh() / CIRCUMFERENCE;
            (focus, scale)
        };
        let focus_z = grid.map_or(0., |g| g.sample(focus));
        Self {
            t,
            grid,
            far: None,
            center: [0, 1].map(|i| t.pixel_size()[i] as f64 * 0.5 - t.ground_margin()[i]),
            middle: t.pixel_size().map(|d| d as f64 * 0.5),
            focus_z,
            scale,
            span: CIRCUMFERENCE / ((0.5 - focus[1]) * std::f64::consts::TAU).cosh(),
            focal: 1.5 * t.viewport_size[1] * t.pixel_ratio,
            pitch: Tilt { sin, cos },
            tiled,
        }
    }

    pub(super) fn with_far(self, far: Option<(&'a HeightField, [usize; 4])>) -> Self {
        Self { far, ..self }
    }

    /// Only Mercator viewports can apply a single affine tile transform on the GPU. In a projected CRS, a tile can
    /// still have its own: see `TileMesh::pixels`.
    pub(crate) fn screen_space(&self) -> bool {
        self.tiled || self.t.is_projected()
    }

    pub(super) fn ground_steps(&self, a: Point, b: Point) -> usize {
        let Some(g) = self.grid else { return 1 };
        let cells = |i: usize| (b[i] - a[i]).abs() / (self.t.world_size * g.step[i]);
        ((cells(0).max(cells(1)) * 2.).ceil() as usize).clamp(1, 512)
    }

    /// World CSS pixels and absolute meters -> eye x, y and forward distance,
    /// all in device pixels. Leave perspective division until after clipping.
    pub(super) fn eye(&self, [x, y, h]: Point) -> Option<Point> {
        let [u, v, z] = if let Some(warp) = self.t.warp().filter(|_| !self.tiled) {
            if self.scale == 0. {
                return None;
            }
            let world = [x / self.t.world_size, y / self.t.world_size];
            if !warp.is_globe() && !warp.within_branch(world[0]) {
                return None;
            }
            let [u, v, z] = warp.surface_point(world, h * self.scale)?;
            [u, v, z - self.focus_z * self.scale]
        } else {
            let [u, v] = self.t.world_to_screen([x, y]);
            [u, v, (h - self.focus_z) * self.scale]
        };
        let dy = v - self.middle[1];
        let [down, w] = self.pitch.turn(dy, z, self.focal);
        let point = [u - self.middle[0], down, w];
        point.iter().all(|v| v.is_finite()).then_some(point)
    }

    pub(super) fn altitude_at(&self, [x, y, height]: Point, relative: bool) -> f64 {
        if relative {
            height + self.grid.map_or(0., |g| self.sample(g, [x / self.t.world_size, y / self.t.world_size]))
        } else {
            height
        }
    }

    /// Clip before perspective division, including when one end is behind the camera.
    pub(super) fn line_segment(&self, ends: [Point; 2], relative: bool) -> Option<[Point; 2]> {
        let project = |p: Point| self.eye([p[0], p[1], self.altitude_at(p, relative)]);
        let mut camera = match ends.map(project) {
            [Some(a), Some(b)] => [a, b],
            [None, None] => return None,
            pair if self.t.is_projected() => {
                // Approach the projection cut from the visible end, preserving the altitude.
                let inside = usize::from(pair[0].is_none());
                let mut clipped = [pair[inside]?; 2];
                clipped[1 - inside] = boundary(ends[inside], ends[1 - inside], clipped[inside], |m, _| project(m));
                clipped
            }
            _ => return None,
        };
        let near = self.focal * 0.01;
        if camera.iter().all(|p| p[2] < near) {
            return None;
        }
        for i in 0..2 {
            let a = camera[i];
            if a[2] < near {
                let b = camera[1 - i];
                let t = (near - a[2]) / (b[2] - a[2]);
                camera[i] = [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]), near];
            }
        }
        Some(camera.map(|[x, y, w]| {
            let scale = self.focal / w;
            // Bias prevents a line at ground level disappearing into its own terrain.
            [self.center[0] + x * scale, self.center[1] + y * scale, (1. - 0.01 * scale - 2e-7).max(0.)]
        }))
    }

    fn sample(&self, near: &HeightField, xy: [f64; 2]) -> f64 {
        self.far.map(|(far, _)| far).filter(|far| !near.covers(xy) && far.covers(xy)).unwrap_or(near).sample(xy)
    }

    /// The corners of the ground that the view shows, in pixels from the center, if it is level and `z` pixels
    /// above the center.
    pub(super) fn shown(&self, z: f64) -> [[f64; 2]; 4] {
        let [x, y] = self.center;
        let tan = self.pitch.sin / self.pitch.cos;
        // The map ends somewhat below the horizon. In a steep view that is not at the top of the screen.
        let end = self.farthest();
        [[-x, -y], [x, -y], [x, y], [-x, y]].map(|[u, v]| {
            let v = if 1. + v * tan / self.focal < end { (end - 1.) * self.focal / tan } else { v };
            let w = (self.focal - z / self.pitch.cos) / (1. + v * tan / self.focal);
            [u * w / self.focal, (v * w / self.focal + z * self.pitch.sin) / self.pitch.cos]
        })
    }

    /// Where the map ends, as in `Warp` without terrain. This is zero at the horizon and the cosine of the pitch in the
    /// center of the view.
    fn end(&self) -> f64 {
        if self.scale == 0. {
            return 0.;
        }
        crate::projection::map_end([self.pitch.sin, self.pitch.cos], self.altitude() / self.scale)
    }

    /// The distance of the center divided by that of the end of the map.
    pub(super) fn farthest(&self) -> f64 {
        self.end() / self.pitch.cos
    }

    /// The distance of the center divided by that of level ground in a row of the output. Zero beyond the end of the map.
    #[cfg(feature = "cpu")]
    pub(super) fn level_rows(&self) -> impl Fn(usize) -> f64 + use<> {
        let ([_, middle], tan, end) = (self.center, self.pitch.sin / self.pitch.cos, self.farthest());
        let focal = self.focal;
        move |y| Some(1. + (y as f64 + 0.5 - middle) * tan / focal).filter(|near| *near > end).unwrap_or(0.)
    }

    /// How far above the center a height in meters is.
    pub(super) fn elevation(&self, h: f64) -> f64 {
        (h - self.focus_z) * self.scale
    }

    /// How far above the center the camera is.
    pub(super) fn altitude(&self) -> f64 {
        self.focal * self.pitch.cos
    }

    /// The lowest and the highest ground below points of a tile.
    pub(crate) fn foundation(&self, points: &[[f64; 2]], tile: &RenderTile) -> (f64, f64) {
        let Some(grid) = self.grid else { return (0., 0.) };
        let count = (1u64 << tile.canonical.z) as f64;
        let corner = [tile.canonical.x as f64 + tile.wrap as f64 * count, tile.canonical.y as f64];
        points
            .iter()
            .map(|&p| self.sample(grid, std::array::from_fn(|i| (corner[i] + p[i] / EXTENT) / count)))
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), z| (lo.min(z), hi.max(z)))
    }

    pub(crate) fn triangle(&self, points: [Point; 3], emit: impl FnMut([f32; 3], f64)) {
        self.clip_triangle(points.map(|p| (p, p[2])), emit);
    }

    // Clip before dividing by w. Interpolate the wall elevation or ground
    // lighting at every new vertex on the near plane.
    pub(crate) fn clip_triangle(&self, points: [(Point, f64); 3], emit: impl FnMut([f32; 3], f64)) {
        self.clip_surface(points.map(|(p, value)| (p, value, self.eye(p))), emit);
    }

    // Retain the original coordinates until projection-domain clipping is
    // complete. The near plane is a separate cut in eye space.
    fn clip_surface(&self, tri: [(Point, f64, Option<Point>); 3], mut emit: impl FnMut([f32; 3], f64)) {
        let tri = tri.map(|(p, value, eye)| (p, value, eye.map(|[x, y, w]| [x, y, if self.tiled { p[2] } else { w }])));
        self.clip_domain(tri, |tri| emit_clipped(tri, self.center, self.focal, self.tiled, &mut emit));
    }

    /// The part of a triangle for which the projection has a place, in eye space with the value.
    fn clip_domain(&self, tri: [(Point, f64, Option<Point>); 3], mut emit: impl FnMut([[f64; 4]; 3])) {
        let projected = tri.map(|(_, value, eye)| eye.map(|[x, y, w]| [x, y, w, value]));
        if let [Some(a), Some(b), Some(c)] = projected {
            return emit([a, b, c]);
        }
        if !self.t.is_projected() || self.tiled || projected.iter().all(Option::is_none) {
            return;
        }
        let mut poly = [[0.; 4]; 4];
        let mut count = 0;
        for i in 0..3 {
            let j = (i + 1) % 3;
            if let Some(v) = projected[i] {
                poly[count] = v;
                count += 1;
            }
            let (a, b, first) = match (projected[i], projected[j]) {
                (Some(v), None) => (i, j, v),
                (None, Some(v)) => (j, i, v),
                _ => continue,
            };
            poly[count] = boundary(tri[a].0, tri[b].0, first, |p, t| {
                let [x, y, w] = self.eye(p)?;
                Some([x, y, w, tri[a].1 + (tri[b].1 - tri[a].1) * t])
            });
            count += 1;
        }
        for i in 2..count {
            emit([poly[0], poly[i - 1], poly[i]]);
        }
    }

    /// How the view shows buildings, whose vertices are units of a tile and meters above sea level. No
    /// vertex depends on the camera, so that it can move without rewriting the surface buffers.
    pub(crate) fn tilt(&self, tile: &RenderTile, translate: [f64; 2]) -> TileCamera {
        let size = self.t.world_size / (1u64 << tile.canonical.z) as f64;
        let [x, y] = self.t.world_to_screen([
            tile.canonical.x as f64 * size + tile.wrap as f64 * self.t.world_size + translate[0],
            tile.canonical.y as f64 * size + translate[1],
        ]);
        let (s, c) = self.t.bearing_rad.sin_cos();
        let unit = size / EXTENT * self.t.pixel_ratio;
        TileCamera {
            center: self.center,
            rotation: [c * unit, s * unit, x - self.middle[0], y - self.middle[1]],
            focus: self.focus_z as f32,
            scale: self.scale as f32,
            meter: self.scale / unit,
            drape: self.drape(),
            bend: None,
        }
    }

    /// The same for a tile of a projected CRS whose place in pixels is a polynomial.
    pub(crate) fn bent(&self, tile: &RenderTile, quad: &TileScreenQuad) -> TileCamera {
        TileCamera { bend: Some(quad.terms(self.middle)), ..self.tilt(tile, [0.; 2]) }
    }

    /// Output pixels per meter in the middle of the view.
    pub(super) fn meter(&self) -> f64 {
        self.scale
    }

    /// The middle of the view and that of the picture of the ground.
    pub(super) fn middles(&self) -> [[f64; 2]; 2] {
        [self.center, self.middle]
    }

    pub(super) fn drape(&self) -> Drape {
        Drape {
            parameters: [self.pitch.sin, self.pitch.cos, self.focal, self.focal * 0.01],
            margin: self.t.ground_margin(),
            projected: self.t.warp().is_some_and(|w| !w.is_globe()),
            more: [0.; 4],
        }
    }

    // Keep the origin relative to the view in f64 until the last step.
    // Prefer CPU clipping if huge off-screen distances would lose subpixel detail.
    pub(super) fn grid_view(&self) -> Option<GridView> {
        self.view_of(self.grid?, None)
    }

    /// The same for the coarser grid.
    pub(super) fn far_view(&self) -> Option<GridView> {
        let (far, skip) = self.far?;
        self.view_of(far, Some(skip))
    }

    fn view_of(&self, g: &HeightField, skip: Option<[usize; 4]>) -> Option<GridView> {
        // A regular Mercator grid no longer has constant screen-space steps.
        if self.t.is_projected() {
            return None;
        }
        let [u, v] = self.t.world_to_screen(g.origin.map(|p| p * self.t.world_size));
        let origin = [u - self.middle[0], v - self.middle[1]];
        let [dx, dy] = g.step.map(|p| p * self.t.world_size * self.t.pixel_ratio);
        let (s, c) = self.t.bearing_rad.sin_cos();
        const LIMIT: f64 = 65536.;
        if origin.iter().any(|v| v.abs() > LIMIT)
            || dx * g.size[0] as f64 > LIMIT
            || dy * g.size[1] as f64 > LIMIT
            || g.range[1].max(-g.range[0]) * self.scale > LIMIT
            || dx.min(dy) < 1e-6
        {
            return None;
        }
        Some(GridView {
            camera: self.drape(),
            center: self.center,
            origin,
            x: [c * dx, s * dx],
            y: [-s * dy, c * dy],
            focus: self.focus_z,
            scale: self.scale,
            skip,
        })
    }

    pub(super) fn ground_mesh(&self, need_plane: bool) -> Vec<[u32; 4]> {
        let mut rows = Vec::new();
        self.ground_vertices(need_plane, |vertex| rows.push(vertex));
        rows
    }

    pub(super) fn ground_vertices(&self, need_plane: bool, mut emit: impl FnMut([u32; 4])) {
        let Some(g) = self.grid else {
            if need_plane {
                // With pitch alone, put the map on a transparent plane at sea level.
                let corners = [[0., 0.], [2., 0.], [0., 2.], [2., 2.]].map(|[x, y]| {
                    let [u, v] = self.t.screen_to_world([x * self.middle[0], y * self.middle[1]]);
                    [u, v, 0.]
                });
                for tri in [[0, 1, 3], [0, 3, 2]] {
                    self.triangle(tri.map(|i| corners[i]), |[x, y, z], _| {
                        emit([x.to_bits(), y.to_bits(), z.to_bits(), 0])
                    });
                }
            }
            return;
        };
        if self.scale == 0. {
            return;
        }
        self.ground_triangles(g, |tri| {
            self.clip_surface(tri, |[x, y, z], light| {
                emit([x.to_bits(), y.to_bits(), z.to_bits(), (light as f32).to_bits()]);
            });
        });
    }

    /// Those of the grids, each corner with its light and its place in eye space.
    fn ground_triangles(&self, g: &HeightField, mut emit: impl FnMut([(Point, f64, Option<Point>); 3])) {
        let grids = std::iter::once((g, None)).chain(self.far.map(|(g, skip)| (g, Some(skip))));
        for (g, skip) in grids {
            let [dx, dy] = g.step.map(|step| step * self.span);
            let point = |x, y| {
                let pos = [
                    (g.origin[0] + g.step[0] * x as f64) * self.t.world_size,
                    (g.origin[1] + g.step[1] * y as f64) * self.t.world_size,
                    g.z(x, y),
                ];
                // Project each grid node once, even when six triangles share it.
                (pos, g.light(x, y, dx, dy), self.eye(pos))
            };
            g.triangles(skip, point, &mut emit);
        }
    }

    /// By how many pixels the picture of the level map, as the camera shows it, has to be larger than the view on the
    /// left, at the top, on the right and at the bottom for all the ground that shows.
    pub(super) fn more(&self) -> [f64; 4] {
        let Some(g) = self.grid.filter(|_| self.scale != 0.) else { return [0.; 4] };
        let mut beyond = super::terrain::Beyond::new(self.center, self.focal);
        self.ground_triangles(g, |tri| {
            self.clip_domain(tri.map(|(p, _, eye)| (p, p[2], eye)), |tri| {
                beyond.add(tri.map(|[x, y, w, height]| {
                    let up = (height - self.focus_z) * self.scale;
                    [x, y, w, x, y + up * self.pitch.sin, w + up * self.pitch.cos]
                }));
            });
        });
        beyond.more()
    }
}

/// The same local Mercator frame is used by the vertex shader and the
/// displayed frame's query index. No reference to a mutable renderer.
#[derive(Clone, Copy)]
pub(crate) struct GridView {
    camera: Drape,
    center: [f64; 2],
    origin: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
    focus: f64,
    scale: f64,
    /// The cells that another grid shows: the first and the end of the columns and rows.
    skip: Option<[usize; 4]>,
}

impl GridView {
    pub(super) fn uniforms(self) -> serde_json::Value {
        serde_json::json!({"camera":self.camera.parameters, "focus":self.focus, "scale":self.scale,
            "origin":self.origin,"x":self.x,"y":self.y})
    }

    /// How to find the cell of a point in pixels from the middle of the picture of the ground: the first sample, the
    /// number of samples, and what a pixel is along each axis.
    pub(super) fn inverse(&self, grid: &HeightField) -> [f64; 8] {
        let along = |[x, y]: [f64; 2]| [x, y].map(|v| v / (x * x + y * y));
        let ([a, b], [c, d]) = (along(self.x), along(self.y));
        let [columns, rows] = grid.size.map(|n| n as f64);
        [self.origin[0], self.origin[1], columns, rows, a, b, c, d]
    }

    // The five clip distances are affine before perspective division.
    // Cull only when all eight corners of a block lie outside the same plane.
    fn visible(self, block: &Block) -> bool {
        if self
            .skip
            .is_some_and(|[x0, y0, x1, y1]| (x0..x1).contains(&block.start[0]) && (y0..y1).contains(&block.start[1]))
        {
            return false;
        }
        let [sin, cos, focal, near] = self.camera.parameters;
        let [cx, cy] = self.center.map(|p| p + 1.);
        let mut outside = 31u8;
        for i in [block.start[0], block.end[0]] {
            for j in [block.start[1], block.end[1]] {
                let [x, y] = [0, 1].map(|k| self.origin[k] + i as f64 * self.x[k] + j as f64 * self.y[k]);
                for h in block.heights {
                    let z = (h - self.focus) * self.scale;
                    let w = focal - y * sin - z * cos;
                    let v = y * cos - z * sin;
                    let mut mask = u8::from(w < near - 1.);
                    mask |= u8::from(x * focal < -cx * w) << 1;
                    mask |= u8::from(x * focal > cx * w) << 2;
                    mask |= u8::from(v * focal < -cy * w) << 3;
                    mask |= u8::from(v * focal > cy * w) << 4;
                    outside &= mask;
                    if outside == 0 {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(super) fn pieces(self, grid: &HeightField) -> Vec<[usize; 2]> {
        let mut runs: Vec<[usize; 2]> = Vec::new();
        let mut first = 0;
        for block in &grid.blocks {
            let count = block.count();
            if self.visible(block) {
                match runs.last_mut() {
                    Some([start, len]) if *start + *len == first => *len += count,
                    _ => runs.push([first, count]),
                }
            }
            first += count;
        }
        runs
    }

    // Parameterize the pick ray by eye distance / focal length. In grid
    // coordinates all three components are affine in this parameter. Clip
    // against row strips so only cells under the ray need triangle tests.
    pub(crate) fn depth(self, g: &HeightField, screen: [f64; 2]) -> Option<f64> {
        let [_, _, focal, near] = self.camera.parameters;
        self.meets(g, screen, f64::INFINITY).map(|first| 1. - near / (focal * first))
    }

    /// The distance, in focal lengths, at which the ray through a pixel meets the ground first, if it is below `upto`.
    pub(super) fn meets(self, g: &HeightField, screen: [f64; 2], upto: f64) -> Option<f64> {
        let [sin, cos, focal, near] = self.camera.parameters;
        let [u, v] = [screen[0] - self.center[0], screen[1] - self.center[1]];
        let component = |[x, y]: [f64; 2]| {
            let norm = x * x + y * y;
            [
                (-self.origin[0] * x + (focal * sin - self.origin[1]) * y) / norm,
                (u * x + (v * cos - focal * sin) * y) / norm,
            ]
        };
        let ([x, dx], [y, dy]) = (component(self.x), component(self.y));
        let z = self.focus + focal * cos / self.scale;
        let dz = -(focal * cos + v * sin) / self.scale;
        let [cols, rows] = g.size.map(|n| n - 1);
        // The ray goes down, and is above all of the ground at first.
        let least = if dz < 0. { ((z - g.range[1]) / -dz).max(0.) * (1. - 1e-9) } else { 0. };
        let ends = [y + dy * least, if dy == 0. { y } else { y + dy * upto }];
        let row = |v: f64| v.clamp(0., rows as f64) as usize;
        let (top, bottom) = (row(ends[0].min(ends[1]) - 1e-6), (row(ends[0].max(ends[1]) + 1e-6) + 1).min(rows));
        let mut first = upto;
        for j in top..bottom {
            let (lo, hi) = if dy.abs() < 1e-12 {
                if !(j as f64..=(j + 1) as f64).contains(&y) {
                    continue;
                }
                (near / focal, first)
            } else {
                let a = (j as f64 - y) / dy;
                let b = (j as f64 + 1. - y) / dy;
                (a.min(b).max(near / focal), a.max(b).min(first))
            };
            if lo > hi {
                continue;
            }
            let l = x + dx * lo;
            let r = if dx == 0. { x } else { x + dx * hi };
            if l.max(r) < 0. || l.min(r) > cols as f64 {
                continue;
            }
            for i in (l.min(r) as usize).min(cols - 1)..=(l.max(r) as usize).min(cols - 1) {
                if self.skip.is_some_and(|[x0, y0, x1, y1]| (x0..x1).contains(&i) && (y0..y1).contains(&j)) {
                    continue;
                }
                let (a, b, c, d) = (g.z(i, j), g.z(i + 1, j), g.z(i, j + 1), g.z(i + 1, j + 1));
                // Both planes pass through NW. Keep the intersection on
                // the correct side of the NW-SE diagonal and inside the cell.
                for (sx, sy, upper) in [(b - a, d - b, true), (d - c, c - a, false)] {
                    let t = (a - z + sx * (x - i as f64) + sy * (y - j as f64)) / (dz - sx * dx - sy * dy);
                    if !(near / focal..first).contains(&t) {
                        continue;
                    }
                    let p = x + t * dx - i as f64;
                    let q = y + t * dy - j as f64;
                    const EPS: f64 = 1e-8;
                    if (-EPS..=1. + EPS).contains(&p)
                        && (-EPS..=1. + EPS).contains(&q)
                        && if upper { p + EPS >= q } else { q + EPS >= p }
                    {
                        first = t;
                    }
                }
            }
        }
        (first < upto).then_some(first)
    }
}

#[test]
fn grid_vertex_ranges_cover_every_changed_height_and_slope() {
    for size in [[2, 2], [3, 7], [11, 13], [17, 4]] {
        let n = size[0] * size[1];
        let grid = |samples| HeightField::new([-1., -1., 1., 1.], size, samples).unwrap();
        let original = grid(vec![0.; n]);
        assert!(original.changes(&original).is_none());
        for i in 0..n {
            // Singletons, close changes, wide spans and signed zero.
            for j in [i, (i + size[0] + 1) % n, n - 1 - i] {
                let mut samples = vec![0.; n];
                samples[i] = 1.;
                samples[j] = if i == j { 2. } else { -0. };
                let edited = grid(samples);
                let patch = edited.changes(&original).unwrap();
                let mut actual = original.vertices(0..n);
                let mut writes = 0;
                patch.vertex_ranges(size, |range| {
                    writes += 1;
                    actual[range.clone()].copy_from_slice(&edited.vertices(range));
                });
                assert!((1..=8).contains(&writes));
                assert_eq!(actual, edited.vertices(0..n));
            }
        }
    }
}

#[test]
fn sampling_follows_the_rendered_diagonal() {
    let g = HeightField::new([-1., -1., 1., 1.], [2, 2], vec![0., 40., 80., 0.]).unwrap();
    let at = |u: f64, v: f64| g.sample([g.origin[0] + u * g.step[0], g.origin[1] + v * g.step[1]]);
    assert!(at(0.5, 0.5).abs() < 1e-8);
    assert!((at(0.75, 0.25) - 20.).abs() < 1e-8);
    assert!((at(0.25, 0.75) - 40.).abs() < 1e-8);
}

#[test]
fn ground_lighting_uses_metric_slopes_even_at_grid_edges() {
    let mut g = HeightField::new([-1., -1., 1., 1.], [3, 3], vec![0.; 9]).unwrap();
    assert_eq!(g.light(1, 1, 2., 4.), 1.);
    // Both slopes are one even though the grid spacing differs by axis.
    g.samples = vec![0., 2., 4., 4., 6., 8., 8., 10., 12.];
    for y in 0..3 {
        for x in 0..3 {
            let expected = 0.55 + 0.45 * 2. / 3_f64.sqrt();
            assert!((g.light(x, y, 2., 4.) - expected).abs() < 1e-12);
        }
    }
    g.samples = vec![0., 2., 0., 0., 2., 0., 0., 2., 0.];
    assert_eq!(g.light(1, 1, 2., 4.), 1.);
    assert!(g.light(2, 1, 2., 4.) < 1.);
}

#[test]
fn grid_ray_agrees_with_projected_triangles() {
    use crate::query::FeatureIndex;

    let mut checks = 0;
    // Include a peak beyond the near plane and slopes with multiple intersections.
    let grid = HeightField::new(
        [-0.07, -0.05, 0.07, 0.05],
        [11, 7],
        (0..77).map(|i| if i == 59 { 35000. } else { ((i * 71) % 17) as f32 * 550. - 500. }).collect(),
    )
    .unwrap();
    for (bearing, pitch) in [(0., 0.), (0., 60.), (90., 45.), (-33., 32.), (178., 60.)] {
        let transform = Transform::new([0., 0.], 12., bearing, 512., 384., 1.5);
        let camera = Camera::new(&transform, pitch, Some(&grid), false);
        let view = camera.grid_view().unwrap();
        let mut index = FeatureIndex::default();
        index.terrain(&camera.ground_mesh(true), None);
        for x in (0..768).step_by(11) {
            for y in (0..576).step_by(13) {
                let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
                let old = index.terrain_depth([x, y, x, y]);
                let new = view.depth(&grid, [x, y]);
                assert_eq!(old.is_some(), new.is_some(), "{bearing} {pitch} {x} {y}");
                if let Some(z) = old {
                    checks += 1;
                    assert!((new.unwrap() - z).abs() < 1e-6, "{bearing} {pitch} {x} {y}");
                }
            }
        }
    }
    assert!(checks > 1000);
    let zoomed = Transform::new([0., 0.], 23., 0., 512., 384., 1.);
    assert!(Camera::new(&zoomed, 45., Some(&grid), false).grid_view().is_none());
}

// A query keeps the presented camera, including the subpixel pan offset,
// even when a later frame reuses the same north-up vertex buffer.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct TileCamera {
    center: [f64; 2],
    /// From units of the tile to device pixels from the middle of the screen: the turn times the size of
    /// a unit, and the shift.
    pub(super) rotation: [f64; 4],
    /// The elevation of the view's center, and device pixels per meter.
    pub(super) focus: f32,
    pub(super) scale: f32,
    /// Units of the tile per meter.
    pub(super) meter: f64,
    drape: Drape,
    /// Instead of `rotation` in a projected CRS: `TileScreenQuad::terms` from the middle of the screen.
    pub(super) bend: Option<[[f64; 2]; 6]>,
}

impl TileCamera {
    pub(super) fn transform(&self, [x, y, z]: Point) -> Point {
        let z = f64::from((z as f32 - self.focus) * self.scale);
        let [sin, cos, focal, _] = self.drape.parameters;
        // The same as `surfacePosition` in terrain-shaders.ts.
        let [u, v] = if let Some([c0, cu, cv, cuu, cvv, cuv]) = self.bend {
            let [a, b] = [x, y].map(|v| v / (EXTENT * 0.5) - 1.);
            [0, 1].map(|i| c0[i] + a * (cu[i] + a * cuu[i] + b * cuv[i]) + b * (cv[i] + b * cvv[i]))
        } else {
            let [c, s, dx, dy] = self.rotation;
            [x * c - y * s + dx, x * s + y * c + dy]
        };
        let [down, w] = Tilt { sin, cos }.turn(v, z, focal);
        [u, down, w]
    }

    /// How far a box can reach beyond its corners, as its sides bend, in pixels of the ground.
    fn bulge(&self, [lo, hi]: [[f32; 3]; 2]) -> f64 {
        let Some([.., cuu, cvv, _]) = self.bend else { return 0. };
        let [a, b] = [0, 1].map(|i| f64::from(hi[i] - lo[i]) / EXTENT);
        a * a * cuu[0].hypot(cuu[1]) + b * b * cvv[0].hypot(cvv[1])
    }

    // With positive w, the extrema of the projected box are at its corners.
    // If it intersects the near plane, leave rejection to triangle clipping.
    pub(crate) fn bounds(&self, [lo, hi]: [[f32; 3]; 2]) -> [f64; 4] {
        let [cx, cy] = self.center;
        let [sin, _, focal, near] = self.drape.parameters;
        // Looking straight down with north up, x and y each increase along
        // their own axis. Only the two endpoint elevations change the scale.
        if sin == 0. && self.bend.is_none() && self.rotation[1] == 0. && self.rotation[0] > 0. {
            let [x0, y0, far] = self.transform(lo.map(f64::from));
            let [x1, y1, close] = self.transform(hi.map(f64::from));
            if close <= near {
                return [0., 0., 2. * cx, 2. * cy];
            }
            let (a, b) = (focal / far, focal / close);
            return [
                cx + (x0 * a).min(x0 * b),
                cy + (y0 * a).min(y0 * b),
                cx + (x1 * a).max(x1 * b),
                cy + (y1 * a).max(y1 * b),
            ]
            .map(|v| f64::from(v as f32));
        }
        self.corner_bounds([lo, hi])
    }

    fn corner_bounds(&self, [lo, hi]: [[f32; 3]; 2]) -> [f64; 4] {
        let [cx, cy] = self.center;
        let [_, _, focal, near] = self.drape.parameters;
        let bulge = self.bulge([lo, hi]);
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for x in [lo[0], hi[0]] {
            for y in [lo[1], hi[1]] {
                for z in [lo[2], hi[2]] {
                    let [u, v, w] = self.transform([x, y, z].map(f64::from));
                    if w <= near {
                        return [0., 0., 2. * cx, 2. * cy];
                    }
                    let x = cx + u * (focal / w);
                    let y = cy + v * (focal / w);
                    let bulge = bulge * (focal / w);
                    bounds[0] = bounds[0].min(x - bulge);
                    bounds[1] = bounds[1].min(y - bulge);
                    bounds[2] = bounds[2].max(x + bulge);
                    bounds[3] = bounds[3].max(y + bulge);
                }
            }
        }
        bounds.map(|v| f64::from(v as f32))
    }

    /// Near-plane clipping keeps the barycentric coordinates of the original
    /// triangle so newly introduced vertices also interpolate their colors.
    #[cfg(feature = "cpu")]
    pub(super) fn shaded(&self, points: [[f32; 3]; 3], mut emit: impl FnMut([f32; 3], [f64; 3])) {
        let camera = std::array::from_fn(|i| {
            let [x, y, w] = self.transform(points[i].map(f64::from));
            [x, y, w, f64::from(i == 0), f64::from(i == 1)]
        });
        project(camera, self.center, self.drape.parameters[2], false, |p, v| emit(p, [v[3], v[4], 1. - v[3] - v[4]]));
    }

    pub(crate) fn clip(&self, points: [[f32; 3]; 3], mut emit: impl FnMut([f32; 3])) {
        let camera = points.map(|p| {
            let [x, y, w] = self.transform(p.map(f64::from));
            [x, y, w, 0.]
        });
        emit_clipped(camera, self.center, self.drape.parameters[2], false, |p, _| emit(p));
    }
}

fn emit_clipped(camera: [[f64; 4]; 3], center: [f64; 2], focal: f64, tiled: bool, mut emit: impl FnMut([f32; 3], f64)) {
    project(camera, center, focal, tiled, |p, v| emit(p, v[3]));
}

pub(super) fn project<const N: usize>(
    camera: [[f64; N]; 3],
    center: [f64; 2],
    focal: f64,
    tiled: bool,
    mut emit: impl FnMut([f32; 3], [f64; N]),
) {
    let near = focal * 0.01;
    let mut clipped = [[0.; N]; 4];
    let mut count = 0;
    let mut last = camera[2];
    for p in camera {
        if !tiled && (p[2] >= near) != (last[2] >= near) {
            let t = (near - last[2]) / (p[2] - last[2]);
            clipped[count] = std::array::from_fn(|i| last[i] + t * (p[i] - last[i]));
            count += 1;
        }
        if tiled || p[2] >= near {
            clipped[count] = p;
            count += 1;
        }
        last = p;
    }
    for i in 2..count {
        let tri = [clipped[0], clipped[i - 1], clipped[i]];
        let screen = tri.map(|v| {
            let [x, y, w] = [v[0], v[1], v[2]];
            let (s, depth) = if tiled { (1., 1. - w / 100_000.) } else { (focal / w, 1. - near / w) };
            [(x * s + center[0]) as f32, (y * s + center[1]) as f32, depth.clamp(0., 1.) as f32]
        });
        if (0..2).any(|k| screen.iter().all(|v| v[k] < 0.) || screen.iter().all(|v| v[k] > 2. * center[k] as f32)) {
            continue;
        }
        for (vertex, p) in screen.into_iter().zip(tri) {
            emit(vertex, p);
        }
    }
}

#[test]
fn north_up_building_bounds_match_all_eight_corners() {
    let t = Transform::new([0.044, 0.044], 12.2, 0., 512., 384., 1.5);
    let camera = Camera::new(&t, 0., None, false);
    let tile = RenderTile { overscaled_z: 12, wrap: 0, canonical: crate::tile::TileId { z: 12, x: 2048, y: 2047 } };
    let tilt = camera.tilt(&tile, [0.25, -0.75]);
    for x in [0., 3000., 4800., 7800.] {
        for y in [0., 3500., 4500., 7900.] {
            for z in [0., 400., 7000., 24000.] {
                let extent = [[x, y, -40.], [x + 1024., y + 768., z]];
                assert_eq!(tilt.bounds(extent), tilt.corner_bounds(extent));
            }
        }
    }
}

#[cfg(test)]
mod surface_tests;
