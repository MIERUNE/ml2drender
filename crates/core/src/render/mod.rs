//! Layer drawing: background, fill, line, circle, emulating MapLibre's buckets and shaders.

pub(crate) mod atmosphere;
pub mod dem;
mod direct;
pub mod heatmap;
#[cfg(any(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"), target_arch = "x86_64"))]
mod kernel;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod libm4;
mod line;
mod line_segment;
mod pattern;
pub mod raster;
pub mod raster_layer;
mod rounded;
#[cfg(any(
    all(target_arch = "wasm32", target_feature = "simd128"),
    target_arch = "x86_64",
    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
))]
mod simd;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(crate) mod x4;

use crate::expression::{self as ex, CanonicalTileId, Value};
use crate::hash::HashMap;
use crate::mvt::{self, GeomType};
use crate::style::{Layer, PropertyValue};
use crate::tile::{RenderTile, Transform};
use raster::{Mask, Rgba, Target};
use std::cell::RefCell;
use std::rc::Rc;

pub const EXTENT: f64 = 8192.0;

/// Conservative step at a projection boundary or on a tile with an unreliable grid.
const PROJECTED_SEGMENT: f64 = EXTENT / 32.0;

// Cap the initial step at 1/32 of the world and one canonical tile. On
// smooth tiles, projected error decides whether shorter segments are needed.
fn projected_step(z: u8) -> f64 {
    PROJECTED_SEGMENT * (1u32 << z.min(5)) as f64
}

/// What MapLibre GL JS subdivides on a globe (`granularitySettingsGlobe`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Granularity {
    Fill,
    Line,
}

impl Granularity {
    /// The side (tile units) of the grid's cells in a tile of zoom `z`: `fill` has 128 a tile at
    /// zoom 0 and `line` 512, halved each zoom down to 2 and 1 (no subdivision).
    pub fn cell(self, z: u8) -> f64 {
        let (base, min) = match self {
            Granularity::Fill => (128u32, 2),
            Granularity::Line => (512, 1),
        };
        let n = base.checked_shr(z as u32).unwrap_or(0).max(min);
        if n < 2 { f64::INFINITY } else { (EXTENT / n as f64).floor() }
    }
}

/// Margin around a tile (tile units) and cells a side of the grid `Ctx::smooth_tile` checks.
const SMOOTH_BUFFER: f64 = EXTENT / 4.0;
const SMOOTH_GRID: usize = 24;
const CUBIC_HALF: f64 = EXTENT / 2.0 + SMOOTH_BUFFER;
/// How far a tile's `Cubic` may be off, in CSS pixels.
const CUBIC_PX: f64 = 1e-4;

// Only the projected grid and the chord test are camera-independent. Recheck
// flatness, the screen-space fit and its error for each new view.
type SmoothGrid = Rc<(Box<[[f64; 2]]>, Rc<Cubic>)>;

/// The projection over a smooth tile and its buffer as a bicubic, fitted to nodes of its grid.
#[derive(Debug)]
pub(crate) struct Cubic {
    c: [[[f64; 2]; 4]; 4],
    /// The largest distance from the grid's nodes, in CRS units.
    error: f64,
}

impl Cubic {
    fn fit(grid: &[[f64; 2]]) -> Self {
        // Near the Chebyshev nodes of the grid's 24 steps.
        const AT: [usize; 4] = [1, 8, 16, 23];
        let n = SMOOTH_GRID;
        let u = |i: usize| i as f64 / (n / 2) as f64 - 1.0;
        // Coefficients of the Lagrange basis at each node.
        let basis = AT.map(|i| {
            let mut poly = [1.0, 0.0, 0.0, 0.0];
            for j in AT.into_iter().filter(|&j| j != i) {
                let d = 1.0 / (u(i) - u(j));
                for k in (0..4).rev() {
                    poly[k] = d * (if k > 0 { poly[k - 1] } else { 0.0 } - u(j) * poly[k]);
                }
            }
            poly
        });
        // Relative to the middle, to keep the precision of large coordinates.
        let mid = grid[(n / 2) * (n + 1) + n / 2];
        let mut c = [[[0.0; 2]; 4]; 4];
        for (bv, j) in basis.iter().zip(AT) {
            for (bu, i) in basis.iter().zip(AT) {
                let g = grid[j * (n + 1) + i];
                for (row, v) in c.iter_mut().zip(bv) {
                    for (out, u) in row.iter_mut().zip(bu) {
                        for a in 0..2 {
                            out[a] += (g[a] - mid[a]) * u * v;
                        }
                    }
                }
            }
        }
        for a in 0..2 {
            c[0][0][a] += mid[a];
        }
        let mut fit = Cubic { c, error: 0.0 };
        fit.error = grid
            .iter()
            .enumerate()
            .map(|(k, g)| {
                let p = fit.at([u(k % (n + 1)), u(k / (n + 1))]);
                (p[0] - g[0]).hypot(p[1] - g[1])
            })
            .fold(0.0, f64::max);
        fit
    }

    #[inline]
    fn at(&self, [u, v]: [f64; 2]) -> [f64; 2] {
        let row = |c: &[[f64; 2]; 4], a: usize| c[0][a] + u * (c[1][a] + u * (c[2][a] + u * c[3][a]));
        [0, 1]
            .map(|a| row(&self.c[0], a) + v * (row(&self.c[1], a) + v * (row(&self.c[2], a) + v * row(&self.c[3], a))))
    }
}
#[derive(Debug, Default)]
pub(crate) struct SmoothGrids(RefCell<Vec<(crate::tile::TileId, SmoothGrid)>>);

impl SmoothGrids {
    fn get(&self, id: crate::tile::TileId, build: impl FnOnce() -> Option<SmoothGrid>) -> Option<SmoothGrid> {
        let mut grids = self.0.borrow_mut();
        let grid = if let Some(index) = grids.iter().position(|(key, _)| *key == id) {
            grids.remove(index).1
        } else {
            let grid = build()?;
            // A buffered 1024 px view can visit a 4 × 4 tile footprint every frame.
            // Keep the full sweep to avoid evicting each entry just before its next use.
            // At 25 × 25 points per tile this bounds the grid data to 156.25 KiB per CRS.
            if grids.len() == 16 {
                grids.remove(0);
            }
            grid
        };
        grids.push((id, Rc::clone(&grid)));
        Some(grid)
    }
}

/// Tolerance for sampled deviations from the projected chord, in pixels.
pub const BEND_PX: f64 = 0.25;

/// Most halvings of a segment for `BEND_PX` (near an azimuthal projection's antipode, a short
/// segment turns around much of the map).
const BEND_DEPTH: u32 = 6;

/// Halvings of a segment across the map's edge to find it (`densify`, `Warp::edge_between`).
pub(crate) const EDGE_STEPS: u32 = 30;

fn mid(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}

/// Split at most `max` apart in source space, then refine where projected samples
/// stray from linear interpolation by more than `tol` or cross the map boundary.
/// Keep the along-chord error too, since dashes and gradients depend on progress.
pub fn densify(line: &[[f64; 2]], max: f64, tol: f64, project: impl Fn([f64; 2]) -> [f64; 2]) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(line.len());
    densify_into(&mut out, line.iter().copied(), Split::Even(max), tol, (0.0, 0.0), None, project);
    out
}

/// `line` split as MapLibre GL JS splits a globe's (`subdivideVertexLine`): where it crosses the
/// lines of a grid of `cell`, the crossings rounded to `unit` along those lines, and at the map's
/// edge. Its segments are drawn straight however much they bend.
#[cfg(test)]
pub fn densify_grid(line: &[[f64; 2]], cell: f64, unit: f64, project: impl Fn([f64; 2]) -> [f64; 2]) -> Vec<[f64; 2]> {
    densify_grid_bounded(line, cell, unit, (0.0, 0.0), project)
}

/// Like `densify_grid`, with `(safe_r2, safe_d2)` certifying that any segment of squared length
/// at most `safe_d2` with both projected endpoints inside squared radius `safe_r2` cannot cross
/// the horizon.
pub(crate) fn densify_grid_bounded(
    line: &[[f64; 2]],
    cell: f64,
    unit: f64,
    safe_disk: (f64, f64),
    project: impl Fn([f64; 2]) -> [f64; 2],
) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(line.len());
    densify_into(&mut out, line.iter().copied(), Split::Grid { cell, unit }, f64::INFINITY, safe_disk, None, project);
    out
}

/// Where `densify_into` splits a segment before it looks at how the pieces bend.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Split {
    /// Into equal pieces no longer than this.
    Even(f64),
    /// Where it crosses the lines of a grid of `cell`, rounded to `unit` along them.
    Grid { cell: f64, unit: f64 },
}

/// The most grid lines `grid_crossings` follows a segment across: both axes of GL JS's 16 bit
/// coordinates on its finest grid (512 cells a tile).
const GRID_CROSSINGS_MAX: f64 = 2.0 * 65536.0 / 16.0;

/// The points of `a`–`b` on the lines of a grid of `cell`, in order, as GL JS's `subdivideVertexLine`.
pub(crate) fn grid_crossings(a: [f64; 2], b: [f64; 2], cell: f64, unit: f64, mut push: impl FnMut([f64; 2])) {
    if !(a[0].is_finite()
        && a[1].is_finite()
        && b[0].is_finite()
        && b[1].is_finite()
        && cell > 0.0
        && cell.is_finite()
        && unit > 0.0
        && unit.is_finite())
    {
        return;
    }
    let dir = [b[0] - a[0], b[1] - a[1]];
    if dir == [0.0; 2] {
        return;
    }
    // GL JS clamps tile coordinates to 16 bits, which bounds the lines a segment can cross.
    // One with more, or with non-finite inputs, is left whole.
    if !((dir[0].abs() + dir[1].abs()) / cell <= GRID_CROSSINGS_MAX) {
        return;
    }
    let (mut last, mut pushed) = (a, a);
    let mut emitted = 0usize;
    let limit = GRID_CROSSINGS_MAX as usize;
    // Far from the origin the next line can round back onto the last one.
    for _ in 0..=limit {
        let next = |q: usize| {
            if dir[q] > 0.0 { ((last[q] / cell).floor() + 1.0) * cell } else { ((last[q] / cell).ceil() - 1.0) * cell }
        };
        let bound = [next(0), next(1)];
        let to_bound = [(last[0] - bound[0]).abs(), (last[1] - bound[1]).abs()];
        // Adding one cell to a very large grid index can round back to itself.
        if (0..2).any(|q| dir[q] != 0. && to_bound[q] == 0.) {
            return;
        }
        let to_end = [(last[0] - b[0]).abs(), (last[1] - b[1]).abs()];
        if (0..2).all(|q| to_end[q] <= to_bound[q] || dir[q] == 0.0) {
            return;
        }
        let real = |q: usize| if dir[q] != 0.0 { to_bound[q] / dir[q].abs() } else { f64::INFINITY };
        // `Math.round`: halves go up.
        let round = |v: f64| (v / unit + 0.5).floor() * unit;
        let (step_axis, next_last, point) = if (real(0) < real(1) && dir[0] != 0.0) || dir[1] == 0.0 {
            let nl = [bound[0], last[1] + dir[1] * real(0)];
            (0, nl, [nl[0], round(nl[1])])
        } else {
            let nl = [last[0] + dir[0] * real(1), bound[1]];
            (1, nl, [round(nl[0]), nl[1]])
        };
        // Require finite progress toward `b` so extreme magnitudes cannot stall the loop.
        if !(next_last[0].is_finite()
            && next_last[1].is_finite()
            && point[0].is_finite()
            && point[1].is_finite()
            && (next_last[step_axis] - b[step_axis]).abs() < to_end[step_axis])
        {
            return;
        }
        last = next_last;
        if point != pushed && point != b {
            if emitted >= limit {
                return;
            }
            push(point);
            pushed = point;
            emitted += 1;
        }
    }
}

/// Short chords in a spherical orthographic view. On the unit sphere in Mercator
/// radians, N = (cos(u) sech(v), sin(u) sech(v), tanh(v)). Each second partial
/// has norm at most one, so along a segment of length d the second derivative
/// on [0,1] is bounded by 2d². Linear interpolation errs by at most d²/4,
/// also after orthogonal projection. Reserve a factor of four for rounding.
struct OrthoChords {
    origin: [f64; 2],
    view: (f64, f64),
    scale: f64,
    max_d2: f64,
}

impl OrthoChords {
    fn new(tile: &RenderTile, radius: f64, [lon, lat]: [f64; 2], tol: f64) -> Option<Self> {
        let n = (1u64 << tile.canonical.z) as f64;
        let scale = std::f64::consts::TAU / (EXTENT * n);
        let error = tol / radius;
        if !(1e-11..=1.0).contains(&error) {
            return None;
        }
        Some(Self {
            origin: [
                (tile.canonical.x as f64 / n - 0.5) * std::f64::consts::TAU - lon.to_radians(),
                (0.5 - tile.canonical.y as f64 / n) * std::f64::consts::TAU,
            ],
            view: lat.to_radians().sin_cos(),
            scale,
            max_d2: error / (scale * scale),
        })
    }

    // N is 1-Lipschitz. A disk smaller than the absolute dot product with the
    // view direction stays entirely on the same side, including on the back.
    fn clearance2(&self, [x, y]: [f64; 2]) -> f64 {
        let u = self.origin[0] + x * self.scale;
        let v = self.origin[1] - y * self.scale;
        if u.abs() > 32.0 || v.abs() > 32.0 {
            return 0.0;
        }
        let h = (self.view.0 * v.sinh() + self.view.1 * u.cos()) / v.cosh();
        (0.9 * (h.abs() - 1e-8).max(0.0) / self.scale).powi(2)
    }
}

/// Bound the midpoint test in `bent` for an exact spherical orthographic tile.
/// For a Mercator edge of length d radians the midpoint can deviate by at most
/// R*d²/4 (see OrthoChords). Compare four times that error to the chord length,
/// with extra room for rounding and a floor for nearly coincident endpoints.
struct OrthoBend {
    scale2: f64,
    radius: f64,
}

impl OrthoBend {
    fn new(z: u8, radius: f64) -> Self {
        let scale = std::f64::consts::TAU / (EXTENT * (1u64 << z) as f64);
        Self { scale2: scale * scale, radius }
    }

    fn straight(&self, a: [f64; 2], b: [f64; 2], sa: [f64; 2], sb: [f64; 2]) -> bool {
        let d2 = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)) * self.scale2;
        let bound = self.radius * (2.0 * d2 + 1e-10);
        let chord2 = (sa[0] - sb[0]).powi(2) + (sa[1] - sb[1]).powi(2);
        chord2.is_normal() && chord2 > bound * bound
    }
}

/// Marks a point whose projection is not known yet. A point off the map has NaN.
const UNPROJECTED: [f64; 2] = [f64::INFINITY; 2];

/// A bucket's points in the CRS, as offsets from the first one on the map. A tile at the zoom it is
/// drawn at spans so few pixels that `f32` places them within a small fraction of one.
#[derive(Default)]
struct CrsOffsets {
    origin: Option<[f64; 2]>,
    points: Vec<[f32; 2]>,
}

impl CrsOffsets {
    fn len(&self) -> usize {
        self.points.len()
    }

    fn push(&mut self, p: [f64; 2]) {
        if self.origin.is_none() && p[0].is_finite() && p[1].is_finite() {
            self.origin = Some(p);
        }
        // Off the map stays NaN.
        let o = self.origin.unwrap_or_default();
        self.points.push([(p[0] - o[0]) as f32, (p[1] - o[1]) as f32]);
    }

    fn iter(&self, range: std::ops::Range<usize>) -> impl ExactSizeIterator<Item = [f64; 2]> + Clone + '_ {
        let o = self.origin.unwrap_or_default();
        self.points[range].iter().map(move |p| [o[0] + p[0] as f64, o[1] + p[1] as f64])
    }

    fn get(&self, i: usize) -> [f64; 2] {
        let (o, p) = (self.origin.unwrap_or_default(), self.points[i]);
        [o[0] + p[0] as f64, o[1] + p[1] as f64]
    }

    fn shrink_to_fit(&mut self) {
        self.points.shrink_to_fit();
    }

    #[cfg(test)]
    fn cache_bytes(&self) -> usize {
        crate::cache_profile::bytes(&self.points)
    }
}

impl FromIterator<[f64; 2]> for CrsOffsets {
    fn from_iter<T: IntoIterator<Item = [f64; 2]>>(points: T) -> Self {
        let points = points.into_iter();
        let mut crs = Self { origin: None, points: Vec::with_capacity(points.size_hint().0) };
        points.for_each(|p| crs.push(p));
        crs
    }
}

/// Where `densify_into` writes a path. It has projected most points to test how the path bends,
/// so a destination can keep their CRS coordinates for the next step.
trait PathSink {
    fn add(&mut self, p: [f64; 2], crs: [f64; 2]);
    /// Set the CRS coordinates of the last point added.
    fn project_last(&mut self, crs: [f64; 2]);
}

impl PathSink for Vec<[f64; 2]> {
    fn add(&mut self, p: [f64; 2], _: [f64; 2]) {
        self.push(p);
    }
    fn project_last(&mut self, _: [f64; 2]) {}
}

// Each call starts a new path, even when the destination already contains other paths.
fn densify_into<S: PathSink>(
    out: &mut S,
    line: impl Iterator<Item = [f64; 2]>,
    split: Split,
    tol: f64,
    safe_disk: (f64, f64),
    ortho: Option<&OrthoChords>,
    project: impl Fn([f64; 2]) -> [f64; 2],
) {
    type P = ([f64; 2], [f64; 2]);
    #[allow(clippy::too_many_arguments)]
    fn bend(
        a: P,
        b: P,
        depth: u32,
        tol: f64,
        safe_disk: (f64, f64),
        // The projected midpoint, if the caller has it.
        middle: Option<[f64; 2]>,
        project: &impl Fn([f64; 2]) -> [f64; 2],
        out: &mut impl PathSink,
    ) {
        let visible = |p: [f64; 2]| p[0].is_finite();
        if visible(a.1) != visible(b.1) {
            let (mut on, mut off) = if visible(a.1) { (a, b.0) } else { (b, a.0) };
            for _ in 0..EDGE_STEPS {
                let m = mid(on.0, off);
                match project(m) {
                    pm if visible(pm) => on = (m, pm),
                    _ => off = m,
                }
            }
            if on.0 != a.0 && on.0 != b.0 {
                if visible(a.1) {
                    bend(a, on, depth, tol, safe_disk, None, project, out);
                    out.add(on.0, on.1);
                } else {
                    out.add(on.0, on.1);
                    bend(on, b, depth, tol, safe_disk, None, project, out);
                }
            }
            return;
        }
        if depth == 0 {
            return;
        }
        if tol.is_infinite() && visible(a.1) {
            let (safe_r2, safe_d2) = safe_disk;
            if safe_r2 > 0.0
                && (a.0[0] - b.0[0]).powi(2) + (a.0[1] - b.0[1]).powi(2) <= safe_d2
                && a.1[0] * a.1[0] + a.1[1] * a.1[1] < safe_r2
                && b.1[0] * b.1[0] + b.1[1] * b.1[1] < safe_r2
            {
                return;
            }
            let m = mid(a.0, b.0);
            let pm = middle.unwrap_or_else(|| project(m));
            if visible(pm) {
                return;
            }
            bend(a, (m, pm), depth - 1, tol, safe_disk, None, project, out);
            out.add(m, pm);
            bend((m, pm), b, depth - 1, tol, safe_disk, None, project, out);
            return;
        }
        let m = mid(a.0, b.0);
        let pm = middle.unwrap_or_else(|| project(m));
        let c = mid(a.1, b.1);
        let deviates = |p: [f64; 2], expected: [f64; 2]| {
            visible(p) != visible(expected) || (p[0] - expected[0]).powi(2) + (p[1] - expected[1]).powi(2) > tol * tol
        };
        // S curves can cross the chord at its midpoint. Probe long chords and
        // segments hidden at both ends for a bend or a visible interval.
        // At the default tolerance, reserve the extra projections for chords over 16 px.
        let long = (a.1[0] - b.1[0]).powi(2) + (a.1[1] - b.1[1]).powi(2) > (64.0 * tol).powi(2);
        // The halves have these midpoints too.
        let (mut left, mut right) = (None, None);
        let split = deviates(pm, c)
            || ((long || !visible(c))
                && (deviates(*left.insert(project(mid(a.0, m))), mid(a.1, c))
                    || deviates(*right.insert(project(mid(m, b.0))), mid(c, b.1))));
        if !split {
            return;
        }
        bend(a, (m, pm), depth - 1, tol, safe_disk, left, project, out);
        out.add(m, pm);
        bend((m, pm), b, depth - 1, tol, safe_disk, right, project, out);
    }
    // Reuse a clearance disk along each path. Project an endpoint only when
    // an adjacent segment needs the full bend test, even on the hidden side.
    let mut prev: Option<([f64; 2], Option<[f64; 2]>)> = None;
    let mut center = [0.0; 2];
    let mut r2 = 0.0;
    let dist2 = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2);
    let mut push = |p: [f64; 2], out: &mut S| {
        let mut projected = None;
        if let Some((a, pa)) = prev {
            let skip = ortho.is_some_and(|o| {
                if !(0.0..=o.max_d2).contains(&dist2(a, p)) {
                    return false;
                }
                if dist2(a, center) >= r2 {
                    center = a;
                    r2 = o.clearance2(a);
                }
                dist2(p, center) < r2
            });
            if !skip {
                let qa = pa.unwrap_or_else(|| {
                    let q = project(a);
                    out.project_last(q);
                    q
                });
                let qp = project(p);
                bend((a, qa), (p, qp), BEND_DEPTH, tol, safe_disk, None, &project, out);
                projected = Some(qp);
            }
        }
        out.add(p, projected.unwrap_or(UNPROJECTED));
        prev = Some((p, projected));
    };
    let mut previous = None::<[f64; 2]>;
    for p in line {
        if let Some(a) = previous.replace(p) {
            match split {
                Split::Even(max) => {
                    let n = (((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt() / max).ceil() as usize;
                    for k in 1..n {
                        let t = k as f64 / n as f64;
                        push([a[0] + (p[0] - a[0]) * t, a[1] + (p[1] - a[1]) * t], out);
                    }
                }
                Split::Grid { cell, unit } => grid_crossings(a, p, cell, unit, |q| push(q, out)),
            }
        }
        push(p, out);
    }
}

/// Remember undirected edges that passed the bend test for one polygon in one coordinate
/// space. A collision just repeats the test. Tiny meshes skip the table entirely.
#[derive(Default)]
struct CheckedEdges(Vec<(usize, usize)>);

impl CheckedEdges {
    const SLOTS: usize = 128;

    fn reset(&mut self, indices: usize) {
        self.0.clear();
        // Avoid initializing the table for small polygons.
        if indices >= 16 * 3 {
            self.0.resize(Self::SLOTS, (usize::MAX, usize::MAX));
        }
    }

    fn test(&mut self, a: usize, b: usize, bent: impl FnOnce() -> bool) -> bool {
        if self.0.is_empty() {
            return bent();
        }
        let key = (a.min(b), a.max(b));
        let i = (key.0.wrapping_mul(31) ^ key.1) & (Self::SLOTS - 1);
        if self.0[i] == key {
            return false;
        }
        if bent() {
            return true;
        }
        self.0[i] = key;
        false
    }
}

/// Refine long triangle edges that exceed the initial step or bend under projection.
/// Stop at the conservative mesh spacing even around singularities.
/// Both triangles sharing an edge make the same decision to avoid T-junctions.
#[allow(clippy::too_many_arguments)]
fn subdivide(
    points: &mut Vec<[f64; 2]>,
    start: usize,
    triangles: &[usize],
    max: f64,
    tol: f64,
    safe_r2: f64,
    project: impl Fn([f64; 2]) -> [f64; 2],
    caps: Option<(bool, bool)>,
    crs: &mut Vec<[f64; 2]>,
    boundary: &[[u32; 2]],
) -> (Vec<usize>, bool) {
    let mut mids: HashMap<(usize, usize), usize> = HashMap::default();
    let mut out = Vec::with_capacity(triangles.len());
    let mut todo: Vec<[usize; 3]> = triangles.as_chunks::<3>().0.iter().map(|t| [t[0], t[1], t[2]]).collect();
    // Lazily cached projections for `points[start..]`: `f64::INFINITY` marks an uncomputed entry.
    // Reuse any ring projections already computed in `crs`.
    let initial = points.len() - start;
    if crs.len() < initial {
        crs.resize(initial, [f64::INFINITY; 2]);
    }
    let mut checked = CheckedEdges::default();
    if max > PROJECTED_SEGMENT {
        checked.reset(triangles.len());
    }
    let projected = |i: usize, points: &[[f64; 2]], cache: &mut Vec<[f64; 2]>| -> [f64; 2] {
        if i >= cache.len() {
            cache.resize(i + 1, [f64::INFINITY; 2]);
        }
        let c = cache[i];
        if c[0] == f64::INFINITY {
            let p = project(points[start + i]);
            cache[i] = p;
            p
        } else {
            c
        }
    };
    while let Some(t) = todo.pop() {
        // Midpoints cannot leave the parent's latitude range.
        if let Some((north, south)) = caps {
            // A single vertex exactly on the boundary can never create a cap edge.
            // Keep crossings too: an outside vertex can create new outside midpoints.
            let ys = t.map(|i| points[start + i][1]);
            let reaches = |d: [f64; 3]| d.iter().any(|&y| y < 0.) || d.iter().filter(|&&y| y == 0.).count() >= 2;
            if !(north && reaches(ys) || south && reaches(ys.map(|y| EXTENT - y))) {
                continue;
            }
        }
        let mut long = |a: usize, b: usize, points: &[[f64; 2]]| {
            // Shared edges have the same length in both directions. Only the
            // adaptive interval can need a cached bend decision. The midpoint
            // itself is shared by mids.entry below for every split.
            let (p, q) = (points[start + a], points[start + b]);
            let d2 = (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2);
            if d2 > max * max {
                return true;
            }
            if d2 <= PROJECTED_SEGMENT * PROJECTED_SEGMENT {
                return false;
            }
            if mids.contains_key(&(a.min(b), a.max(b))) {
                return true;
            }
            checked.test(a, b, || {
                let pa = projected(a, points, crs);
                let pb = projected(b, points, crs);
                if tol.is_infinite() {
                    if !pa[0].is_finite() || !pb[0].is_finite() {
                        return true;
                    }
                    if safe_r2 > 0.0
                        && pa[0] * pa[0] + pa[1] * pa[1] < safe_r2
                        && pb[0] * pb[0] + pb[1] * pb[1] < safe_r2
                    {
                        return false;
                    }
                    return !project(mid(p, q))[0].is_finite();
                }
                let c = mid(pa, pb);
                let m = project(mid(p, q));
                let error = (m[0] - c[0]).powi(2) + (m[1] - c[1]).powi(2);
                !error.is_finite() || error > tol * tol
            })
        };
        // Edge i runs from t[i] to t[(i + 1) % 3].
        let (mut split, mut n) = ([0; 3], 0);
        for i in 0..3 {
            if long(t[i], t[(i + 1) % 3], points) {
                split[n] = i;
                n += 1;
            }
        }
        let split = &split[..n];
        if split.is_empty() {
            out.extend(t);
            continue;
        }
        let mut mid = |a: usize, b: usize, points: &mut Vec<[f64; 2]>| {
            *mids.entry((a.min(b), a.max(b))).or_insert_with(|| {
                let (p, q) = (points[start + a], points[start + b]);
                points.push([(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0]);
                points.len() - start - 1
            })
        };
        // Rotate so that the split edges come first: (a, b) and, then, (b, c).
        let r = match split {
            [i] | [i, _, _] => *i,
            [0, 2] => 2,
            [i, _] => *i,
            _ => unreachable!(),
        };
        let [a, b, c] = [t[r], t[(r + 1) % 3], t[(r + 2) % 3]];
        let mab = mid(a, b, points);
        match split.len() {
            1 => todo.extend([[a, mab, c], [mab, b, c]]),
            2 => {
                let mbc = mid(b, c, points);
                todo.extend([[mab, b, mbc], [a, mab, mbc], [a, mbc, c]]);
            }
            _ => {
                let (mbc, mca) = (mid(b, c, points), mid(c, a, points));
                todo.extend([[a, mab, mca], [mab, b, mbc], [mca, mbc, c], [mab, mbc, mca]]);
            }
        }
    }
    let boundary_intact = !boundary.is_empty()
        && boundary.iter().all(|&[i, j]| !mids.contains_key(&(i.min(j) as usize, i.max(j) as usize)));
    (out, boundary_intact)
}

/// Reused across the sorted features of one line or fill bucket.
#[derive(Default)]
struct BucketPaths {
    points: Vec<[f64; 2]>,
    /// `points` in the CRS or `UNPROJECTED`. Empty where nothing or a cheap cubic projects them.
    crs: Vec<[f64; 2]>,
    offsets: Vec<u32>,
}

impl PathSink for (&mut Vec<[f64; 2]>, &mut Vec<[f64; 2]>) {
    fn add(&mut self, p: [f64; 2], crs: [f64; 2]) {
        self.0.push(p);
        self.1.push(crs);
    }
    fn project_last(&mut self, crs: [f64; 2]) {
        *self.1.last_mut().expect("a point was added") = crs;
    }
}

fn scale_point(p: &[i32; 2], scale: f64) -> [f64; 2] {
    [(p[0] as f64 * scale).round(), (p[1] as f64 * scale).round()]
}

impl BucketPaths {
    fn load(&mut self, ctx: &Ctx, tf: &TileFeatures, f: &BucketFeature) {
        self.load_with_rounding(ctx, tf, f, None, Granularity::Line);
    }

    fn load_with_rounding(
        &mut self,
        ctx: &Ctx,
        tf: &TileFeatures,
        f: &BucketFeature,
        mut rounding: Option<&mut Rounding>,
        granularity: Granularity,
    ) {
        self.points.clear();
        self.crs.clear();
        self.offsets.clear();
        self.offsets.push(0);
        let scale = EXTENT / tf.layer.extent as f64;
        let geometry = &tf.layer.features[f.index].geometry;
        let projection = ctx.tile_to_crs(&tf.tile, granularity);
        let keep_crs = ctx.transform.warp().is_some_and(|w| ctx.tile_cubic(w, &tf.tile).is_none());
        let safe_disk = projection.as_ref().map_or((0.0, 0.0), |(_, tol, split)| {
            if !tol.is_infinite() {
                return (0.0, 0.0);
            }
            let Some(warp) = ctx.transform.warp() else { return (0.0, 0.0) };
            let max_d = match *split {
                Split::Grid { cell, .. } if cell.is_finite() => cell * std::f64::consts::SQRT_2,
                _ => EXTENT * std::f64::consts::SQRT_2,
            };
            let world_d = max_d / (EXTENT * (1u64 << tf.tile.canonical.z) as f64);
            (warp.globe_safe_radius_sq(world_d), max_d * max_d)
        });
        let mut flat_max = 0.0;
        let flat_ok = projection.as_ref().is_some_and(|(_, tol, split)| {
            if let Split::Even(max) = *split
                && tol.is_finite()
                && ctx.flat_tile(&tf.tile)
            {
                flat_max = max;
                true
            } else {
                false
            }
        });
        if rounding.is_none()
            && projection.is_none()
            && let mvt::Geometry::Packed(packed) = geometry
            && packed.cached().is_none()
        {
            // The decoder rolls both buffers back on malformed geometry.
            let _ = packed
                .raw()
                .append_paths_with_transform(&mut self.points, &mut self.offsets, |p| scale_point(&p, scale));
            return;
        }
        let ortho = projection.as_ref().and_then(|(_, tol, _)| {
            let warp = ctx.transform.warp()?;
            let (radius, center) = warp.orthographic_sphere()?;
            // The bound applies to the exact projection, not a fitted polynomial.
            if ctx.tile_cubic(warp, &tf.tile).is_some() {
                return None;
            }
            OrthoChords::new(&tf.tile, radius, center, *tol)
        });
        let near = |p: [f64; 2]| {
            (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(&p[0])
                && (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(&p[1])
        };
        let flat_max2 = flat_max * flat_max;
        for line in geometry.iter() {
            let scaled = line.iter().map(|p| scale_point(p, scale));
            // Round the original edges before projection adds subdivision vertices.
            if let Some(r) = rounding.as_mut() {
                r.input.clear();
                r.input.extend(scaled);
                rounded::ring(&r.input, r.distance, &mut r.output);
                self.append(r.output.iter().copied(), projection.as_ref(), keep_crs, safe_disk, ortho.as_ref());
            } else if flat_ok {
                let start = self.points.len();
                let mut ok = true;
                let mut prev: Option<[f64; 2]> = None;
                for p in scaled {
                    if !near(p) || prev.is_some_and(|q| (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) > flat_max2) {
                        ok = false;
                        break;
                    }
                    prev = Some(p);
                    self.points.push(p);
                }
                if !ok {
                    self.points.truncate(start);
                    self.crs.truncate(start);
                    self.append(
                        line.iter().map(|p| scale_point(p, scale)),
                        projection.as_ref(),
                        keep_crs,
                        safe_disk,
                        ortho.as_ref(),
                    );
                }
            } else {
                self.append(scaled, projection.as_ref(), keep_crs, safe_disk, ortho.as_ref());
            }
            if keep_crs {
                self.crs.resize(self.points.len(), UNPROJECTED);
            }
            self.offsets.push(u32::try_from(self.points.len()).expect("too many bucket vertices"));
        }
    }

    fn append(
        &mut self,
        path: impl Iterator<Item = [f64; 2]>,
        projection: Option<&(impl Fn([f64; 2]) -> [f64; 2], f64, Split)>,
        keep_crs: bool,
        safe_disk: (f64, f64),
        ortho: Option<&OrthoChords>,
    ) {
        if let Some((project, tol, split)) = projection {
            if keep_crs {
                densify_into(&mut (&mut self.points, &mut self.crs), path, *split, *tol, safe_disk, ortho, project);
            } else {
                densify_into(&mut self.points, path, *split, *tol, safe_disk, ortho, project);
            }
        } else {
            self.points.extend(path);
        }
    }

    fn iter(&self) -> impl ExactSizeIterator<Item = &[[f64; 2]]> {
        self.offsets.windows(2).map(|pair| &self.points[pair[0] as usize..pair[1] as usize])
    }

    fn path(&self, i: usize) -> &[[f64; 2]] {
        &self.points[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }

    /// `path` in the CRS, with `UNPROJECTED` points, or nothing.
    fn path_crs(&self, i: usize) -> &[[f64; 2]] {
        if self.crs.is_empty() {
            return &[];
        }
        &self.crs[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }
}

/// Per-source `feature-state` overrides, indexed by optional source layer and stringified feature ID.
#[derive(Default, Clone)]
pub(crate) struct SourceFeatureStates {
    pub(crate) geojson: HashMap<String, std::sync::Arc<ex::Object>>,
    pub(crate) layers: HashMap<String, HashMap<String, std::sync::Arc<ex::Object>>>,
}

impl SourceFeatureStates {
    pub(crate) fn is_empty(&self) -> bool {
        self.geojson.is_empty() && self.layers.is_empty()
    }

    pub(crate) fn map_for(&self, source_layer: Option<&str>) -> Option<&HashMap<String, std::sync::Arc<ex::Object>>> {
        match source_layer {
            None => (!self.geojson.is_empty()).then_some(&self.geojson),
            Some(layer) => self.layers.get(layer).filter(|m| !m.is_empty()),
        }
    }

    pub(crate) fn map_for_mut(
        &mut self,
        source_layer: Option<&str>,
    ) -> &mut HashMap<String, std::sync::Arc<ex::Object>> {
        match source_layer {
            None => &mut self.geojson,
            Some(layer) => self.layers.entry(layer.to_owned()).or_default(),
        }
    }
}

/// Backfilled DEM tiles by source ID, aligned with the source's resolved tiles.
pub(crate) type DemTiles = HashMap<String, Rc<Vec<Option<dem::DemTile>>>>;

pub(crate) type FeatureStates = HashMap<String, SourceFeatureStates>;

/// Bind a paint plan to one layer and frame. State changes between frames,
/// but the source and source-layer lookup is identical for every row.
pub(crate) struct PaintScan<'a> {
    scan: ex::plan::PropertyScan<'a>,
    states: Option<&'a HashMap<String, std::sync::Arc<ex::Object>>>,
}

impl<'a> PaintScan<'a> {
    pub(crate) fn new(
        ctx: &Ctx<'a>,
        layer: &Layer,
        plan: &'a ex::plan::PropertyPlan,
        env: &ex::Environment<'a>,
    ) -> Self {
        let states = if plan.dependencies().contains(ex::analysis::Dependencies::FEATURE_STATE) {
            ctx.layer_feature_states(layer)
        } else {
            None
        };
        Self { scan: plan.scan(env), states }
    }

    pub(crate) fn evaluate(&mut self, f: &BucketFeature) -> &[Value] {
        let state =
            self.states.and_then(|map| map.get(f.id.as_ref()?.state_key().as_ref())).map(std::sync::Arc::as_ref);
        f.properties(&mut self.scan, state)
    }
}

/// How SDF text edges are antialiased.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextQuality {
    /// GL JS's edge width, for matching its render tests.
    #[default]
    GlJs,
    /// A narrower edge closer to exact glyph coverage. Glyphs drawn from
    /// declared fonts also keep their coverage linear instead of thickening
    /// it like TinySDF.
    Sharp,
}

impl TextQuality {
    /// Half-width of the edge ramp in SDF units at 24 px and a pixel ratio of 1.
    pub(crate) fn edge_gamma(self) -> f32 {
        match self {
            Self::GlJs => 0.105,
            Self::Sharp => 0.08,
        }
    }

    pub(crate) fn linear_sdf(self) -> bool {
        self == Self::Sharp
    }
}

// Group by target dimensions (and clip) so cache hits can borrow the ordered tile slice.
type TileCache<K, T> = RefCell<HashMap<K, HashMap<Vec<RenderTile>, Rc<Vec<T>>>>>;

pub struct Ctx<'a> {
    pub transform: &'a Transform,
    pub text_quality: TextQuality,
    #[cfg(feature = "font-faces")]
    pub script_check: &'a (dyn Fn(&str) -> bool + Sync),
    pub images: &'a crate::sprite::ImageMap,
    global_state: Option<&'a ex::GlobalState>,
    feature_states: Option<&'a FeatureStates>,
    // A context borrows one immutable transform and lives for one render. Keeping the
    // cache here avoids stale masks after a camera clamp or a change in resolved tiles.
    masks: TileCache<(usize, usize), Mask>,
    /// `tiles_inside` by masks and area.
    tiles_inside: TileCache<(usize, usize, [usize; 4]), bool>,
    /// Backfilled DEM tiles by source id, aligned with the source's resolved tiles.
    dems: RefCell<DemTiles>,
    /// `rotations` by tile.
    rotations: RefCell<HashMap<RenderTile, Rc<RotationGrid>>>,
    /// One result per source layer and tile. RenderTile includes the filter zoom.
    filter_matches: RefCell<HashMap<(usize, RenderTile), ex::plan::Matches>>,
    /// `(tile_smoothness, tile_screen_quad)` by tile.
    smooth_tiles: RefCell<HashMap<RenderTile, (TileSmooth, Option<TileScreenQuad>)>>,
    /// `tile_cubic` of each tile (it does not depend on the overscaled zoom).
    cubics: RefCell<HashMap<crate::tile::TileId, Option<Rc<Cubic>>>>,
    /// Inputs required by all layers sharing each layout group's buckets.
    bucket_inputs: Option<&'a HashMap<usize, BucketInputs>>,
    queryable: bool,
    /// Lay text out in the output's character cells instead of glyphs.
    #[cfg(feature = "scene-capture")]
    pub cells: Option<&'a crate::scene::TextCells>,
    /// Active paint transitions at the current animation timestamp, if any.
    paint_transitions: Option<&'a crate::transition::PaintTransitions>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TileSmooth {
    Rough,
    Smooth,
    Flat,
}

/// Fill and line properties that drawing evaluates per feature, from the bucket's features.
const FILL_DRAW_PROPERTIES: [&str; 4] = ["fill-color", "fill-opacity", "fill-outline-color", "fill-pattern"];
const LINE_DRAW_PROPERTIES: [&str; 8] = [
    "line-opacity",
    "line-width",
    "line-gap-width",
    "line-offset",
    "line-blur",
    "line-color",
    "line-dasharray",
    "line-pattern",
];

/// Any peer can populate a shared bucket first. A fill or line can discard
/// all but its first feature only if every peer evaluates constant paint.
/// Spatial paint and layout also need the bucket to retain coordinates.
/// Count readers so editing one layer need not visit its unchanged peers.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BucketInputs {
    members: usize,
    feature_readers: usize,
    geometry_readers: usize,
}

impl BucketInputs {
    // Spatial filters borrow the tile only during selection. Later property reads
    // still need owned geometry for every member of the shared bucket.
    fn retains_geometry(layer: &ex::style::Layer) -> bool {
        layer.needs_geometry()
            && layer
                .layout_properties()
                .values()
                .chain(layer.paint_properties().values())
                .any(ex::PropertyValue::needs_geometry)
    }

    fn reads_features(layer: &ex::style::Layer) -> bool {
        match layer.layer_type() {
            ex::style::LayerType::Fill => FILL_DRAW_PROPERTIES.iter().any(|&p| !layer.paint(p).is_feature_constant()),
            ex::style::LayerType::Line => {
                LINE_DRAW_PROPERTIES.iter().any(|&p| !layer.paint(p).is_feature_constant())
                    || !layer.layout(crate::expression::style::Layout::LineCap).is_feature_constant()
            }
            _ => false,
        }
    }

    pub(crate) fn add(&mut self, layer: &ex::style::Layer) {
        self.members += 1;
        self.feature_readers += usize::from(Self::reads_features(layer));
        self.geometry_readers += usize::from(Self::retains_geometry(layer));
    }

    pub(crate) fn remove(&mut self, layer: &ex::style::Layer) {
        self.members -= 1;
        self.feature_readers -= usize::from(Self::reads_features(layer));
        self.geometry_readers -= usize::from(Self::retains_geometry(layer));
    }

    pub(crate) fn empty(&self) -> bool {
        self.members == 0
    }

    pub(crate) fn compatible(&self, other: &Self) -> bool {
        self.per_feature() == other.per_feature() && (self.geometry_readers == 0) == (other.geometry_readers == 0)
    }

    pub(crate) fn per_feature(&self) -> bool {
        self.feature_readers != 0
    }
}

pub(crate) fn bucket_inputs(layers: &[Layer]) -> HashMap<usize, BucketInputs> {
    let mut groups: HashMap<usize, BucketInputs> = HashMap::default();
    for layer in layers {
        groups.entry(layer.bucket_id).or_default().add(layer);
    }
    groups
}

/// Certified 2D quadratic approximation of `to_screen` over `[-SMOOTH_BUFFER, EXTENT + SMOOTH_BUFFER]`,
/// verified across the 25×25 smoothness grid to within 0.005 device pixels.
#[derive(Clone, Copy)]
pub(crate) struct TileScreenQuad {
    c0: [f64; 2],
    cu: [f64; 2],
    cv: [f64; 2],
    cuu: [f64; 2],
    cvv: [f64; 2],
    cuv: [f64; 2],
}

impl TileScreenQuad {
    /// The one that gives at `p` what this gives at `p` + `d` (tile units).
    fn shifted(&self, d: [f64; 2]) -> Self {
        let [a, b] = d.map(|d| d / (EXTENT * 0.5 + SMOOTH_BUFFER));
        let each = |f: &dyn Fn(usize) -> f64| [f(0), f(1)];
        Self {
            c0: self.eval([EXTENT * 0.5 + d[0], EXTENT * 0.5 + d[1]]),
            cu: each(&|i| self.cu[i] + 2.0 * a * self.cuu[i] + b * self.cuv[i]),
            cv: each(&|i| self.cv[i] + 2.0 * b * self.cvv[i] + a * self.cuv[i]),
            ..*self
        }
    }

    #[inline(always)]
    pub(crate) fn eval(&self, p: [f64; 2]) -> [f64; 2] {
        const HALF: f64 = EXTENT * 0.5;
        const INV_SPAN: f64 = 1.0 / (EXTENT * 0.5 + SMOOTH_BUFFER);
        let u = (p[0] - HALF) * INV_SPAN;
        let v = (p[1] - HALF) * INV_SPAN;
        [
            self.c0[0] + u * (self.cu[0] + u * self.cuu[0] + v * self.cuv[0]) + v * (self.cv[0] + v * self.cvv[0]),
            self.c0[1] + u * (self.cu[1] + u * self.cuu[1] + v * self.cuv[1]) + v * (self.cv[1] + v * self.cvv[1]),
        ]
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum BucketKey {
    Geometry {
        layout: usize,
        crs: Option<u64>,
    },
    /// Geometry every pure globe camera builds alike while it is well inside the horizon
    /// (`Ctx::globe_bucket_fits`). Smooth tiles subdivide fills less.
    Globe {
        layout: usize,
        smooth: bool,
    },
    RoundedFill {
        layout: usize,
        crs: Option<u64>,
        meters: u64,
    },
    Symbol {
        layout: usize,
        #[cfg(feature = "scene-capture")]
        cells: bool,
        wrap: i32,
        pixel_ratio: u64,
        tiled: bool,
    },
}

/// A fill or line bucket with the bounds of its vertices, in tile units: [left, top, right, bottom].
pub(crate) trait GeometryBucket: 'static {
    fn bounds(&self) -> [f64; 4];
}

fn point_bounds<'a>(points: impl Iterator<Item = &'a [f64; 2]>) -> [f64; 4] {
    points.fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |[l, t, r, b], &[x, y]| {
        [l.min(x), t.min(y), r.max(x), b.max(y)]
    })
}

impl BucketKey {
    pub(crate) fn geometry(layer: &Layer, ctx: &Ctx) -> Self {
        Self::Geometry { layout: layer.bucket_id, crs: ctx.transform.crs_key() }
    }

    pub(crate) fn layout_group(&self) -> usize {
        match *self {
            Self::Geometry { layout, .. }
            | Self::Globe { layout, .. }
            | Self::RoundedFill { layout, .. }
            | Self::Symbol { layout, .. } => layout,
        }
    }
}

/// Camera-independent bucket data of one tile, by layout group. It lives as long as the tile's
/// data stays cached, so later renders of other views reuse it.
pub type TileBuckets = RefCell<HashMap<BucketKey, Rc<dyn std::any::Any>>>;

/// A tile's features for one style layer, with its clip mask.
pub struct TileFeatures<'a> {
    pub tile: RenderTile,
    pub mask: &'a Mask,
    pub layer: &'a mvt::Layer,
    /// Where `bucket_keyed` keeps its results; `None` builds them afresh.
    pub buckets: Option<&'a TileBuckets>,
}

fn geometry_type(ty: mvt::GeomType) -> ex::GeometryType {
    match ty {
        mvt::GeomType::Unknown => ex::GeometryType::Unknown,
        mvt::GeomType::Point => ex::GeometryType::Point,
        mvt::GeomType::LineString => ex::GeometryType::LineString,
        mvt::GeomType::Polygon => ex::GeometryType::Polygon,
    }
}

// A tile row is borrowed until a later paint or query needs it.
#[derive(Clone)]
pub(crate) struct HostShape<G> {
    pub(crate) geometry: G,
    pub(crate) ty: GeomType,
    pub(crate) scale: f64,
    pub(crate) tile: CanonicalTileId,
}
pub(crate) type StoredShape = HostShape<mvt::Geometry>;
impl StoredShape {
    pub(crate) fn input(&self) -> HostShape<&mvt::Geometry> {
        HostShape { geometry: &self.geometry, ty: self.ty, scale: self.scale, tile: self.tile }
    }
}
impl HostShape<&mvt::Geometry> {
    pub(crate) fn paths(
        &self,
    ) -> impl ExactSizeIterator<Item = impl ExactSizeIterator<Item = [f64; 2]> + Clone + DoubleEndedIterator> {
        let scale = self.scale;
        self.geometry.iter().map(move |line| line.iter().map(move |p| scale_point(p, scale)))
    }
    pub(crate) fn store(&self) -> StoredShape {
        let geometry = mvt::Geometry::Ready(self.geometry.iter().map(|l| l.iter().copied()).collect());
        HostShape { geometry, ty: self.ty, scale: self.scale, tile: self.tile }
    }
}
impl ex::spatial::SpatialEvaluator for HostShape<&mvt::Geometry> {
    fn within(&self, _: usize, target: &ex::spatial::WithinTarget) -> Result<bool, ex::spatial::SpatialError> {
        Ok(target.test(Some(geometry_type(self.ty)), self.tile, || self.paths()))
    }
    fn distance(&self, _: usize, target: &ex::spatial::DistanceTarget) -> Result<f64, ex::spatial::SpatialError> {
        target.measure(Some(geometry_type(self.ty)), self.tile, self.paths())
    }
}
impl BucketFeature {
    pub(crate) fn properties<'b>(
        &self,
        scan: &'b mut ex::plan::PropertyScan,
        state: Option<&ex::Object>,
    ) -> &'b [Value] {
        if let Some(g) = &self.spatial {
            // A feature without a state entry has an explicitly empty state.
            static EMPTY: std::sync::LazyLock<ex::Object> = std::sync::LazyLock::new(ex::Object::default);
            scan.evaluate_spatial(
                &self.feature,
                Some(state.unwrap_or_else(|| &EMPTY)),
                &ex::spatial::SpatialRow::new(self.index, &g.input()),
            )
            .expect("spatial row and feature state supplied")
        } else {
            scan.evaluate_with_state(&self.feature, state).expect("spatial paint retains bucket geometry")
        }
    }
    fn property(&self, p: &PropertyValue, ctx: ex::EvalContext) -> Value {
        if let Some(g) = &self.spatial {
            p.evaluate_spatial(&ctx, &ex::spatial::SpatialRow::new(self.index, &g.input()))
        } else {
            p.evaluate(&ctx)
        }
    }
}

impl TileFeatures<'_> {
    /// Circle and heatmap layers draw each vertex once in its owning tile.
    /// Round before testing ownership, just as for the full scaled geometry.
    fn points_in_tile(&self, index: usize) -> impl Iterator<Item = [f64; 2]> {
        let scale = EXTENT / self.layer.extent as f64;
        self.layer.features[index]
            .geometry
            .points()
            .iter()
            .map(move |p| scale_point(p, scale))
            .filter(|[x, y]| (0.0..EXTENT).contains(x) && (0.0..EXTENT).contains(y))
    }

    pub(crate) fn scaled_geometry(&self, index: usize) -> Vec<Vec<[f64; 2]>> {
        let scale = EXTENT / self.layer.extent as f64;
        self.layer.features[index]
            .geometry
            .iter()
            .map(|line| line.iter().map(|p| scale_point(p, scale)).collect())
            .collect()
    }

    /// Share the result across layers and renders. Only use inputs captured by
    /// the tile and key, including the layout group and any CRS dependency.
    pub fn bucket_keyed<T: 'static>(&self, key: BucketKey, build: impl FnOnce() -> T) -> Rc<T> {
        self.cached_bucket(key).unwrap_or_else(|| self.store_bucket(key, build()))
    }

    /// The layer's geometry for this camera, if cached. `step` is the longest edge whose bend the
    /// build checks, in tile units (see `Ctx::globe_bucket_fits`).
    fn cached_geometry<T: GeometryBucket>(&self, layer: &Layer, ctx: &Ctx, step: f64, smooth: bool) -> Option<Rc<T>> {
        if ctx.shares_globe_buckets(&self.tile)
            && let Some(bucket) = self.cached_bucket::<T>(BucketKey::Globe { layout: layer.bucket_id, smooth })
            && ctx.globe_bucket_fits(&self.tile, bucket.bounds(), step)
        {
            return Some(bucket);
        }
        self.cached_bucket(BucketKey::geometry(layer, ctx))
    }

    fn store_geometry<T: GeometryBucket>(&self, layer: &Layer, ctx: &Ctx, step: f64, smooth: bool, bucket: T) -> Rc<T> {
        let shared = ctx.shares_globe_buckets(&self.tile) && ctx.globe_bucket_fits(&self.tile, bucket.bounds(), step);
        let key =
            if shared { BucketKey::Globe { layout: layer.bucket_id, smooth } } else { BucketKey::geometry(layer, ctx) };
        self.store_bucket(key, bucket)
    }

    fn cached_bucket<T: 'static>(&self, key: BucketKey) -> Option<Rc<T>> {
        let bucket = self.buckets?.borrow().get(&key)?.clone().downcast::<T>().ok()?;
        #[cfg(test)]
        crate::cache_profile::record(|c| c.hits += 1);
        Some(bucket)
    }

    fn store_bucket<T: 'static>(&self, key: BucketKey, value: T) -> Rc<T> {
        let b = Rc::new(value);
        let Some(cache) = self.buckets else {
            #[cfg(test)]
            crate::cache_profile::record(|c| c.uncached += 1);
            return b;
        };
        #[cfg(test)]
        crate::cache_profile::record(|c| c.builds += 1);
        cache.borrow_mut().insert(key, b.clone());
        b
    }
}

/// The rotations (sin, cos) of `Transform::local_frame` on a grid over a tile, interpolated in
/// between: they vary slowly, and each costs two extra projections.
pub struct RotationGrid(Vec<(f64, f64)>);

impl RotationGrid {
    const N: usize = 8;

    /// At tile point `p` (tile units).
    pub fn at(&self, p: [f64; 2]) -> (f64, f64) {
        let n = Self::N;
        let g = |v: f64| (v / EXTENT * n as f64).clamp(0.0, n as f64 - 1e-9);
        let (gx, gy) = (g(p[0]), g(p[1]));
        let (i, j, fx, fy) = (gx as usize, gy as usize, gx.fract(), gy.fract());
        let at = |i: usize, j: usize| self.0[j * (n + 1) + i];
        let lerp = |k: fn((f64, f64)) -> f64| {
            (k(at(i, j)) * (1.0 - fx) + k(at(i + 1, j)) * fx) * (1.0 - fy)
                + (k(at(i, j + 1)) * (1.0 - fx) + k(at(i + 1, j + 1)) * fx) * fy
        };
        let (s, c) = (lerp(|r| r.0), lerp(|r| r.1));
        let len = (s * s + c * c).sqrt();
        if len > 0.0 { (s / len, c / len) } else { (0.0, 1.0) }
    }
}

#[derive(Default)]
struct Rounding {
    distance: f64,
    input: Vec<[f64; 2]>,
    output: Vec<[f64; 2]>,
}

/// Cap cached `edge_triangles` vertices + indices per fill bucket (~0.5 MiB worst case).
const EDGE_CACHE_MAX_ELEMENTS: usize = 65_536;

type EdgeCacheKey = (usize, i32, [u64; 2]);
type EdgeMesh = (Vec<[f64; 2]>, Vec<usize>);

/// Single-camera cache of `edge_triangles` meshes on a `FillBucket`.
/// Shifted when the camera only moves (`Warp::moved_from`), and cleared on any other change of
/// `Warp::screen_key`, so that pan/zoom never grows memory.
#[derive(Default)]
struct EdgeCache {
    screen_key: u64,
    elements: usize,
    entries: HashMap<EdgeCacheKey, EdgeMesh>,
    /// Of the camera of `screen_key`.
    frame: Option<crate::reproject::ScreenFrame>,
}

impl EdgeCache {
    /// Follow a camera that moved by `d` pixels. `fill-translate` can change in tile units meanwhile.
    fn shift(&mut self, d: [f64; 2], tr_key: [u64; 2]) {
        self.entries.retain(|k, _| k.2 == tr_key);
        self.elements = 0;
        for (points, triangles) in self.entries.values_mut() {
            self.elements += points.len() + triangles.len();
            for p in points {
                *p = [p[0] + d[0], p[1] + d[1]];
            }
        }
    }
}

/// A fill layer's polygons in one tile, triangulated (lazily on Mercator).
struct FillBucket {
    bounds: [f64; 4],
    features: Vec<BucketFeature>,
    groups: Vec<(usize, std::ops::Range<usize>)>,
    polygons: Vec<FillPolygon>,
    points: Vec<[f64; 2]>,
    /// The points in the CRS of the bucket's key, from `FillPolygon::crs` for each polygon that is
    /// not drawn from `edge_cache`. Empty for a tile that has a cheaper stand-in for the projection.
    crs: CrsOffsets,
    ring_lens: Vec<usize>,
    /// Indices are relative to each polygon's slice of points.
    triangles: RefCell<Vec<usize>>,
    /// Directed outline of each polygon's triangles (see `triangle_outline`).
    outline: RefCell<Vec<[u32; 2]>>,
    /// Screen-space `edge_triangles` meshes for the current camera.
    edge_cache: RefCell<EdgeCache>,
}

#[cfg(test)]
pub(crate) fn cache_bytes(bucket: &dyn std::any::Any) -> usize {
    use crate::cache_profile::bytes;
    if let Some(b) = bucket.downcast_ref::<FillBucket>() {
        bytes(&b.features)
            + bytes(&b.groups)
            + bytes(&b.polygons)
            + bytes(&b.points)
            + b.crs.cache_bytes()
            + bytes(&b.ring_lens)
            + bytes(&b.triangles.borrow())
            + bytes(&b.outline.borrow())
            + b.edge_cache.borrow().entries.values().map(|(p, i)| bytes(p) + bytes(i)).sum::<usize>()
    } else if let Some(b) = bucket.downcast_ref::<crate::symbol::layout::SymbolBucket>() {
        bytes(&b.features)
            + bytes(&b.instances)
            + bytes(&b.text)
            + bytes(&b.icon)
            + bytes(&b.line_vertices)
            + b.quads.cache_bytes()
    } else {
        line::cache_bytes(bucket)
    }
}

/// Fast path for a simple strictly convex single ring with at least 4 distinct vertices and small
/// integer coordinates: emits its oriented boundary directly, matching `triangle_outline` of
/// `earcut` without running `earcut` or sorting edges. Triangles (`m == 3`) skip scanning so
/// `Setup::runs` draws them directly.
fn convex_ring_outline(points: &[[f64; 2]], out: &mut Vec<[u32; 2]>) -> bool {
    const LIMIT: f64 = (1 << 24) as f64;
    let m = if points.len() >= 2 && points[0] == points[points.len() - 1] { points.len() - 1 } else { points.len() };
    if !(4..=(1 << 31)).contains(&m) || !points[..m].iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
        return false;
    }
    let mut sign = 0.0f64;
    let mut first_dx = 0i8;
    let mut prev_dx = 0i8;
    let mut dx_flips = 0u32;
    for i in 0..m {
        let a = points[i];
        let b = points[(i + 1) % m];
        let c = points[(i + 2) % m];
        let cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
        if cross == 0.0 {
            return false;
        }
        if sign == 0.0 {
            sign = cross;
        } else if (cross > 0.0) != (sign > 0.0) {
            return false;
        }
        let dx = if b[0] > a[0] {
            1
        } else if b[0] < a[0] {
            -1
        } else {
            0
        };
        if dx != 0 {
            if first_dx == 0 {
                first_dx = dx;
            } else if dx != prev_dx {
                dx_flips += 1;
                if dx_flips > 2 {
                    return false;
                }
            }
            prev_dx = dx;
        }
    }
    if first_dx != 0 && prev_dx != first_dx {
        dx_flips += 1;
    }
    if dx_flips > 2 {
        return false;
    }
    if sign > 0.0 {
        for i in 0..m {
            out.push([i as u32, ((i + 1) % m) as u32]);
        }
    } else {
        for i in 0..m {
            out.push([((i + 1) % m) as u32, i as u32]);
        }
    }
    true
}

/// The edges left when a polygon's triangles, all turned the same way, cancel the edges they
/// share: the triangles cover what these edges wind around. Pushes nothing if a triangle has no
/// area or the coordinates are not small integers (the signs here must be exact).
fn triangle_outline(points: &[[f64; 2]], triangles: &[usize], out: &mut Vec<[u32; 2]>, edges: &mut Vec<u64>) {
    const LIMIT: f64 = (1 << 24) as f64;
    if points.len() > (1 << 31) || !points.iter().flatten().all(|v| v.fract() == 0.0 && v.abs() < LIMIT) {
        return;
    }
    edges.clear();
    for t in triangles.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|i| points[i]);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area == 0.0 {
            return;
        }
        let t = if area < 0.0 { [t[0], t[2], t[1]] } else { *t };
        for k in 0..3 {
            let (i, j) = (t[k], t[(k + 1) % 3]);
            // Sort by the unordered pair of vertex indices, keeping direction in the low bit.
            // Coincident edges with distinct indices cancel later at the same scanline cut.
            edges.push(((i.min(j) as u64) << 32) | ((i.max(j) as u64) << 1) | u64::from(i > j));
        }
    }
    edges.sort_unstable();
    for group in edges.chunk_by(|a, b| a >> 1 == b >> 1) {
        let net: i32 = group.iter().map(|e| if e & 1 == 0 { 1 } else { -1 }).sum();
        let (i, j) = ((group[0] >> 32) as u32, (group[0] as u32) >> 1);
        for _ in 0..net.abs() {
            out.push(if net > 0 { [i, j] } else { [j, i] });
        }
    }
}

struct FillPolygon {
    points: std::ops::Range<usize>,
    /// Where `points` start in `FillBucket::crs`.
    crs: u32,
    ring_lens: std::ops::Range<usize>,
    triangles: std::cell::OnceCell<std::ops::Range<usize>>,
    outline: std::cell::OnceCell<std::ops::Range<usize>>,
    /// Around the points, in tile units: [left, top, right, bottom].
    bounds: [f32; 4],
    /// Whether a ring leaves the projected output's map (e.g. through an azimuthal projection's
    /// antipode, which spreads over its outline): triangles cannot follow the edge there, so the
    /// polygon is triangulated on screen instead, along the edge (`Warp::project_screen`).
    edge: bool,
    /// Only an outline certified intact during subdivision can use just the ring vertices.
    /// A later `boundary_lazy` scan can cache edges that reference new midpoints.
    ring_outline: bool,
    /// The projected rings bound the projected polygon: `outline` is their edges, and `triangles`
    /// come from the rings in the CRS, only when something needs them.
    rings: bool,
}

/// The edges of `rings` as a boundary for `raster::Scan`, if the area between them projects to the
/// area between their projections (`crs`). The projections are one-to-one, so a ring that stays on
/// the map without a jump keeps its inside there as long as it keeps its direction: around a
/// singularity (e.g. the antipode of an azimuthal projection) it turns over.
fn projected_ring_outline(
    points: &[[f64; 2]],
    crs: &[[f64; 2]],
    ring_lens: &[usize],
    straight: impl Fn(usize, usize) -> bool,
    out: &mut Vec<[u32; 2]>,
) -> bool {
    let base = out.len();
    let mut start = 0;
    for (k, &len) in ring_lens.iter().enumerate() {
        let (ring, end) = (start..start + len, start + len);
        let area = signed_area(&points[ring.clone()]);
        // The CRS's y axis points up.
        let ok = area * signed_area(&crs[ring.clone()]) < 0.0
            && ring.clone().all(|i| {
                let j = if i + 1 == end { start } else { i + 1 };
                if points[i] == points[j] {
                    return true;
                }
                out.push(if (area > 0.0) == (k == 0) { [i as u32, j as u32] } else { [j as u32, i as u32] });
                straight(i, j)
            });
        if !ok {
            out.truncate(base);
            return false;
        }
        start = end;
    }
    true
}

impl FillPolygon {
    fn bounds_of(points: &[[f64; 2]]) -> [f32; 4] {
        let mut bounds = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for &[x, y] in points {
            bounds[0] = bounds[0].min(x);
            bounds[1] = bounds[1].min(y);
            bounds[2] = bounds[2].max(x);
            bounds[3] = bounds[3].max(y);
        }
        // Round outwards even when a tile coordinate is beyond exact f32 integers.
        let [l, t, r, b] = bounds.map(|v| v as f32);
        [l.next_down(), t.next_down(), r.next_up(), b.next_up()]
    }

    /// Whether an affine `to_screen` puts every point off one side of `clip` (`outside_clip`).
    fn off_screen(&self, to_screen: &impl Fn([f64; 2]) -> [f64; 2], clip: [usize; 4], north_up: bool) -> bool {
        let [l, t, r, b] = self.bounds.map(f64::from);
        // North-up Mercator keeps both axes independent, including translation.
        // Opposite corners give the same four extrema with the same rounding.
        if north_up {
            return outside_clip(&[[l, t], [r, b]].map(to_screen), clip);
        }
        outside_clip(&[[l, t], [r, t], [r, b], [l, b]].map(to_screen), clip)
    }

    fn off_screen_padded(&self, to_screen: &impl Fn([f64; 2]) -> [f64; 2], clip: [usize; 4], pad: f64) -> bool {
        let [l, t, r, b] = self.bounds.map(f64::from);
        outside_clip_padded(&[[l, t], [r, t], [r, b], [l, b]].map(to_screen), clip, pad)
    }

    fn triangulate<'a>(
        points: &[[f64; 2]],
        ring_lens: &[usize],
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<usize>,
        indices: &'a mut Vec<usize>,
    ) -> &'a [usize] {
        if ring_lens.len() == 1 {
            let m = points.len() - usize::from(points.len() >= 2 && points.first() == points.last());
            if m < 3 {
                return &[];
            }
            if m == 3 {
                return &[0, 1, 2];
            }
        }
        holes.clear();
        let mut offset = 0;
        for (k, &len) in ring_lens.iter().enumerate() {
            if k != 0 {
                holes.push(offset);
            }
            offset += len;
        }
        indices.clear();
        earcut.get_or_insert_with(earcut::Earcut::new).earcut_slice(points, holes, indices);
        indices
    }

    /// Ensure this polygon's triangulation is populated in `storage`.
    fn ensure_triangles<'a>(
        &self,
        points: &[[f64; 2]],
        ring_lens: &[usize],
        storage: &'a mut Vec<usize>,
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<usize>,
        indices: &mut Vec<usize>,
    ) -> &'a [usize] {
        let range = self.triangles.get_or_init(|| {
            let start = storage.len();
            storage.extend_from_slice(Self::triangulate(points, ring_lens, earcut, holes, indices));
            start..storage.len()
        });
        &storage[range.clone()]
    }

    // Build only on the first visible, solid draw. Un-triangulated single strictly convex
    // Mercator rings emit their oriented boundary directly without calling `earcut` or sorting edges.
    #[allow(clippy::too_many_arguments)]
    fn boundary_lazy<'a>(
        &self,
        points: &[[f64; 2]],
        ring_lens: &[usize],
        storage: &'a mut Vec<[u32; 2]>,
        triangles_storage: &mut Vec<usize>,
        earcut: &mut Option<earcut::Earcut<f64>>,
        holes: &mut Vec<usize>,
        indices: &mut Vec<usize>,
        edges: &mut Vec<u64>,
    ) -> Option<&'a [[u32; 2]]> {
        let range = self.outline.get_or_init(|| {
            let start = storage.len();
            if self.triangles.get().is_none() && ring_lens.len() == 1 {
                let m = if points.len() >= 2 && points[0] == points[points.len() - 1] {
                    points.len() - 1
                } else {
                    points.len()
                };
                if m <= 3 {
                    return start..start;
                }
                if convex_ring_outline(points, storage) {
                    return start..storage.len();
                }
            }
            // A solid scan reuses the outline. Keep Mercator indices in scratch
            // until a pattern or triangle fallback actually needs them.
            if let Some(range) = self.triangles.get() {
                let tris = &triangles_storage[range.clone()];
                if tris.len() > 3 {
                    triangle_outline(points, tris, storage, edges);
                }
            } else {
                let tris = Self::triangulate(points, ring_lens, earcut, holes, indices);
                if tris.len() > 3 {
                    triangle_outline(points, tris, storage, edges);
                }
                if start == storage.len() {
                    let base = triangles_storage.len();
                    triangles_storage.extend_from_slice(tris);
                    let _ = self.triangles.set(base..triangles_storage.len());
                }
            }
            start..storage.len()
        });
        (!range.is_empty()).then(|| &storage[range.clone()])
    }

    // Build only on the first visible, solid, non-projected draw. A lone
    // triangle already draws one run per row and needs no outline.
    #[cfg(test)]
    fn boundary<'a>(
        &self,
        points: &[[f64; 2]],
        triangles: &[usize],
        storage: &'a mut Vec<[u32; 2]>,
        edges: &mut Vec<u64>,
    ) -> Option<&'a [[u32; 2]]> {
        if triangles.len() <= 3 {
            return None;
        }
        let range = self.outline.get_or_init(|| {
            let start = storage.len();
            triangle_outline(points, triangles, storage, edges);
            start..storage.len()
        });
        (!range.is_empty()).then(|| &storage[range.clone()])
    }
}

impl GeometryBucket for FillBucket {
    fn bounds(&self) -> [f64; 4] {
        self.bounds
    }
}

impl FillBucket {
    /// The first `n` points of a polygon in the CRS.
    fn polygon_crs(&self, polygon: &FillPolygon, n: usize) -> impl Iterator<Item = [f64; 2]> + '_ {
        let start = polygon.crs as usize;
        self.crs.iter(start..start + n)
    }

    /// The camera that can draw from `crs`: the points are of the tile's copy on the map.
    fn crs_warp<'a>(&self, ctx: &Ctx<'a>, tile: &RenderTile, tr: [f64; 2]) -> Option<&'a crate::reproject::Warp> {
        let on_map = |w: &&crate::reproject::Warp| w.tile_wrap(tile) == tile.wrap as f64;
        ctx.transform.warp().filter(|_| self.crs.len() > 0 && tr == [0.0; 2]).filter(on_map)
    }

    fn new(layer: &Layer, ctx: &Ctx, tf: &TileFeatures, meters: f64) -> Self {
        let mut rounding = (meters > 0.)
            .then(|| Rounding { distance: rounded::tile_units(meters, tf.tile.canonical), ..Default::default() });
        let features = ctx.bucket_features(layer, tf, Some("fill-sort-key"));
        let mut rings = BucketPaths::default();
        let mut earcut: Option<earcut::Earcut<f64>> = None;
        let mut holes = Vec::new();
        let mut groups = Vec::new();
        let mut polygons = Vec::new();
        let mut points = Vec::new();
        let mut ring_lens = Vec::new();
        let mut crs = Vec::new();
        let mut bucket_crs = CrsOffsets::default();
        let mut checked = CheckedEdges::default();
        let mut triangles = Vec::new();
        let mut indices = Vec::new();
        let mut outline_storage = Vec::new();
        let mut outline_edges = Vec::new();
        let projection = ctx.tile_to_crs(&tf.tile, Granularity::Fill);
        // A fitted cubic has different curvature. Keep its ordinary midpoint test.
        let ortho = ctx.transform.warp().and_then(|warp| {
            let (radius, _) = warp.orthographic_sphere()?;
            ctx.tile_cubic(warp, &tf.tile).is_none().then(|| OrthoBend::new(tf.tile.canonical.z, radius))
        });
        // Every polygon in the bucket shares the same buffered tile.
        let smooth = projection.is_some() && !features.is_empty() && ctx.smooth_tile(&tf.tile);
        let flat = smooth && ctx.flat_tile(&tf.tile);
        let globe = ctx.transform.warp().filter(|w| w.is_globe());
        let keep_crs = projection.is_some() && globe.is_none() && !smooth;
        let one_to_one = keep_crs && ctx.transform.warp().is_some_and(|w| w.one_to_one());
        let pure_globe = globe.is_some_and(|w| w.globeness() >= 0.9999);
        let tile = tf.tile.canonical;
        let north = tile.y == 0 && globe.and_then(|w| w.north_pole()).is_some();
        let south = tile.y == (1u32 << tile.z) - 1 && globe.and_then(|w| w.south_pole()).is_some();
        // The other projections' polar caps, for tiles that touch Mercator's edge.
        let capped = ctx
            .transform
            .warp()
            .filter(|w| !w.is_globe() && (tile.y == 0 || tile.y == (1u32 << tile.z) - 1))
            .map(|w| (w, ctx.tile_to_world(&tf.tile), ctx.transform.world_size));
        for (i, f) in features.iter().enumerate() {
            if f.ty == GeomType::Point {
                continue;
            }
            rings.load_with_rounding(ctx, tf, f, rounding.as_mut(), Granularity::Fill);
            let first = polygons.len();
            // Fast path: most features (e.g. buildings) are a single ring and need no hole classification.
            let single = [0usize];
            let classified = if rings.iter().len() == 1 { Vec::new() } else { classify_paths(rings.iter(), 500) };
            let poly_count = if rings.iter().len() == 1 { 1 } else { classified.len() };
            for pi in 0..poly_count {
                let polygon: &[usize] = if rings.iter().len() == 1 { &single } else { &classified[pi] };
                let start = points.len();
                let ring_start = ring_lens.len();
                holes.clear();
                // Rings bring the points projected to test their bends.
                crs.clear();
                for (k, &j) in polygon.iter().enumerate() {
                    if k != 0 {
                        holes.push(points.len() - start);
                    }
                    let ring = rings.path(j);
                    ring_lens.push(ring.len());
                    points.extend_from_slice(ring);
                    crs.extend_from_slice(rings.path_crs(j));
                }
                if projection.is_none() {
                    // Defer Mercator triangulation until a polygon is actually drawn on screen.
                    polygons.push(FillPolygon {
                        crs: 0,
                        bounds: FillPolygon::bounds_of(&points[start..]),
                        outline: Default::default(),
                        points: start..points.len(),
                        ring_lens: ring_start..ring_lens.len(),
                        triangles: Default::default(),
                        edge: false,
                        ring_outline: false,
                        rings: false,
                    });
                    continue;
                }
                // An off-map ring vertex already forces the slow tile check below to
                // select edge_triangles. That path retriangulates the clipped rings in
                // screen space. Keep tile triangles where they can supply a polar cap.
                if projection.is_some() && !smooth {
                    crs.resize(points.len() - start, UNPROJECTED);
                }
                let off_map = projection.as_ref().is_some_and(|(project, _, _)| {
                    !smooth
                        && crs.iter_mut().zip(&points[start..]).any(|(q, &p)| {
                            if *q == UNPROJECTED {
                                *q = project(p);
                            }
                            !q[0].is_finite()
                        })
                });
                // One mesh with the cap, so that no seam shows between them.
                let has_cap = capped.as_ref().is_some_and(|(warp, to_world, ws)| {
                    let mut at = start;
                    let rings: Vec<Vec<[f64; 2]>> = ring_lens[ring_start..]
                        .iter()
                        .map(|&len| {
                            at += len;
                            points[at - len..at].iter().map(|&p| to_world(p).map(|v| v / ws)).collect()
                        })
                        .collect();
                    !warp.polar_caps(&rings).is_empty()
                });
                if has_cap
                    || off_map
                        && !(north
                            && (points[start..].iter().filter(|p| p[1] <= 0.0).count() >= 2
                                || points[start..].iter().any(|p| p[1] < 0.0)))
                        && !(south
                            && (points[start..].iter().filter(|p| p[1] >= EXTENT).count() >= 2
                                || points[start..].iter().any(|p| p[1] > EXTENT)))
                {
                    let tri_cell = std::cell::OnceCell::new();
                    let _ = tri_cell.set(triangles.len()..triangles.len());
                    polygons.push(FillPolygon {
                        crs: 0,
                        bounds: FillPolygon::bounds_of(&points[start..]),
                        outline: Default::default(),
                        points: start..points.len(),
                        ring_lens: ring_start..ring_lens.len(),
                        triangles: tri_cell,
                        edge: true,
                        ring_outline: false,
                        rings: false,
                    });
                    continue;
                }
                if one_to_one
                    && !off_map
                    && let Some((project, ..)) = &projection
                {
                    let (local, ol_start) = (&points[start..], outline_storage.len());
                    let straight = |i: usize, j: usize| {
                        let (a, b) = (local[i], local[j]);
                        ortho.as_ref().is_some_and(|o| o.straight(a, b, crs[i], crs[j]))
                            || !bent(project, a, b, crs[i], crs[j], 0.0)
                    };
                    if projected_ring_outline(local, &crs, &ring_lens[ring_start..], straight, &mut outline_storage) {
                        let crs_start = bucket_crs.len() as u32;
                        crs.iter().for_each(|&q| bucket_crs.push(q));
                        polygons.push(FillPolygon {
                            crs: crs_start,
                            bounds: FillPolygon::bounds_of(local),
                            outline: std::cell::OnceCell::from(ol_start..outline_storage.len()),
                            points: start..points.len(),
                            ring_lens: ring_start..ring_lens.len(),
                            triangles: Default::default(),
                            edge: false,
                            ring_outline: false,
                            rings: true,
                        });
                        continue;
                    }
                }
                indices.clear();
                earcut.get_or_insert_with(earcut::Earcut::new).earcut_slice(&points[start..], &holes, &mut indices);
                let mut edge = false;
                let pre_outline = std::cell::OnceCell::new();
                if let Some((project, tol, split)) = &projection {
                    let ring_end = points.len();
                    let clip_z0 = pure_globe
                        && tile.z == 0
                        && points[start..ring_end].iter().any(|q| q[0] < 0.0 || q[0] > EXTENT);
                    let ol_start = outline_storage.len();
                    if pure_globe && !off_map && !clip_z0 && indices.len() > 3 {
                        triangle_outline(&points[start..ring_end], &indices, &mut outline_storage, &mut outline_edges);
                    }
                    // Subdivision appends vertices after the rings. Keep indices local.
                    // On a globe's grid a ring's segments stay whole (none is over a cell's
                    // diagonal), and the triangles inside need be no finer than elsewhere.
                    let step = match *split {
                        Split::Even(step) => step,
                        Split::Grid { .. } => ctx.globe_fill_step(&tf.tile),
                    };
                    let near = |p: &[f64; 2]| p.iter().all(|v| (-SMOOTH_BUFFER..=EXTENT + SMOOTH_BUFFER).contains(v));
                    let step2 = step * step;
                    let local_pre = &points[start..];
                    let flat_polygon = flat
                        && !off_map
                        && tol.is_finite()
                        && local_pre.iter().all(near)
                        && indices.as_chunks::<3>().0.iter().all(|&[a, b, c]| {
                            let short = |i: usize, j: usize| {
                                let (p, q) = (local_pre[i], local_pre[j]);
                                (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) <= step2
                            };
                            short(a, b) && short(b, c) && short(c, a)
                        });
                    let mut boundary_intact = !outline_storage[ol_start..].is_empty();
                    if !flat_polygon {
                        let step_world = step / (EXTENT * (1u64 << tile.z) as f64);
                        let safe_r2 = if tol.is_infinite() {
                            globe.map_or(0.0, |w| w.globe_safe_radius_sq(step_world))
                        } else {
                            0.0
                        };
                        let (sub_indices, intact) = subdivide(
                            &mut points,
                            start,
                            &indices,
                            step,
                            *tol,
                            safe_r2,
                            project,
                            off_map.then_some((north, south)),
                            &mut crs,
                            &outline_storage[ol_start..],
                        );
                        indices = sub_indices;
                        boundary_intact = intact;
                        let local = &points[start..];
                        // Only skip checks inside the area sampled by `Ctx::smooth_tile`.
                        if off_map {
                            edge = true;
                        } else if smooth && local.iter().all(near) {
                            edge = bent_short_edge(local, &indices, project);
                        } else {
                            // Fill any vertices that `subdivide` did not need to project.
                            crs.resize(local.len(), [f64::INFINITY; 2]);
                            for (c, &p) in crs.iter_mut().zip(local) {
                                if c[0] == f64::INFINITY {
                                    *c = project(p);
                                }
                            }
                            // On a pure globe, any subdivided edge (`<= step_world <= 45°`) with both
                            // endpoints inside `safe_r2` cannot cross the horizon or bend by > 25%.
                            let skip_interior_bend = safe_r2 > 0.0 && step_world <= 0.125;
                            let ortho = ortho.as_ref().filter(|_| local.iter().all(near));
                            checked.reset(indices.len());
                            edge = crs.iter().any(|p| !p[0].is_finite())
                                || indices.as_chunks::<3>().0.iter().any(|t| {
                                    (0..3).any(|i| {
                                        let (a, b) = (t[i], t[(i + 1) % 3]);
                                        if skip_interior_bend
                                            && crs[a][0] * crs[a][0] + crs[a][1] * crs[a][1] < safe_r2
                                            && crs[b][0] * crs[b][0] + crs[b][1] * crs[b][1] < safe_r2
                                        {
                                            return false;
                                        }
                                        // Both endpoints are finite. A hidden midpoint also
                                        // yields false in bent. The fold check below still runs.
                                        if ortho.is_some_and(|o| o.straight(local[a], local[b], crs[a], crs[b])) {
                                            return false;
                                        }
                                        checked.test(a, b, || bent(project, local[a], local[b], crs[a], crs[b], 0.0))
                                    })
                                })
                                || globe.is_none() && folded(&crs, &indices);
                        }
                    }
                    if !edge && boundary_intact {
                        let _ = pre_outline.set(ol_start..outline_storage.len());
                    } else {
                        outline_storage.truncate(ol_start);
                    }
                }
                let crs_start = bucket_crs.len() as u32;
                if let Some((project, ..)) = projection.as_ref().filter(|_| keep_crs && !edge) {
                    crs.resize(points.len() - start, UNPROJECTED);
                    for (&q, &p) in crs.iter().zip(&points[start..]) {
                        bucket_crs.push(if q == UNPROJECTED { project(p) } else { q });
                    }
                }
                let tri_start = triangles.len();
                triangles.extend_from_slice(&indices);
                let tri_cell = std::cell::OnceCell::new();
                let _ = tri_cell.set(tri_start..triangles.len());
                polygons.push(FillPolygon {
                    crs: crs_start,
                    bounds: FillPolygon::bounds_of(&points[start..]),
                    ring_outline: pre_outline.get().is_some(),
                    rings: false,
                    outline: pre_outline,
                    points: start..points.len(),
                    ring_lens: ring_start..ring_lens.len(),
                    triangles: tri_cell,
                    edge,
                });
            }
            groups.push((i, first..polygons.len()));
        }
        // Buckets outlive the build, often for many renders. Drop the growth slack, and the
        // features themselves when drawing reads only constants from the first one.
        let (mut features, mut groups, mut polygons) = (features, groups, polygons);
        if !ctx.keeps_bucket_features(layer)
            && let Some(&(first, _)) = groups.first()
        {
            features.swap(0, first);
            features.truncate(1);
            groups = vec![(0, 0..polygons.len())];
        }
        features.shrink_to_fit();
        groups.shrink_to_fit();
        polygons.shrink_to_fit();
        points.shrink_to_fit();
        bucket_crs.shrink_to_fit();
        ring_lens.shrink_to_fit();
        triangles.shrink_to_fit();
        outline_storage.shrink_to_fit();
        Self {
            features,
            groups,
            polygons,
            bounds: point_bounds(points.iter()),
            points,
            crs: bucket_crs,
            ring_lens,
            triangles: RefCell::new(triangles),
            outline: RefCell::new(outline_storage),
            edge_cache: Default::default(),
        }
    }
}

/// Feature metadata for bucket building. Only spatial expressions need owned geometry here.
#[derive(Clone)]
pub struct BucketFeature {
    pub(crate) spatial: Option<Box<StoredShape>>,
    pub feature: ex::Feature,
    /// Original feature ID (preserving 64-bit MVT integers and exact promoted strings) for `feature-state`.
    pub id: Option<mvt::FeatureId>,
    pub ty: GeomType,
    pub sort_key: f64,
    /// Index of the feature in its source layer.
    pub index: usize,
}

impl<'a> Ctx<'a> {
    pub fn new(transform: &'a Transform, images: &'a crate::sprite::ImageMap) -> Self {
        Self {
            transform,
            text_quality: TextQuality::GlJs,
            images,
            #[cfg(feature = "font-faces")]
            script_check: &crate::symbol::is_supported_script,
            global_state: None,
            feature_states: None,
            masks: RefCell::new(HashMap::default()),
            tiles_inside: RefCell::new(HashMap::default()),
            dems: RefCell::new(HashMap::default()),
            rotations: RefCell::default(),
            filter_matches: RefCell::default(),
            smooth_tiles: RefCell::default(),
            cubics: RefCell::default(),
            bucket_inputs: None,
            queryable: false,
            #[cfg(feature = "scene-capture")]
            cells: None,
            paint_transitions: None,
        }
    }

    pub(crate) fn with_bucket_inputs(mut self, groups: &'a HashMap<usize, BucketInputs>, queryable: bool) -> Self {
        self.bucket_inputs = Some(groups);
        self.queryable = queryable;
        self
    }

    pub(crate) fn with_paint_transitions(
        mut self,
        paint_transitions: Option<&'a crate::transition::PaintTransitions>,
    ) -> Self {
        self.paint_transitions = paint_transitions;
        self
    }

    pub(crate) fn has_paint_transition(&self, layer_index: usize) -> bool {
        self.paint_transitions.is_some_and(|pt| pt.has_layer(layer_index))
    }

    pub(crate) fn has_paint_transition_key(&self, layer_index: usize, key: ex::style::Paint) -> bool {
        self.paint_transitions.is_some_and(|pt| pt.get(layer_index, key).is_some())
    }

    pub(crate) fn is_paint_transition_unset(&self, layer_index: usize, key: ex::style::Paint) -> bool {
        self.paint_transitions.is_some_and(|pt| pt.is_unset(layer_index, key))
    }

    /// Whether buckets of the layer's layout group need every feature at draw time.
    /// Without the table (tests and one-off contexts), keep them all.
    pub(crate) fn keeps_bucket_features(&self, layer: &Layer) -> bool {
        self.queryable || self.bucket_inputs.and_then(|b| b.get(&layer.bucket_id)).is_none_or(BucketInputs::per_feature)
    }

    pub(crate) fn with_state(
        mut self,
        global_state: Option<&'a ex::GlobalState>,
        feature_states: Option<&'a FeatureStates>,
    ) -> Self {
        self.global_state = global_state;
        self.feature_states = feature_states.filter(|s| !s.is_empty());
        self
    }

    pub(crate) fn eval_environment(&self, zoom: f64) -> ex::Environment<'a> {
        #[cfg(feature = "font-faces")]
        let check = self.script_check;
        #[cfg(not(feature = "font-faces"))]
        let check = &crate::symbol::is_supported_script;
        let env = ex::Environment::at_zoom(zoom).with_bearing(self.transform.bearing_deg).with_supported_script(check);
        match self.global_state {
            Some(state) => env.with_global_state(state.clone()),
            None => env,
        }
    }

    pub(crate) fn eval_context(&self, zoom: f64) -> ex::EvalContext<'a> {
        self.eval_environment(zoom).context()
    }

    pub(crate) fn layer_feature_states(
        &self,
        layer: &Layer,
    ) -> Option<&'a HashMap<String, std::sync::Arc<ex::Object>>> {
        let source = layer.source()?;
        self.feature_states?.get(source)?.map_for(layer.source_layer())
    }

    pub(crate) fn feature_state(&self, layer: &Layer, f: &BucketFeature) -> Option<&'a ex::Object> {
        let states = self.layer_feature_states(layer)?;
        let id = f.id.as_ref()?.state_key();
        states.get(id.as_ref()).map(std::sync::Arc::as_ref)
    }

    fn tile_smooth_entry(&self, tile: &RenderTile) -> (TileSmooth, Option<TileScreenQuad>) {
        *self.smooth_tiles.borrow_mut().entry(*tile).or_insert_with(|| {
            self.transform.warp().map_or((TileSmooth::Rough, None), |warp| Self::grid_smoothness(warp, tile))
        })
    }

    pub(crate) fn smooth_tile(&self, tile: &RenderTile) -> bool {
        self.tile_smooth_entry(tile).0 != TileSmooth::Rough
    }

    fn flat_tile(&self, tile: &RenderTile) -> bool {
        self.tile_smooth_entry(tile).0 == TileSmooth::Flat
    }

    pub(crate) fn tile_screen_quad(&self, tile: &RenderTile) -> Option<TileScreenQuad> {
        self.tile_smooth_entry(tile).1
    }

    /// Estimate smoothness across the buffered tile. Sample chords twice as long as
    /// PROJECTED_SEGMENT and allow 1/16 relative midpoint deviation (1/4 in bent).
    /// Known projection joins and failed samples keep the per-polygon checks.
    /// Additionally classify non-globe tiles as `Flat` when all coarse grid chords
    /// across the buffered tile stay within `tol / 8` of their midpoints, and fit a
    /// screen-space quadratic when certified to within 0.005 device pixels across the grid.
    #[cfg(test)]
    fn grid_is_smooth(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> bool {
        Self::grid_smoothness(warp, tile).0 != TileSmooth::Rough
    }

    /// The projection at a grid over the tile and its buffer, if it is smooth there.
    fn smooth_grid(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> Option<SmoothGrid> {
        let project = Self::tile_projector(warp, tile);
        // The grid can miss a jump at a latitude band boundary, even for very short edges.
        let id = tile.canonical;
        let ntiles = (1u64 << id.z) as f64;
        let pad = SMOOTH_BUFFER / EXTENT;
        let y = id.y as f64;
        if warp.crosses_latitude_join((y - pad) / ntiles, (y + 1.0 + pad) / ntiles) {
            return None;
        }
        let n = SMOOTH_GRID;
        let step = (EXTENT + 2.0 * SMOOTH_BUFFER) / n as f64;
        let at = |i: usize, j: usize| [i as f64 * step - SMOOTH_BUFFER, j as f64 * step - SMOOTH_BUFFER];
        let build = || {
            let grid: Vec<[f64; 2]> = (0..(n + 1) * (n + 1)).map(|k| project(at(k % (n + 1), k / (n + 1)))).collect();
            if grid.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                return None;
            }
            let straight = |(i0, j0): (usize, usize), (i1, j1): (usize, usize)| {
                let (a, b) = (grid[j0 * (n + 1) + i0], grid[j1 * (n + 1) + i1]);
                let [x0, y0] = at(i0, j0);
                let [x1, y1] = at(i1, j1);
                let m = project([(x0 + x1) / 2.0, (y0 + y1) / 2.0]);
                let d = [(a[0] + b[0]) / 2.0 - m[0], (a[1] + b[1]) / 2.0 - m[1]];
                let len2 = (b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2);
                len2 > 0.0 && 256.0 * (d[0] * d[0] + d[1] * d[1]) <= len2
            };
            let is_smooth = (0..=n)
                .all(|j| (0..n).all(|i| straight((i, j), (i + 1, j)) && straight((j, i), (j, i + 1))))
                && (0..n).all(|j| (0..n).all(|i| straight((i, j), (i + 1, j + 1))));
            if !is_smooth {
                return None;
            }
            let cubic = Rc::new(Cubic::fit(&grid));
            Some(Rc::new((grid.into_boxed_slice(), cubic)))
        };
        if warp.is_globe() { build() } else { warp.grids.get(id, build) }
    }

    fn grid_smoothness(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> (TileSmooth, Option<TileScreenQuad>) {
        let Some(entry) = Self::smooth_grid(warp, tile) else {
            return (TileSmooth::Rough, None);
        };
        let grid = &entry.0;
        let id = tile.canonical;
        let ntiles = (1u64 << id.z) as f64;
        let n = SMOOTH_GRID;
        if warp.is_globe() || id.z == 0 {
            return (TileSmooth::Smooth, None);
        }
        let tol = warp.css_pixel(tile.overscaled_z as f64) * BEND_PX;
        let flat_lim2 = (tol * 0.125).powi(2);
        let grid_mid_ok = |(i0, j0): (usize, usize), (i1, j1): (usize, usize)| {
            let a = grid[j0 * (n + 1) + i0];
            let b = grid[j1 * (n + 1) + i1];
            let m = grid[((j0 + j1) / 2) * (n + 1) + (i0 + i1) / 2];
            let dx = (a[0] + b[0]) * 0.5 - m[0];
            let dy = (a[1] + b[1]) * 0.5 - m[1];
            dx * dx + dy * dy <= flat_lim2
        };
        let mut is_flat = true;
        for span in [24usize, 12, 6, 2] {
            let mut j = 0;
            while j <= n && is_flat {
                let mut i = 0;
                while i <= n && is_flat {
                    if i + span <= n && !grid_mid_ok((i, j), (i + span, j)) {
                        is_flat = false;
                    }
                    if j + span <= n && !grid_mid_ok((i, j), (i, j + span)) {
                        is_flat = false;
                    }
                    if i + span <= n
                        && j + span <= n
                        && (!grid_mid_ok((i, j), (i + span, j + span)) || !grid_mid_ok((i + span, j), (i, j + span)))
                    {
                        is_flat = false;
                    }
                    i += span;
                }
                j += span;
            }
        }
        let shift = warp.central_x().map_or(0.0, |c| (c - (id.x as f64 + 0.5) / ntiles).round());
        let quad = if tile.wrap as f64 == shift {
            let half = n / 2;
            let s = |i: usize, j: usize| warp.crs_to_screen(grid[j * (n + 1) + i]);
            let (smm, s0m, spm) = (s(0, 0), s(half, 0), s(n, 0));
            let (sm0, s00, sp0) = (s(0, half), s(half, half), s(n, half));
            let (smp, s0p, spp) = (s(0, n), s(half, n), s(n, n));
            let q = TileScreenQuad {
                c0: s00,
                cu: [0.5 * (sp0[0] - sm0[0]), 0.5 * (sp0[1] - sm0[1])],
                cv: [0.5 * (s0p[0] - s0m[0]), 0.5 * (s0p[1] - s0m[1])],
                cuu: [0.5 * (sp0[0] + sm0[0]) - s00[0], 0.5 * (sp0[1] + sm0[1]) - s00[1]],
                cvv: [0.5 * (s0p[0] + s0m[0]) - s00[0], 0.5 * (s0p[1] + s0m[1]) - s00[1]],
                cuv: [0.25 * (spp[0] - smp[0] - spm[0] + smm[0]), 0.25 * (spp[1] - smp[1] - spm[1] + smm[1])],
            };
            const ERR2_MAX: f64 = 0.005 * 0.005;
            let ok = (0..=n).all(|j| {
                let v = j as f64 / half as f64 - 1.0;
                (0..=n).all(|i| {
                    let u = i as f64 / half as f64 - 1.0;
                    let approx = [
                        q.c0[0] + u * (q.cu[0] + u * q.cuu[0] + v * q.cuv[0]) + v * (q.cv[0] + v * q.cvv[0]),
                        q.c0[1] + u * (q.cu[1] + u * q.cuu[1] + v * q.cuv[1]) + v * (q.cv[1] + v * q.cvv[1]),
                    ];
                    let exact = warp.crs_to_screen(grid[j * (n + 1) + i]);
                    let dx = exact[0] - approx[0];
                    let dy = exact[1] - approx[1];
                    dx * dx + dy * dy <= ERR2_MAX
                })
            });
            ok.then_some(q)
        } else {
            None
        };
        (if is_flat { TileSmooth::Flat } else { TileSmooth::Smooth }, quad)
    }

    /// `Transform::local_frame`'s rotations over a tile (see `RotationGrid`), built once per render.
    pub fn rotations(&self, tile: &RenderTile) -> Rc<RotationGrid> {
        Rc::clone(self.rotations.borrow_mut().entry(*tile).or_insert_with(|| {
            let to_world = self.tile_to_world(tile);
            let step = EXTENT / RotationGrid::N as f64;
            let n = RotationGrid::N;
            Rc::new(RotationGrid(
                (0..=n)
                    .flat_map(|j| (0..=n).map(move |i| [i as f64 * step, j as f64 * step]))
                    .map(|q| self.transform.local_frame(to_world(q)).1)
                    .collect(),
            ))
        }))
    }

    /// Start with DEM tiles built for the same view and resources by an earlier render.
    pub(crate) fn reuse_dem_tiles(&self, tiles: DemTiles) {
        *self.dems.borrow_mut() = tiles;
    }

    /// Take the DEM tiles built so far, for `reuse_dem_tiles`.
    pub(crate) fn take_dem_tiles(&self) -> DemTiles {
        self.dems.take()
    }

    /// The DEM tiles of `source`, built once per render and shared by its hillshade and
    /// color-relief layers.
    pub fn dem_tiles(
        &self,
        source: &str,
        build: impl FnOnce() -> Vec<Option<dem::DemTile>>,
    ) -> Rc<Vec<Option<dem::DemTile>>> {
        if let Some(cached) = self.dems.borrow().get(source) {
            return Rc::clone(cached);
        }
        let tiles = Rc::new(build());
        self.dems.borrow_mut().insert(source.to_string(), Rc::clone(&tiles));
        tiles
    }

    pub fn tile_px(&self, tile: &RenderTile) -> f64 {
        self.transform.world_size / (1u64 << tile.canonical.z) as f64
    }

    /// World CSS-pixel origin of a tile.
    pub fn tile_origin(&self, tile: &RenderTile) -> [f64; 2] {
        let s = self.tile_px(tile);
        [tile.canonical.x as f64 * s + tile.wrap as f64 * self.transform.world_size, tile.canonical.y as f64 * s]
    }

    /// Tile units (EXTENT) → CRS coordinates of a projected output, `None` for Mercator, and `BEND_PX`
    /// in CRS units plus the initial step in tile units. Use the copy nearest the central
    /// meridian (on the map), whatever the camera (it is for buckets, which outlive it).
    pub fn tile_to_crs(
        &self,
        tile: &RenderTile,
        granularity: Granularity,
    ) -> Option<(impl Fn([f64; 2]) -> [f64; 2] + use<'a>, f64, Split)> {
        let warp = self.transform.warp()?;
        let exact = Self::tile_projector(warp, tile);
        let cubic = self.tile_cubic(warp, tile);
        let project = move |p: [f64; 2]| match &cubic {
            Some(c) if (p[0] - EXTENT / 2.0).abs().max((p[1] - EXTENT / 2.0).abs()) <= CUBIC_HALF => {
                c.at([(p[0] - EXTENT / 2.0) / CUBIC_HALF, (p[1] - EXTENT / 2.0) / CUBIC_HALF])
            }
            _ => exact(p),
        };
        // A globe is split as MapLibre GL JS splits it, to draw the same chords.
        if warp.is_globe() {
            let cell = granularity.cell(tile.canonical.z);
            return Some((project, f64::INFINITY, Split::Grid { cell, unit: 1.0 }));
        }
        let step = self.adaptive_step(tile);
        Some((project, warp.css_pixel(tile.overscaled_z as f64) * BEND_PX, Split::Even(step)))
    }

    /// The bicubic that stands in for the projection over a tile and its buffer, if one is close enough.
    /// Kept for the render: a view can have more tiles than `Warp::grids` holds.
    fn tile_cubic(&self, warp: &'a crate::reproject::Warp, tile: &RenderTile) -> Option<Rc<Cubic>> {
        if warp.is_globe() || tile.canonical.z == 0 {
            return None;
        }
        let px = warp.css_pixel(tile.overscaled_z as f64);
        let mut cubics = self.cubics.borrow_mut();
        let cubic =
            cubics.entry(tile.canonical).or_insert_with(|| Self::smooth_grid(warp, tile).map(|g| Rc::clone(&g.1)));
        cubic.as_ref().filter(|c| c.error < px * CUBIC_PX).cloned()
    }

    /// The first step (tile units) of a tile split by how its segments bend.
    fn adaptive_step(&self, tile: &RenderTile) -> f64 {
        if tile.canonical.z > 0 && self.smooth_tile(tile) {
            projected_step(tile.canonical.z)
        } else {
            PROJECTED_SEGMENT
        }
    }

    /// The longest triangle edge (tile units) `subdivide` leaves in a globe tile's fills.
    fn globe_fill_step(&self, tile: &RenderTile) -> f64 {
        (Granularity::Fill.cell(tile.canonical.z) * 1.5).max(self.adaptive_step(tile))
    }

    fn shares_globe_buckets(&self, tile: &RenderTile) -> bool {
        tile.canonical.z > 0 && self.transform.warp().is_some_and(|w| w.is_globe() && w.globeness() == 1.0)
    }

    /// Whether a globe bucket with these vertex bounds (tile units) is the same for every camera
    /// that passes this test. Projection affects a bucket only where geometry meets the horizon or
    /// an edge of up to `step` bends, and neither happens within `globe_safe_radius_sq`.
    ///
    /// The bounds are within that spherical cap if their corners are. Away from the camera's
    /// meridian the distance only grows, up to half a turn. Along a meridian its cosine is a
    /// sinusoid of latitude, which is concave between two latitudes where it is positive.
    fn globe_bucket_fits(&self, tile: &RenderTile, [left, top, right, bottom]: [f64; 4], step: f64) -> bool {
        if left > right {
            return true;
        }
        let Some((warp, center)) = self.transform.warp().and_then(|w| Some((w, w.central_x()?))) else { return false };
        let n = (1u64 << tile.canonical.z) as f64;
        let step = step / (EXTENT * n);
        let safe_r2 = warp.globe_safe_radius_sq(step);
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        let shift = (center - (x + 0.5) / n).round();
        let xs = [left, right].map(|v| (x + v / EXTENT) / n + shift);
        let ys = [top, bottom].map(|v| (y + v / EXTENT) / n);
        step <= 0.125
            && xs.iter().all(|x| (x - center).abs() <= 0.5)
            && ys.iter().all(|y| (0.0..=1.0).contains(y))
            && xs.iter().all(|&x| {
                ys.iter().all(|&y| {
                    let p = warp.world_to_crs([x, y]);
                    p[0] * p[0] + p[1] * p[1] < safe_r2
                })
            })
    }

    fn tile_projector(warp: &'a crate::reproject::Warp, tile: &RenderTile) -> impl Fn([f64; 2]) -> [f64; 2] + use<'a> {
        let n = (1u64 << tile.canonical.z) as f64;
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        let shift = warp.tile_wrap(tile);
        move |p: [f64; 2]| warp.world_to_crs([(x + p[0] / EXTENT) / n + shift, (y + p[1] / EXTENT) / n])
    }

    /// Tile units (EXTENT) → world CSS pixels.
    pub fn tile_to_world(&self, tile: &RenderTile) -> impl Fn([f64; 2]) -> [f64; 2] + use<> {
        let o = self.tile_origin(tile);
        let s = self.tile_px(tile) / EXTENT;
        move |p| [o[0] + p[0] * s, o[1] + p[1] * s]
    }

    pub fn tile_mask(&self, tile: &RenderTile, w: usize, h: usize) -> Mask {
        let f = self.tile_to_world(tile);
        let q =
            [[0.0, 0.0], [EXTENT, 0.0], [EXTENT, EXTENT], [0.0, EXTENT]].map(|p| self.transform.world_to_screen(f(p)));
        Mask::from_quad(w, h, q)
    }

    /// A tile owns its quad except where a higher-zoom child covers it. The whole
    /// ordered tile set matters: layers can share masks only for the same coverage.
    pub fn masks(&self, tiles: &[RenderTile], w: usize, h: usize) -> Rc<Vec<Mask>> {
        let mut cache = self.masks.borrow_mut();
        let by_tiles = cache.entry((w, h)).or_default();
        if let Some(cached) = by_tiles.get(tiles) {
            return Rc::clone(cached);
        }
        let masks = Rc::new(match self.transform.warp().filter(|p| p.size == [w, h]) {
            Some(world) => projected_masks(tiles, w, h, world, self.transform.central_x()),
            None => self.quad_masks(tiles, w, h),
        });
        by_tiles.insert(tiles.to_vec(), Rc::clone(&masks));
        masks
    }

    fn quad_masks(&self, tiles: &[RenderTile], w: usize, h: usize) -> Vec<Mask> {
        let quads: Vec<Mask> = tiles.iter().map(|t| self.tile_mask(t, w, h)).collect();
        if tiles.array_windows().all(|[a, b]| a.canonical.z == b.canonical.z) {
            return quads;
        }
        // Subtract the original child quads even when a child has children of its own.
        let mut masks = quads.clone();
        for (t, mask) in tiles.iter().zip(&mut masks) {
            for (u, child) in tiles.iter().zip(&quads) {
                if u.canonical.z > t.canonical.z
                    && u.wrap == t.wrap
                    && u.canonical.parent_at(t.canonical.z) == t.canonical
                {
                    mask.subtract(child);
                }
            }
        }
        masks
    }

    /// Raster and DEM tiles at one zoom abut. Only fallback parents need clipping.
    pub fn raster_masks(
        &self,
        resolved: &[(RenderTile, crate::tile::TileId)],
        w: usize,
        h: usize,
    ) -> Option<Rc<Vec<Mask>>> {
        let zoom = resolved.first()?.0.canonical.z;
        if resolved.iter().all(|(tile, _)| tile.canonical.z == zoom) {
            return None;
        }
        let tiles: Vec<_> = resolved.iter().map(|&(tile, _)| tile).collect();
        Some(self.masks(&tiles, w, h))
    }

    /// Whether each tile's mask (`masks`) has a pixel in the area `inside`. A tile with none cannot
    /// change a pixel there in the layers clipped to the masks (fill, line), e.g. a tile read only
    /// for the labels of a margin.
    pub fn tiles_inside(&self, tiles: &[RenderTile], w: usize, h: usize, inside: [usize; 4]) -> Rc<Vec<bool>> {
        let mut cache = self.tiles_inside.borrow_mut();
        let by_tiles = cache.entry((w, h, inside)).or_default();
        if let Some(cached) = by_tiles.get(tiles) {
            return Rc::clone(cached);
        }
        let found = Rc::new(self.masks(tiles, w, h).iter().map(|m| m.has_pixel_inside(inside)).collect::<Vec<_>>());
        by_tiles.insert(tiles.to_vec(), Rc::clone(&found));
        found
    }

    pub fn canonical(tile: &RenderTile) -> CanonicalTileId {
        CanonicalTileId { z: tile.canonical.z, x: tile.canonical.x, y: tile.canonical.y }
    }

    /// Whether a filter pass already run for the layer's group selected no feature of the tile.
    /// Never runs the pass itself.
    pub(crate) fn known_empty(&self, layer: &Layer, tile: RenderTile) -> bool {
        layer.filter_batch.as_ref().is_some_and(|batch| {
            self.filter_matches.borrow().get(&(layer.filter_id, tile)).is_some_and(|m| m.features_for(batch).is_empty())
        })
    }

    /// Prepare one source feature `index` in `tf` as a `BucketFeature`, returning `None` if
    /// excluded by `layer.filter()`.
    pub(crate) fn prepare_bucket_feature(
        &self,
        layer: &Layer,
        tf: &TileFeatures,
        index: usize,
    ) -> Option<BucketFeature> {
        let f = tf.layer.features.get(index)?;
        let zoom = tf.tile.overscaled_z as f64;
        let canonical = Self::canonical(&tf.tile);
        let scale = EXTENT / tf.layer.extent as f64;
        let mut id = f.id.clone();
        let mut feature = ex::Feature::new(f.properties.clone());
        feature.id = id.as_ref().map(mvt::FeatureId::to_value);
        feature.geometry_type = Some(geometry_type(f.ty));
        let input = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
        let row = ex::spatial::SpatialRow::new(index, &input);
        if let Some(filter) = layer.filter() {
            let ctx = self.eval_context(zoom).with_feature(&feature);
            if !filter.evaluate_spatial(&ctx, &row).is_truthy() {
                return None;
            }
        }
        let needs_geometry = self
            .bucket_inputs
            .and_then(|b| b.get(&layer.bucket_id))
            .map_or_else(|| BucketInputs::retains_geometry(layer), |g| g.geometry_readers != 0);
        let spatial = needs_geometry.then(|| Box::new(input.store()));
        if layer.layer_type() != &ex::style::LayerType::Symbol {
            layer.promote_bucket_id(&mut feature);
            if layer.promote_id.is_some() {
                id = feature.id.clone().map(mvt::FeatureId::from);
            }
        }
        Some(BucketFeature { feature, id, ty: f.ty, sort_key: 0.0, index, spatial })
    }

    /// Filter at the tile's zoom and sort by `sort_key_prop` if set.
    /// Each bucket reads the selected geometry in the form it needs.
    pub fn bucket_features(&self, layer: &Layer, tf: &TileFeatures, sort_key_prop: Option<&str>) -> Vec<BucketFeature> {
        self.bucket_features_in_bounds(layer, tf, sort_key_prop, None)
    }

    /// Like [`Self::bucket_features`], skipping features with no raw vertex inside `raw_bounds`
    /// (`[min_x, min_y, max_x, max_y]` in MVT tile units) before cloning properties or evaluating
    /// filters and sort keys. When `raw_bounds` is `None`, the loop performs no bounds checks.
    fn bucket_features_in_bounds(
        &self,
        layer: &Layer,
        tf: &TileFeatures,
        sort_key_prop: Option<&str>,
        raw_bounds: Option<[i32; 4]>,
    ) -> Vec<BucketFeature> {
        if tf.layer.features.is_empty() {
            return Vec::new();
        }
        let zoom = tf.tile.overscaled_z as f64;
        let canonical = Self::canonical(&tf.tile);
        let mut out = Vec::new();
        let filter = layer.filter().map(AsRef::as_ref);
        let sort_prop = sort_key_prop.map(|p| layer.layout(p)).filter(|p| !p.is_constant());
        let scale = EXTENT / tf.layer.extent as f64;
        let needs_geometry = self
            .bucket_inputs
            .and_then(|b| b.get(&layer.bucket_id))
            .map_or_else(|| BucketInputs::retains_geometry(layer), |g| g.geometry_readers != 0);
        let mut prepare = |index: usize, accepted: bool| {
            let f = &tf.layer.features[index];
            let mut id = f.id.clone();
            let mut feature = ex::Feature::new(f.properties.clone());
            feature.id = id.as_ref().map(mvt::FeatureId::to_value);
            feature.geometry_type = Some(geometry_type(f.ty));
            let input = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
            let row = ex::spatial::SpatialRow::new(index, &input);
            if !accepted && let Some(filter) = filter {
                let ctx = self.eval_context(zoom).with_feature(&feature);
                if !filter.evaluate_spatial(&ctx, &row).is_truthy() {
                    return;
                }
            }
            let spatial = needs_geometry.then(|| Box::new(input.store()));
            let sort_key = match sort_prop {
                Some(p) => num(&p.evaluate_spatial(&self.eval_context(zoom).with_feature(&feature), &row)),
                None => 0.,
            };
            // Symbols also resolve text, icons and their sort key with the wire ID.
            if layer.layer_type() != &ex::style::LayerType::Symbol {
                layer.promote_bucket_id(&mut feature);
                if layer.promote_id.is_some() {
                    id = feature.id.clone().map(mvt::FeatureId::from);
                }
            }
            out.push(BucketFeature { feature, id, ty: f.ty, sort_key, index, spatial });
        };
        let mut cache = self.filter_matches.borrow_mut();
        let matched = layer.filter_batch.as_ref().map(|batch| {
            let result = cache.entry((layer.filter_id, tf.tile)).or_insert_with(|| {
                let display = self.transform.zoom;
                let env = self.eval_environment(display).with_filter_zoom(zoom);
                batch.evaluate_many(&env, &tf.layer.features, |f| (&f.properties, geometry_type(f.ty)))
            });
            result.features_for(batch)
        });
        if let Some(indices) = matched {
            for &index in indices {
                if raw_bounds.is_none_or(|b| tf.layer.features[index].geometry.any_point_in(b)) {
                    prepare(index, true);
                }
            }
        } else {
            for index in 0..tf.layer.features.len() {
                if raw_bounds.is_none_or(|b| tf.layer.features[index].geometry.any_point_in(b)) {
                    prepare(index, false);
                }
            }
        }
        if sort_prop.is_some() {
            out.sort_by(|a, b| a.sort_key.partial_cmp(&b.sort_key).unwrap_or(std::cmp::Ordering::Equal));
        }
        out
    }

    /// Evaluate a paint property for a feature at the current zoom.
    pub fn paint<'n>(
        &self,
        layer: &Layer,
        name: impl ex::style::PropertyName<'n, ex::style::Paint>,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
    ) -> Value {
        let resolved = name.resolve();
        let (prop, key) = match resolved {
            Ok(key) => (layer.paint(key), Some(key)),
            Err(raw) => (layer.paint(raw), <ex::style::Paint as ex::style::Key>::from_name(raw)),
        };
        if let Some(transitions) = self.paint_transitions
            && let Some(key) = key
            && let Some(active) = transitions.get(layer.index, key)
        {
            return active.evaluate(transitions.now_ms(), prop, &|p, state| {
                self.eval_paint_with(layer, p, f, tile, self.transform.zoom, state)
            });
        }
        self.eval_paint(layer, prop, f, tile, self.transform.zoom)
    }

    pub(crate) fn eval_paint(
        &self,
        layer: &Layer,
        p: &PropertyValue,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
        zoom: f64,
    ) -> Value {
        self.eval_paint_with(layer, p, f, tile, zoom, None)
    }

    /// `state` replaces the current `global-state` overrides, for a value being transitioned from.
    fn eval_paint_with(
        &self,
        layer: &Layer,
        p: &PropertyValue,
        f: Option<&BucketFeature>,
        _tile: &RenderTile,
        zoom: f64,
        state: Option<&ex::GlobalState>,
    ) -> Value {
        let names = self.images.names();
        let lookup = |name: &str| names.contains(name);
        let mut input = self.eval_context(zoom).with_image_lookup(&lookup);
        if let Some(state) = state {
            input.set_global_state(state.clone());
        }
        if let Some(f) = f {
            input.set_feature(Some(&f.feature));
            if p.dependencies().contains(ex::analysis::Dependencies::FEATURE_STATE)
                && let Some(state) = self.feature_state(layer, f)
            {
                input.set_feature_state(state);
            }
        }
        if let Some(f) = f { f.property(p, input) } else { p.evaluate(&input) }
    }

    pub fn layout<'n>(
        &self,
        layer: &Layer,
        name: impl ex::style::PropertyName<'n, ex::style::Layout>,
        f: Option<&BucketFeature>,
        tile: &RenderTile,
    ) -> Value {
        self.eval(layer.layout(name), f, tile, tile.overscaled_z as f64)
    }

    pub(crate) fn eval(&self, p: &PropertyValue, f: Option<&BucketFeature>, _tile: &RenderTile, zoom: f64) -> Value {
        let names = self.images.names();
        let lookup = |name: &str| names.contains(name);
        let mut input = self.eval_context(zoom).with_image_lookup(&lookup);
        input.set_feature(f.map(|f| &f.feature));
        if let Some(f) = f { f.property(p, input) } else { p.evaluate(&input) }
    }

    /// `translatePosition` as a world-space (CSS px) offset.
    pub fn translate(&self, layer: &Layer, prefix: &str, tile: &RenderTile) -> [f64; 2] {
        use ex::style::Paint as K;
        let (translate, anchor) = match prefix {
            "fill" => (K::FillTranslate, K::FillTranslateAnchor),
            "line" => (K::LineTranslate, K::LineTranslateAnchor),
            "circle" => (K::CircleTranslate, K::CircleTranslateAnchor),
            "icon" => (K::IconTranslate, K::IconTranslateAnchor),
            "text" => (K::TextTranslate, K::TextTranslateAnchor),
            "fill-extrusion" => (K::FillExtrusionTranslate, K::FillExtrusionTranslateAnchor),
            _ => return [0.0, 0.0],
        };
        let zoom = self.transform.zoom;
        let t = num2(&self.paint(layer, translate, None, tile));
        let anchor = self.eval_paint(layer, layer.paint(anchor), None, tile, zoom);
        if anchor.as_str() == Some("viewport") {
            // Screen-aligned: undo the map rotation.
            let a = -self.transform.bearing_rad;
            let (s, c) = a.sin_cos();
            [t[0] * c - t[1] * s, t[0] * s + t[1] * c]
        } else {
            t
        }
    }
}

pub fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

pub fn num2(v: &Value) -> [f64; 2] {
    match v {
        Value::Array(a) if a.len() >= 2 => [num(&a[0]), num(&a[1])],
        _ => [0.0, 0.0],
    }
}

/// Premultiplied color times opacity.
pub fn rgba_from_color(c: &crate::expression::color::Color, opacity: f64) -> Rgba {
    c.premultiplied_rgba().map(|v| (v * opacity) as f32)
}

/// Premultiplied color times opacity.
pub fn color(v: &Value, opacity: f64) -> Rgba {
    v.as_color().map_or([0.0; 4], |c| rgba_from_color(c, opacity))
}

/// Which part of a layer to draw. MapLibre draws opaque backgrounds and fill interiors in a
/// top-down opaque pass, then everything else bottom-up (`Target::occ` stands in for the depth
/// buffer that lets the opaque pass skip what it hides).
#[derive(Clone, Copy, PartialEq)]
pub enum Pass {
    /// Everything, in style order (no occlusion buffer).
    All,
    /// Only the opaque-pass part; the draw function returns whether there was one.
    Opaque,
    /// Everything but the opaque-pass part, which was drawn already.
    Translucent,
}

fn covers_view(t: &Transform, w: usize, h: usize) -> bool {
    // Drawn over the covering tiles, i.e. only within the world's vertical extent. The world
    // position is affine in the pixel, so the corner pixels bound it; a margin absorbs rounding.
    let corners = [[0.5, 0.5], [w as f64 - 0.5, 0.5], [0.5, h as f64 - 0.5], [w as f64 - 0.5, h as f64 - 0.5]];
    let margin = t.world_size * 1e-9;
    corners.iter().all(|&p| {
        let wy = t.screen_to_world(p)[1];
        wy >= margin && wy < t.world_size - margin
    })
}

/// Clear a target directly to a solid bottom background.
pub fn background_clear(layer: &Layer, ctx: &Ctx, w: usize, h: usize) -> Option<[u8; 4]> {
    let covered = match ctx.transform.warp() {
        Some(world) => world.all_valid,
        None => covers_view(ctx.transform, w, h),
    };
    if layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern) || !covered {
        return None;
    }
    let tile = dummy_tile();
    let opacity = num(&ctx.paint(layer, crate::expression::style::Paint::BackgroundOpacity, None, &tile));
    raster::opaque_pixel(color(
        &ctx.paint(layer, crate::expression::style::Paint::BackgroundColor, None, &tile),
        opacity,
    ))
}

/// Returns whether anything was drawn in `Pass::Opaque`.
pub fn draw_background(target: &mut Target, layer: &Layer, ctx: &Ctx, pass: Pass) -> bool {
    let tile = dummy_tile();
    let opacity = num(&ctx.paint(layer, crate::expression::style::Paint::BackgroundOpacity, None, &tile));
    if opacity == 0.0 {
        return false;
    }
    let t = ctx.transform;
    // A set pattern is cross-faded (evaluated at the integer zoom); with no resolvable image
    // MapLibre skips the layer.
    let image = if layer.paint_properties().is_set(crate::expression::style::Paint::BackgroundPattern) {
        let v = ctx.eval(layer.paint(crate::expression::style::Paint::BackgroundPattern), None, &tile, t.zoom.floor());
        match pattern::image_name(&v).and_then(|n| ctx.images.get(n)) {
            Some(img) => Some(img),
            None => return false,
        }
    } else {
        None
    };
    let Some(img) = image else {
        let c = color(&ctx.paint(layer, crate::expression::style::Paint::BackgroundColor, None, &tile), opacity);
        if pass == Pass::Opaque && c[3] != 1.0 {
            return false;
        }
        // In a projected output: wherever the projection has Mercator coordinates.
        if let Some(world) = t.warp().filter(|p| p.size == [target.w, target.h]) {
            if world.all_valid {
                match raster::opaque_pixel(c) {
                    Some(px) => target.cover_run(0..target.w * target.h, px),
                    None => (0..target.w * target.h).for_each(|i| {
                        if target.visible(i) {
                            target.blend(i, c);
                        }
                    }),
                }
                return true;
            }
            // Solid backgrounds only need coverage. Patterns below also need coordinates.
            let opaque = raster::opaque_pixel(c);
            let draw = |run: std::ops::Range<usize>| {
                if let Some(px) = opaque {
                    target.cover_run(run, px);
                } else {
                    for i in run {
                        if target.visible(i) {
                            target.blend(i, c);
                        }
                    }
                }
            };
            if world.globeness() == 1.0 {
                world.globe_coverage().iter().cloned().for_each(draw);
            } else {
                world.for_each_covered_run(draw);
            }
            return true;
        }
        let [cx0, cy0, cx1, cy1] = target.clip;
        let full_clip = cx0 == 0 && cy0 == 0 && cx1 == target.w && cy1 == target.h;
        if covers_view(t, target.w, target.h) {
            if full_clip {
                match raster::opaque_pixel(c) {
                    Some(px) => target.cover_run(0..target.w * target.h, px),
                    None => (0..target.w * target.h).for_each(|i| {
                        if target.visible(i) {
                            target.blend(i, c);
                        }
                    }),
                }
            } else {
                match raster::opaque_pixel(c) {
                    Some(px) => {
                        for y in cy0..cy1 {
                            let row = y * target.w;
                            target.cover_run(row + cx0..row + cx1, px);
                        }
                    }
                    None => {
                        for y in cy0..cy1 {
                            let row = y * target.w;
                            for i in row + cx0..row + cx1 {
                                if target.visible(i) {
                                    target.blend(i, c);
                                }
                            }
                        }
                    }
                }
            }
            return true;
        }
        for y in cy0..cy1 {
            for x in cx0..cx1 {
                let wy = t.screen_to_world([x as f64 + 0.5, y as f64 + 0.5])[1];
                if (0.0..t.world_size).contains(&wy) {
                    if c[3] == 1.0 {
                        target.cover(y * target.w + x, c);
                    } else if target.visible(y * target.w + x) {
                        target.blend(y * target.w + x, c);
                    }
                }
            }
        }
        return true;
    };
    if pass == Pass::Opaque {
        return false;
    }
    let size = pattern::display_size(img);
    // In a projected output: the pattern on the output's pixels (or Mercator world for globe), wherever there is map.
    if let Some(world) = t.warp().filter(|p| p.size == [target.w, target.h]) {
        if world.is_globe() {
            let world_px = 512.0 * 2f64.powf(t.zoom.floor().max(0.0));
            if pattern::globe_background(target, world, img, world_px, opacity as f32) {
                return true;
            }
            for (i, m) in world.pixel_world().enumerate() {
                if m[0].is_finite() && target.visible(i) {
                    let v = [(m[0] * world_px) as f32 / size[0], (m[1] * world_px) as f32 / size[1]];
                    target.blend(i, pattern::sample_fill(img, v).map(|c| c * opacity as f32));
                }
            }
            return true;
        }
        let tp = pattern::TilePattern::new(ctx, &tile);
        for (i, m) in world.pixel_world().enumerate() {
            if m[0].is_finite() && target.visible(i) {
                let screen = [(i % target.w) as f64 + 0.5, (i / target.w) as f64 + 0.5];
                let v = tp.pos(size, [0.0; 2], screen);
                target.blend(i, pattern::sample_fill(img, v).map(|c| c * opacity as f32));
            }
        }
        return true;
    }
    // Pattern: one quad per covering tile at the integer zoom.
    let z = t.zoom.floor().max(0.0) as i32;
    for (x, y, wrap) in t.covering_tiles(z) {
        let rt = RenderTile {
            overscaled_z: z as u8,
            wrap,
            canonical: crate::tile::TileId { z: z as u8, x: x as u32, y: y as u32 },
        };
        let tp = pattern::TilePattern::new(ctx, &rt);
        let to_world = ctx.tile_to_world(&rt);
        let corners = [[0.0, 0.0], [EXTENT, 0.0], [0.0, EXTENT], [EXTENT, EXTENT]];
        let screen = corners.map(|p| t.world_to_screen(to_world(p)));
        let vary = corners.map(|p| tp.pattern_pos(size, p));
        for tri in [[1, 0, 2], [1, 2, 3]] {
            raster::triangle(target, None, tri.map(|i| screen[i]), tri.map(|i| vary[i]), &mut |v: &[f32; 2]| {
                Some(pattern::sample_fill(img, *v).map(|c| c * opacity as f32))
            });
        }
    }
    true
}

/// How a fill feature is painted: plain color, or an image pattern (optionally SDF, tinted
/// with the fill color).
#[derive(Clone, Copy)]
enum FillPaint<'a> {
    Color(Rgba),
    Pattern { img: &'a crate::sprite::StyleImage, tint: Rgba, opacity: f32 },
}

impl FillPaint<'_> {
    /// Fragment color for pattern position `v` with screen gradients `g` (for `fwidth`).
    fn shade(&self, v: [f32; 2], g: &[[f32; 2]; 2]) -> Rgba {
        match self {
            FillPaint::Color(c) => *c,
            FillPaint::Pattern { img, tint, opacity } => {
                let c = pattern::sample_fill(img, v);
                if img.sdf {
                    let a = |d: [f32; 2]| pattern::sample_fill(img, [v[0] + d[0], v[1] + d[1]])[3];
                    let fwidth = (a(g[0]) - c[3]).abs() + (a(g[1]) - c[3]).abs();
                    let edge = (256.0 - 64.0) / 256.0;
                    let gamma = (fwidth * 0.5).max(1.0 / 255.0 / 16.0);
                    let alpha = raster::smoothstep(edge - gamma, edge + gamma, c[3]);
                    tint.map(|k| k * alpha * opacity)
                } else {
                    c.map(|k| k * opacity)
                }
            }
        }
    }
}

/// Reject a polygon only when every vertex lies past the same clip edge.
/// Start with the first vertex so an on-screen polygon needs no extra scan.
/// Leave a pixel for antialiasing and subpixel rounding.
fn outside_clip(screen: &[[f64; 2]], clip: [usize; 4]) -> bool {
    outside_clip_padded(screen, clip, 1.0)
}

/// Inverse of a flat-Mercator tile's affine `to_screen` map for fast tile-space clip culling.
pub(super) struct TileClipInv {
    base: [f64; 4],
    pad_scale: [f64; 2],
}

impl TileClipInv {
    pub(super) fn new(to_screen: &impl Fn([f64; 2]) -> [f64; 2], clip: [usize; 4]) -> Option<Self> {
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return None;
        }
        let s0 = to_screen([0.0, 0.0]);
        let s1 = to_screen([EXTENT, 0.0]);
        let s2 = to_screen([0.0, EXTENT]);
        let ex = [s1[0] - s0[0], s1[1] - s0[1]];
        let ey = [s2[0] - s0[0], s2[1] - s0[1]];
        let det = ex[0] * ey[1] - ex[1] * ey[0];
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv_det = EXTENT / det;
        let [l, t, r, b] = clip.map(|v| v as f64);
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for [sx, sy] in [[l, t], [r, t], [r, b], [l, b]] {
            let dx = sx - s0[0];
            let dy = sy - s0[1];
            let tx = (dx * ey[1] - dy * ey[0]) * inv_det;
            let ty = (ex[0] * dy - ex[1] * dx) * inv_det;
            if !(tx.is_finite() && ty.is_finite()) {
                return None;
            }
            min_x = min_x.min(tx);
            min_y = min_y.min(ty);
            max_x = max_x.max(tx);
            max_y = max_y.max(ty);
        }
        let pad_x = (ey[1].abs() + ey[0].abs()) * inv_det.abs();
        let pad_y = (ex[0].abs() + ex[1].abs()) * inv_det.abs();
        if !(pad_x.is_finite() && pad_y.is_finite()) {
            return None;
        }
        Some(Self { base: [min_x, min_y, max_x, max_y], pad_scale: [pad_x, pad_y] })
    }

    #[inline]
    pub(super) fn padded(&self, pad_px: f64) -> Option<[f32; 4]> {
        if !pad_px.is_finite() || pad_px < 0.0 {
            return None;
        }
        let px = pad_px * self.pad_scale[0];
        let py = pad_px * self.pad_scale[1];
        Some([
            ((self.base[0] - px) as f32).next_down(),
            ((self.base[1] - py) as f32).next_down(),
            ((self.base[2] + px) as f32).next_up(),
            ((self.base[3] + py) as f32).next_up(),
        ])
    }
}

#[inline]
pub(super) fn bounds_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

fn outside_clip_padded(screen: &[[f64; 2]], [left, top, right, bottom]: [usize; 4], pad: f64) -> bool {
    let Some(&[x, y]) = screen.first() else { return true };
    let (l, t) = (left as f64 - pad, top as f64 - pad);
    let (r, b) = (right as f64 + pad, bottom as f64 + pad);
    (x < l && screen.iter().all(|p| p[0] < l))
        || (x > r && screen.iter().all(|p| p[0] > r))
        || (y < t && screen.iter().all(|p| p[1] < t))
        || (y > b && screen.iter().all(|p| p[1] > b))
}

/// Appends the screen positions of `points`. Warped views project them together
/// (see `Transform::world_to_screen_batch`); Mercator maps each point directly.
fn extend_screen(
    screen: &mut Vec<[f64; 2]>,
    transform: &Transform,
    points: &[[f64; 2]],
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    to_screen: impl Fn([f64; 2]) -> [f64; 2],
) {
    if transform.warp().is_some() {
        let start = screen.len();
        screen.extend(points.iter().map(|&p| to_world(p)));
        transform.world_to_screen_batch(&mut screen[start..]);
    } else {
        screen.extend(points.iter().map(|&p| to_screen(p)));
    }
}

/// `extend_screen` for points already in the CRS. Kept out of `draw_fill`, whose other paths slow
/// down when this is inlined.
#[inline(never)]
fn extend_from_crs(screen: &mut Vec<[f64; 2]>, warp: &crate::reproject::Warp, crs: impl Iterator<Item = [f64; 2]>) {
    screen.extend(crs.map(|p| warp.crs_to_screen(p)));
}

/// The interior and outline must cull the same polygons in the same order when
/// the outline borrows projected ring vertices from the interior pass.
struct FillProjection<'a> {
    transform: &'a Transform,
    smoothness: TileSmooth,
    quad: Option<TileScreenQuad>,
    flat_pad: f64,
    /// `Warp::world_range`.
    clip_z0: Option<[f64; 2]>,
    /// `padded_world_range`.
    clip_tris: Option<[f64; 2]>,
    pure_globe_untranslated: bool,
    /// `fill-translate` in tile units.
    shift: [f64; 2],
}

impl<'a> FillProjection<'a> {
    fn new(ctx: &Ctx<'a>, tile: &RenderTile, tr: [f64; 2]) -> Self {
        let transform = ctx.transform;
        let warp = transform.warp();
        let untranslated = tr == [0.0, 0.0];
        let globe = warp.filter(|w| w.is_globe());
        let clip_z0 = warp.and_then(|w| w.world_range(tile));
        let shift = tr.map(|v| v * EXTENT / ctx.tile_px(tile));
        let (smoothness, quad) =
            if (untranslated || globe.is_none()) && clip_z0.is_none() && warp.is_some_and(|w| w.bounded_aspect()) {
                let (smoothness, quad) = ctx.tile_smooth_entry(tile);
                (smoothness, if untranslated { quad } else { quad.map(|q| q.shifted(shift)) })
            } else {
                (TileSmooth::Rough, None)
            };
        let flat_pad = if smoothness == TileSmooth::Flat {
            let overzoom = 2f64.powf((transform.zoom - tile.overscaled_z as f64).max(0.0));
            1.0 + overzoom * transform.pixel_ratio * BEND_PX
        } else {
            1.0
        };
        Self {
            transform,
            smoothness,
            quad,
            flat_pad,
            clip_z0,
            clip_tris: padded_world_range(ctx, tile),
            shift,
            pure_globe_untranslated: untranslated && globe.is_some_and(|w| w.globeness() >= 0.9999),
        }
    }

    /// The tile's approximation is valid only within its sampled buffer.
    fn is_smooth(&self, polygon: &FillPolygon) -> bool {
        let near = |k: usize| {
            f64::from(polygon.bounds[k]) + self.shift[k] >= -SMOOTH_BUFFER
                && f64::from(polygon.bounds[k + 2]) + self.shift[k] <= EXTENT + SMOOTH_BUFFER
        };
        self.smoothness != TileSmooth::Rough && !polygon.edge && near(0) && near(1)
    }

    /// Whether the polygon is cut and triangulated on screen. Its bucket checked `rings` without
    /// `fill-translate`, and they can hold what the tile's buffer repeats of the world.
    fn on_edge(&self, polygon: &FillPolygon) -> bool {
        let repeats = |[lo, hi]: [f64; 2]| f64::from(polygon.bounds[0]) < lo || f64::from(polygon.bounds[2]) > hi;
        polygon.edge || polygon.rings && (self.shift != [0.0; 2] || self.clip_tris.is_some_and(repeats))
    }

    fn off_screen(
        &self,
        polygon: &FillPolygon,
        smooth: bool,
        to_screen: &impl Fn([f64; 2]) -> [f64; 2],
        clip: [usize; 4],
    ) -> bool {
        if !self.transform.is_projected() {
            return polygon.off_screen(to_screen, clip, self.transform.bearing_rad == 0.);
        }
        if !smooth || self.smoothness != TileSmooth::Flat {
            return false;
        }
        match &self.quad {
            Some(q) => polygon.off_screen_padded(&|p| q.eval(p), clip, self.flat_pad),
            None => polygon.off_screen_padded(to_screen, clip, self.flat_pad),
        }
    }
}

/// Per-tile inputs retained until every interior has been drawn.
struct PreparedOutlines<'a, F> {
    mask: &'a Mask,
    bucket: Rc<FillBucket>,
    outlines: Vec<(std::ops::Range<usize>, FillPaint<'a>, Option<[f32; 2]>)>,
    projected: Vec<[f64; 2]>,
    projection: FillProjection<'a>,
    tile_clip: Option<[f32; 4]>,
    to_world: F,
    crs_warp: Option<&'a crate::reproject::Warp>,
    pattern: Option<pattern::TilePattern>,
}

/// Returns whether anything was drawn in `Pass::Opaque`.
#[allow(clippy::too_many_arguments)]
pub fn draw_fill(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    pass: Pass,
    mut index: Option<&mut crate::FeatureIndex>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) -> bool {
    // Capture in style order, including the outline pass of an opaque fill.
    if let Some(index) = &mut index {
        index.begin_layer(layer, target.clip);
    }
    let transitioning = ctx.has_paint_transition(layer.index);
    let has_outline_color = !ctx
        .is_paint_transition_unset(layer.index, crate::expression::style::Paint::FillOutlineColor)
        && (layer.paint_properties().is_set(crate::expression::style::Paint::FillOutlineColor)
            || ctx.has_paint_transition_key(layer.index, crate::expression::style::Paint::FillOutlineColor));
    let has_pattern = layer.paint_properties().is_set(crate::expression::style::Paint::FillPattern);
    let constant_opaque = !has_pattern
        && layer.paint(crate::expression::style::Paint::FillColor).is_constant()
        && layer.paint(crate::expression::style::Paint::FillOpacity).is_constant()
        && matches!(ctx.paint(layer, crate::expression::style::Paint::FillColor, None, &tiles.first().map_or(dummy_tile(), |t| t.tile)), Value::Color(c) if c.premultiplied_rgba()[3] == 1.0)
        && tiles.first().is_some_and(|t| {
            num(&ctx.paint(layer, crate::expression::style::Paint::FillOpacity, None, &t.tile)) == 1.0
        });
    if pass == Pass::Opaque && !constant_opaque {
        return false;
    }
    let antialias = pass != Pass::Opaque
        && tiles.first().is_some_and(|t| {
            ctx.paint(layer, crate::expression::style::Paint::FillAntialias, None, &t.tile).is_truthy()
        });
    // The layer's opaque interior hides its own outline (the depth test). In `Pass::All`,
    // `covered` records the interior (tile masks are disjoint, so one buffer serves all tiles);
    // in `Pass::Translucent`, the opaque pass recorded it in `Target::occ` as this layer.
    let outline_hidden = constant_opaque && antialias && !has_outline_color;
    let mut covered = raster::BitSet::zeroed(if outline_hidden && pass == Pass::All { target.w * target.h } else { 0 });
    let pattern_prop = layer.paint(crate::expression::style::Paint::FillPattern);
    let const_pattern = (has_pattern && pattern_prop.is_feature_constant()).then(|| {
        let dummy = dummy_tile();
        let v = ctx.eval(pattern_prop, None, &dummy, ctx.transform.zoom.floor());
        pattern::image_name(&v).and_then(|n| ctx.images.get(n))
    });
    if matches!(const_pattern, Some(None)) {
        return false;
    }
    // Shared layouts can have different paint, so combine groups only at draw time.
    let shared_paint = !transitioning
        && !has_pattern
        && layer.paint(crate::expression::style::Paint::FillColor).is_feature_constant()
        && layer.paint(crate::expression::style::Paint::FillOpacity).is_feature_constant()
        && (!has_outline_color || layer.paint(crate::expression::style::Paint::FillOutlineColor).is_feature_constant());
    let shared_fill_paint = shared_paint.then(|| {
        let dummy = dummy_tile();
        let opacity = num(&ctx.paint(layer, crate::expression::style::Paint::FillOpacity, None, &dummy));
        let color_value = ctx.paint(layer, crate::expression::style::Paint::FillColor, None, &dummy);
        let fill_color = color(&color_value, opacity);
        let outline_color = has_outline_color.then(|| {
            color(&ctx.paint(layer, crate::expression::style::Paint::FillOutlineColor, None, &dummy), opacity)
        });
        (opacity, fill_color, None, outline_color)
    });
    // Holding all edges until the outline pass took more memory than the buckets.
    let mut prepared = Vec::new();
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut fill_scan = None;
    let mut scan = raster::Scan::default();
    let mut outline_edges = Vec::new();
    let mut earcut: Option<earcut::Earcut<f64>> = None;
    let mut earcut_holes = Vec::new();
    let mut earcut_indices = Vec::new();
    let mut checked = CheckedEdges::default();
    let mut screen = Vec::new();
    let mut pole_screen: Vec<Option<[f64; 2]>> = Vec::new();
    let mut pole_edges: Vec<(usize, usize, bool)> = Vec::new();
    let mut vary = Vec::new();
    let vary_of = |vary: &mut Vec<[f32; 2]>,
                   tp: Option<&pattern::TilePattern>,
                   size: Option<[f32; 2]>,
                   points: &[[f64; 2]],
                   screen: &[[f64; 2]]| {
        if let Some((tp, size)) = tp.zip(size) {
            vary.clear();
            vary.extend(points.iter().zip(screen).map(|(p, s)| tp.pos(size, *p, *s)));
        }
    };
    let rounding = layer
        .paint_properties()
        .is_set(crate::expression::style::Paint::FillRoundedCornerDistance)
        .then(|| layer.paint(crate::expression::style::Paint::FillRoundedCornerDistance));
    for tf in tiles {
        let rect = tf.mask.rectangle_clip(target.clip);
        // Unlike other fill paint, rounding changes the shared mesh.
        let meters = rounding.map_or(0., |p| num(&ctx.eval(p, None, &tf.tile, tf.tile.overscaled_z as f64)));
        let bucket = if meters > 0. {
            let crs = ctx.transform.crs_key();
            let key = BucketKey::RoundedFill { layout: layer.bucket_id, crs, meters: meters.to_bits() };
            tf.bucket_keyed(key, || FillBucket::new(layer, ctx, tf, meters))
        } else {
            let (step, smooth) = if ctx.shares_globe_buckets(&tf.tile) {
                (ctx.globe_fill_step(&tf.tile), ctx.smooth_tile(&tf.tile))
            } else {
                (0.0, false)
            };
            tf.cached_geometry(layer, ctx, step, smooth)
                .unwrap_or_else(|| tf.store_geometry(layer, ctx, step, smooth, FillBucket::new(layer, ctx, tf, 0.0)))
        };
        let Some((first, _)) = bucket.groups.first() else { continue };
        if let Some(index) = &mut index {
            index.begin_tile(tf.mask);
        }
        let mut outline = bucket.outline.borrow_mut();
        let mut triangles_buf = bucket.triangles.borrow_mut();
        let mut edge_cache = ctx.transform.is_projected().then(|| bucket.edge_cache.borrow_mut());
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let projection = FillProjection::new(ctx, &tf.tile, tr);
        let world = ctx.tile_to_world(&tf.tile);
        let to_world = move |p| {
            let w = world(p);
            [w[0] + tr[0], w[1] + tr[1]]
        };
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        let crs_warp = bucket.crs_warp(ctx, &tf.tile, tr);
        let tr_key = if let Some(warp) = ctx.transform.warp() {
            let sk = warp.screen_key();
            let tr_key = tr.map(|v| (v / ctx.transform.world_size).to_bits());
            if let Some(cache) = edge_cache.as_mut()
                && cache.screen_key != sk
            {
                cache.frame = match cache.frame.as_ref().and_then(|f| warp.moved_from(f)) {
                    Some((d, frame)) => {
                        cache.shift(d, tr_key);
                        Some(frame)
                    }
                    None => {
                        cache.entries.clear();
                        cache.elements = 0;
                        warp.screen_frame()
                    }
                };
                cache.screen_key = sk;
            }
            tr_key
        } else {
            [0; 2]
        };
        let tp = has_pattern.then(|| pattern::TilePattern::new(ctx, &tf.tile));
        let mut outlines = Vec::new();
        // In the combined pass the outline visits the same rings in fill order.
        // Edge polygons are retriangulated on screen and cannot share those vertices.
        let mut projected = Vec::new();
        let reuse = ctx.transform.is_projected() && antialias && pass == Pass::All;
        let shared = [(*first, 0..bucket.polygons.len())];
        #[cfg(feature = "scene-capture")]
        let capturing = index.is_some() || scene.is_some();
        #[cfg(not(feature = "scene-capture"))]
        let capturing = index.is_some();
        let clip_rect = if capturing { target.clip } else { rect.unwrap_or(target.clip) };
        let tile_clip = (!ctx.transform.is_projected())
            .then(|| TileClipInv::new(&to_screen, clip_rect).and_then(|inv| inv.padded(2.0)))
            .flatten();
        let groups = if shared_paint && !capturing { &shared[..] } else { &bucket.groups };
        if !shared_paint && !transitioning && fill_scan.is_none() {
            use ex::style::Paint;
            let keys: &[Paint] = if has_outline_color {
                &[Paint::FillOpacity, Paint::FillColor, Paint::FillOutlineColor]
            } else {
                &[Paint::FillOpacity, Paint::FillColor]
            };
            let plan = layer.fill_plan.get_or_init(|| Box::new(layer.property_plan(keys.iter().copied())));
            fill_scan = Some(PaintScan::new(ctx, layer, plan, &env));
        }
        for (i, polygons) in groups {
            if let Some(tc) = tile_clip
                && (!shared_paint || capturing)
                && !polygons.clone().any(|pi| bounds_overlap(bucket.polygons[pi].bounds, tc))
            {
                continue;
            }
            let f = &bucket.features[*i];
            let (opacity, fill_color, tint_color, outline_color) = if let Some(values) = shared_fill_paint {
                values
            } else if let Some(scan) = fill_scan.as_mut() {
                let row = scan.evaluate(f);
                let opacity = num(&row[0]);
                let fill_color = color(&row[1], opacity);
                let tint_color = has_pattern.then(|| color(&row[1], 1.0));
                let outline_color = has_outline_color.then(|| color(&row[2], opacity));
                #[cfg(test)]
                {
                    let expected_opacity =
                        num(&ctx.paint(layer, crate::expression::style::Paint::FillOpacity, Some(f), &tf.tile));
                    assert_eq!(opacity, expected_opacity, "{}", layer.id());
                    assert_eq!(
                        fill_color,
                        color(
                            &ctx.paint(layer, crate::expression::style::Paint::FillColor, Some(f), &tf.tile),
                            expected_opacity
                        )
                    );
                    if has_outline_color {
                        assert_eq!(
                            outline_color,
                            Some(color(
                                &ctx.paint(layer, crate::expression::style::Paint::FillOutlineColor, Some(f), &tf.tile),
                                expected_opacity
                            ))
                        );
                    }
                }
                (opacity, fill_color, tint_color, outline_color)
            } else {
                let opacity = num(&ctx.paint(layer, crate::expression::style::Paint::FillOpacity, Some(f), &tf.tile));
                let color_value = ctx.paint(layer, crate::expression::style::Paint::FillColor, Some(f), &tf.tile);
                let fill_color = color(&color_value, opacity);
                let tint_color = has_pattern.then(|| color(&color_value, 1.0));
                let outline_color = has_outline_color.then(|| {
                    color(
                        &ctx.paint(layer, crate::expression::style::Paint::FillOutlineColor, Some(f), &tf.tile),
                        opacity,
                    )
                });
                (opacity, fill_color, tint_color, outline_color)
            };
            let paint = if has_pattern {
                let img = match const_pattern {
                    Some(img) => img,
                    None => {
                        let v = ctx.eval_paint(layer, pattern_prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                        pattern::image_name(&v).and_then(|n| ctx.images.get(n))
                    }
                };
                let Some(img) = img else { continue };
                FillPaint::Pattern { img, tint: tint_color.unwrap(), opacity: opacity as f32 }
            } else {
                FillPaint::Color(fill_color)
            };
            // A zoom- or feature-dependent color can also be opaque. It
            // replaces visible pixels but must not write the opaque pass's depth.
            let opaque = match paint {
                FillPaint::Color(c) => raster::opaque_pixel(c),
                FillPaint::Pattern { .. } => None,
            };
            // Only patterns read the varying (outlines too: theirs is a color or this pattern).
            let pattern_size = match paint {
                FillPaint::Pattern { img, .. } => Some(pattern::display_size(img)),
                FillPaint::Color(_) => None,
            };
            if antialias && opacity >= 0.01 {
                let (outline_paint, outline_size) = match outline_color {
                    Some(c) => (FillPaint::Color(c), None),
                    None => (paint, pattern_size),
                };
                outlines.push((polygons.clone(), outline_paint, outline_size));
            }
            let skip_interior = opacity < 0.01 || pass == Pass::Translucent;
            if skip_interior && !capturing {
                continue;
            }
            for poly_idx in polygons.clone() {
                let polygon = &bucket.polygons[poly_idx];
                let is_smooth_poly = projection.is_smooth(polygon);
                if let Some(tc) = tile_clip {
                    if !bounds_overlap(polygon.bounds, tc) {
                        continue;
                    }
                } else if projection.off_screen(polygon, is_smooth_poly, &to_screen, target.clip) {
                    continue;
                }
                let edge = projection.on_edge(polygon);
                let rings = polygon.rings && !edge;
                let points = &bucket.points[polygon.points.clone()];
                let ring_lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                let globe_outline = if projection.pure_globe_untranslated
                    && polygon.ring_outline
                    && matches!(paint, FillPaint::Color(_))
                {
                    polygon.outline.get().cloned()
                } else {
                    None
                };
                let mut ring_only = 0usize;
                let mut owned_edge: Option<EdgeMesh> = None;
                let (active_screen, edge_tris): (&[[f64; 2]], Option<&[usize]>) =
                    match ctx.transform.warp().filter(|_| edge) {
                        Some(warp) => {
                            let edge_key = (poly_idx, tf.tile.wrap, tr_key);
                            let cache = edge_cache.as_mut().unwrap();
                            if !cache.entries.contains_key(&edge_key) {
                                let mesh = edge_triangles(
                                    ctx,
                                    &to_world,
                                    tf,
                                    warp,
                                    points,
                                    ring_lens,
                                    earcut.get_or_insert_with(earcut::Earcut::new),
                                    &mut earcut_holes,
                                    &mut earcut_indices,
                                );
                                let cost = mesh.0.len() + mesh.1.len();
                                if cache.elements + cost <= EDGE_CACHE_MAX_ELEMENTS {
                                    cache.elements += cost;
                                    cache.entries.insert(edge_key, mesh);
                                } else {
                                    owned_edge = Some(mesh);
                                }
                            }
                            if let Some((v, t)) = owned_edge.as_ref() {
                                (v.as_slice(), Some(t.as_slice()))
                            } else {
                                let (v, t) = &cache.entries[&edge_key];
                                (v.as_slice(), Some(t.as_slice()))
                            }
                        }
                        None => {
                            screen.clear();
                            let pts = if globe_outline.is_some() {
                                // Only ring vertices are needed for boundary scanning and antialias outlines.
                                let ring_count: usize = ring_lens.iter().sum();
                                ring_only = ring_count;
                                &points[..ring_count]
                            } else {
                                points
                            };
                            if let Some(q) = &projection.quad
                                && is_smooth_poly
                            {
                                screen.extend(pts.iter().map(|&p| q.eval(p)));
                            } else {
                                if let Some(warp) = crs_warp {
                                    extend_from_crs(&mut screen, warp, bucket.polygon_crs(polygon, pts.len()));
                                } else {
                                    extend_screen(&mut screen, ctx.transform, pts, &to_world, to_screen);
                                }
                            }
                            if reuse && opacity >= 0.01 {
                                // Subdivision appends interior vertices after the original rings.
                                let n = if ring_only > 0 { ring_only } else { ring_lens.iter().sum() };
                                projected.extend_from_slice(&screen[..n]);
                            }
                            (screen.as_slice(), None)
                        }
                    };
                if (!ctx.transform.is_projected() || is_smooth_poly || rings)
                    && outside_clip(active_screen, target.clip)
                {
                    continue;
                }
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = scene.as_deref_mut()
                    && matches!(paint, FillPaint::Pattern { .. })
                    && opacity >= 0.01
                {
                    scene.require_raster(layer.index);
                }
                #[cfg(feature = "scene-capture")]
                if let Some(scene) = scene.as_deref_mut()
                    && !ctx.transform.is_projected()
                    && let FillPaint::Color(c) = paint
                {
                    let outline_rgba = outline_color.map(crate::scene::rgba8);
                    scene.push_fill(
                        crate::scene::rgba8(c),
                        outline_rgba,
                        active_screen,
                        ring_lens,
                        rect.unwrap_or(target.clip),
                    );
                }
                if let Some(index) = &mut index
                    && !ctx.transform.is_projected()
                {
                    index.fill_rings(active_screen, ring_lens);
                    if skip_interior {
                        continue;
                    }
                }
                #[cfg(feature = "scene-capture")]
                if skip_interior && !ctx.transform.is_projected() {
                    continue;
                }
                macro_rules! opaque_run {
                    ($px:expr) => {{
                        |y, x0, x1| {
                            let (px, w) = ($px, target.w);
                            let run = if rect.is_some() { Some(x0..x1) } else { tf.mask.clip_run(y, x0, x1) };
                            if let Some(run) = run {
                                let range = y * w + run.start..y * w + run.end;
                                if constant_opaque {
                                    if !covered.is_empty() {
                                        covered.set_range(range.clone());
                                    }
                                    target.cover_run(range, px);
                                } else {
                                    target.replace_run(range, px);
                                }
                                return;
                            }
                            for x in x0..x1 {
                                if !tf.mask.get(x, y) {
                                    continue;
                                }
                                let i = y * w + x;
                                if constant_opaque {
                                    if !covered.is_empty() {
                                        covered.set(i);
                                    }
                                    target.cover_pixel(i, px);
                                } else if target.visible(i) {
                                    target.px[i] = px;
                                }
                            }
                        }
                    }};
                }
                // Row by row over the whole polygon instead of triangle by triangle.
                let scanned = if !skip_interior
                    && !target.counting_fragments()
                    && let FillPaint::Color(c) = paint
                {
                    let boundary = if let Some(range) = globe_outline {
                        Some(&outline[range])
                    } else if rings {
                        polygon.outline.get().map(|range| &outline[range.clone()])
                    } else if !ctx.transform.is_projected() || is_smooth_poly {
                        polygon.boundary_lazy(
                            points,
                            ring_lens,
                            &mut outline,
                            &mut triangles_buf,
                            &mut earcut,
                            &mut earcut_holes,
                            &mut earcut_indices,
                            &mut outline_edges,
                        )
                    } else {
                        None
                    };
                    boundary.is_some_and(|boundary| {
                        let scanned =
                            scan.runs(rect.unwrap_or(target.clip), active_screen, boundary, |y, x0, x1, count| {
                                if let Some(px) = opaque {
                                    opaque_run!(px)(y, x0, x1);
                                } else {
                                    target.blend_run(rect.is_none().then_some(tf.mask), y, x0..x1, c, count);
                                }
                            });
                        if let Some(index) = &mut index
                            && scanned
                            && ctx.transform.is_projected()
                        {
                            index.fill_boundary(active_screen, boundary);
                        }
                        scanned
                    })
                } else {
                    false
                };
                if scanned {
                    // A successful boundary scan skips draw_tri, where projected
                    // fills are normally captured. Only the ring vertices are needed.
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = scene.as_deref_mut()
                        && ctx.transform.is_projected()
                        && let FillPaint::Color(c) = paint
                    {
                        scene.push_fill(
                            crate::scene::rgba8(c),
                            None,
                            &active_screen[..ring_lens.iter().sum()],
                            ring_lens,
                            rect.unwrap_or(target.clip),
                        );
                    }
                    if !ctx.transform.is_projected() {
                        continue;
                    }
                }
                let active_screen = if !scanned && ring_only > 0 {
                    extend_screen(&mut screen, ctx.transform, &points[ring_only..], &to_world, to_screen);
                    screen.as_slice()
                } else {
                    active_screen
                };
                // Patterns of a projected output take the screen position only.
                if !scanned {
                    vary_of(
                        &mut vary,
                        tp.as_ref(),
                        pattern_size,
                        if edge { active_screen } else { points },
                        active_screen,
                    );
                }
                let mut draw_tri = |p: [[f64; 2]; 3], v: [[f32; 2]; 3]| {
                    #[cfg(feature = "scene-capture")]
                    if let Some(scene) = scene.as_deref_mut()
                        && ctx.transform.is_projected()
                        && let FillPaint::Color(c) = paint
                    {
                        scene.push_fill_triangle(crate::scene::rgba8(c), p, rect.unwrap_or(target.clip));
                    }
                    if let Some(index) = &mut index
                        && ctx.transform.is_projected()
                    {
                        index.fill_triangle(p);
                    }
                    if skip_interior {
                        return;
                    }
                    #[cfg(feature = "render-tests")]
                    if target.counting_fragments() {
                        target.count_triangle(tf.mask, p);
                        return;
                    }
                    if let Some(px) = opaque {
                        let Some(setup) = raster::Setup::new(rect.unwrap_or(target.clip), p) else { return };
                        setup.runs(opaque_run!(px));
                        return;
                    }
                    if let FillPaint::Color(c) = paint {
                        let mut solid = |_: &[f32; 0]| Some(c);
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        {
                            let c4 = x4::Constant::new(c);
                            x4::triangle(target, Some(tf.mask), p, [[]; 3], &mut solid, &mut |_, _| c4.shade());
                        }
                        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                        raster::triangle(target, Some(tf.mask), p, [[]; 3], &mut solid);
                        return;
                    }
                    let g = raster::varying_gradients(p, v);
                    raster::triangle(target, Some(tf.mask), p, v, &mut |v: &[f32; 2]| Some(paint.shade(*v, &g)));
                };
                if !scanned {
                    // The rings' own triangles serve every camera of the CRS.
                    let ring_crs: Vec<[f64; 2]> = if rings && polygon.triangles.get().is_none() {
                        bucket.polygon_crs(polygon, points.len()).collect()
                    } else {
                        Vec::new()
                    };
                    let triangles: &[usize] = match edge_tris {
                        Some(t) => t,
                        None => polygon.ensure_triangles(
                            if rings { &ring_crs } else { points },
                            ring_lens,
                            &mut triangles_buf,
                            &mut earcut,
                            &mut earcut_holes,
                            &mut earcut_indices,
                        ),
                    };
                    let clip_z0 = projection.clip_tris.filter(|_| !edge && !rings);
                    let check_bent = ctx.transform.is_projected()
                        && !edge
                        && !rings
                        && !is_smooth_poly
                        && (!projection.pure_globe_untranslated || clip_z0.is_some());
                    if check_bent {
                        checked.reset(triangles.len());
                    }
                    for t in triangles.as_chunks::<3>().0 {
                        let p = [active_screen[t[0]], active_screen[t[1]], active_screen[t[2]]];
                        let v =
                            if pattern_size.is_some() { [vary[t[0]], vary[t[1]], vary[t[2]]] } else { [[0.; 2]; 3] };
                        // Projections keep orientation and bend edges gently, except across a
                        // singularity (e.g. near the antipode of an azimuthal projection, which spreads
                        // a triangle's corners around the rim): its chord triangle would cover the map.
                        if check_bent {
                            let tri = [points[t[0]], points[t[1]], points[t[2]]];
                            if let Some([lo, hi]) = clip_z0
                                && tri.iter().any(|q| q[0] < lo || q[0] > hi)
                            {
                                let (clipped_buf, clipped_len) = clip_tri_x(tri, v, lo, hi);
                                let clipped = &clipped_buf[..clipped_len];
                                if clipped.len() >= 3 {
                                    let mut sc = [[0.0; 2]; 5];
                                    for (slot, (q, _)) in sc.iter_mut().zip(clipped) {
                                        *slot = to_screen(*q);
                                    }
                                    for k in 1..clipped.len() - 1 {
                                        let cp = [sc[0], sc[k], sc[k + 1]];
                                        let ct = [clipped[0].0, clipped[k].0, clipped[k + 1].0];
                                        if (0..3).any(|i| {
                                            bent(to_screen, ct[i], ct[(i + 1) % 3], cp[i], cp[(i + 1) % 3], BENT_MIN)
                                        }) {
                                            continue;
                                        }
                                        draw_tri(cp, [clipped[0].1, clipped[k].1, clipped[k + 1].1]);
                                    }
                                }
                                continue;
                            }
                            if (0..3).any(|i| {
                                checked.test(t[i], t[(i + 1) % 3], || {
                                    bent(to_screen, tri[i], tri[(i + 1) % 3], p[i], p[(i + 1) % 3], BENT_MIN)
                                })
                            }) {
                                continue;
                            }
                        }
                        draw_tri(p, v);
                    }
                }
                // On a globe, extend fill polygons bordering Mercator's north/south edge to the pole
                // (mirroring MapLibre GL JS's `Subdivider::_fillPoles`).
                if let Some(warp) = ctx.transform.warp().filter(|w| w.is_globe()) {
                    let north = (tf.tile.canonical.y == 0).then(|| warp.north_pole()).flatten();
                    let south =
                        (tf.tile.canonical.y == (1u32 << tf.tile.canonical.z) - 1).then(|| warp.south_pole()).flatten();
                    if north.is_some() || south.is_some() {
                        let tile_tris = &triangles_buf[polygon.triangles.get().cloned().unwrap_or(0..0)];
                        // Triangles around a vertex share it, so project each vertex once.
                        pole_screen.clear();
                        pole_screen.resize(points.len(), None);
                        let mut emit_pole = |ia: usize, ib: usize, pole: [f64; 2]| {
                            let (a, b) = (points[ia], points[ib]);
                            let sa = *pole_screen[ia].get_or_insert_with(|| to_screen(a));
                            let sb = *pole_screen[ib].get_or_insert_with(|| to_screen(b));
                            if !(sa[0].is_finite() && sb[0].is_finite()) {
                                return;
                            }
                            let p = [sa, sb, pole];
                            let v = match tp.as_ref().zip(pattern_size) {
                                Some((tp, sz)) => [tp.pos(sz, a, sa), tp.pos(sz, b, sb), tp.pos(sz, a, pole)],
                                None => [[0.0; 2]; 3],
                            };
                            draw_tri(p, v);
                        };
                        // Only edges on the outline of the part beyond the tile edge: an inner edge is shared
                        // by two triangles, and the triangles to the pole from both cover the same pixels
                        // that the outline's cover (GL JS clips to the tile and extends only its edge).
                        pole_edges.clear();
                        for t in tile_tris.as_chunks::<3>().0 {
                            for i in 0..3 {
                                let (ia, ib) = (t[i], t[(i + 1) % 3]);
                                let (a, b) = (points[ia], points[ib]);
                                if north.is_some() && a[1] <= 0.0 && b[1] <= 0.0 {
                                    pole_edges.push((ia, ib, true));
                                }
                                if south.is_some() && a[1] >= EXTENT && b[1] >= EXTENT {
                                    pole_edges.push((ia, ib, false));
                                }
                            }
                        }
                        let key = |&(a, b, n): &(usize, usize, bool)| (a.min(b), a.max(b), n);
                        pole_edges.sort_unstable_by_key(key);
                        let mut i = 0;
                        while i < pole_edges.len() {
                            let k = key(&pole_edges[i]);
                            let mut j = i + 1;
                            while j < pole_edges.len() && key(&pole_edges[j]) == k {
                                j += 1;
                            }
                            if j - i == 1 {
                                let (ia, ib, is_north) = pole_edges[i];
                                if let Some(pole) = if is_north { north } else { south } {
                                    emit_pole(ia, ib, pole);
                                }
                            }
                            i = j;
                        }
                    }
                }
            }
            if let Some(index) = &mut index {
                index.finish_feature(tf, f);
            }
        }
        drop(triangles_buf);
        drop(edge_cache);
        drop(outline);
        if !outlines.is_empty() {
            prepared.push(PreparedOutlines {
                mask: tf.mask,
                bucket,
                outlines,
                projected,
                projection,
                tile_clip,
                to_world,
                crs_warp,
                pattern: tp,
            });
        }
    }
    // Outlines are drawn after all fills (MapLibre's separate outline pass). Reading `occ`
    // while drawing needs it out of the target, so its culling is applied here instead.
    let (w, layer_index) = (target.w, target.layer);
    let occ = if outline_hidden && pass == Pass::Translucent { std::mem::take(&mut target.occ) } else { Vec::new() };
    let cull = target.cull;
    target.cull = cull && occ.is_empty();
    let visible = |i: usize| match (outline_hidden, pass) {
        (true, Pass::All) => !covered.get(i),
        (true, _) => occ[i] < layer_index || !cull && occ[i] != layer_index,
        _ => true,
    };
    for PreparedOutlines { mask, bucket, outlines, projected, projection, tile_clip, to_world, crs_warp, pattern } in
        prepared
    {
        let rect = mask.rectangle_clip(target.clip);
        let clip_rect = rect.unwrap_or(target.clip);
        let outline_mask = rect.is_none().then_some(mask);
        let mut cache = projected.as_slice();
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        let clip_z0 = projection.clip_z0;
        for (range, paint, pattern_size) in outlines {
            // Capture explicit projected outlines from actual ring edges, never
            // from the interior triangles (which would expose diagonals).
            #[cfg(feature = "scene-capture")]
            let stroke = match paint {
                FillPaint::Color(c)
                    if scene.is_some() && has_outline_color && ctx.transform.is_projected() && c[3] > 0.0 =>
                {
                    Some(crate::scene::rgba8(c))
                }
                _ => None,
            };
            let solid_blender = match paint {
                FillPaint::Color(color) => Some(line_segment::Blender::new(color)),
                FillPaint::Pattern { .. } => None,
            };
            for polygon in &bucket.polygons[range] {
                let is_smooth_poly = projection.is_smooth(polygon);
                if let Some(tc) = tile_clip {
                    if !bounds_overlap(polygon.bounds, tc) {
                        continue;
                    }
                } else if projection.off_screen(polygon, is_smooth_poly, &to_screen, target.clip) {
                    continue;
                }
                let points = &bucket.points[polygon.points.clone()];
                let rings = &bucket.ring_lens[polygon.ring_lens.clone()];
                let edge = projection.on_edge(polygon);
                let certified = polygon.rings && crs_warp.is_some();
                // Subdivision appends vertices used only by interior triangles.
                let points = &points[..rings.iter().sum()];
                let screen = if !edge && !cache.is_empty() {
                    let (ring, rest) = cache.split_at(points.len());
                    cache = rest;
                    ring
                } else {
                    screen.clear();
                    if let Some(q) = &projection.quad
                        && is_smooth_poly
                    {
                        screen.extend(points.iter().map(|&p| q.eval(p)));
                    } else {
                        if let Some(warp) = crs_warp.filter(|_| !edge) {
                            extend_from_crs(&mut screen, warp, bucket.polygon_crs(polygon, points.len()));
                        } else {
                            extend_screen(&mut screen, ctx.transform, points, &to_world, to_screen);
                        }
                    }
                    screen.as_slice()
                };
                if (!ctx.transform.is_projected() || is_smooth_poly || certified) && outside_clip(screen, target.clip) {
                    continue;
                }
                vary_of(&mut vary, pattern.as_ref(), pattern_size, points, screen);
                let pure_globe_outline = !edge && clip_z0.is_none() && projection.pure_globe_untranslated;
                let mut start = 0;
                for &len in rings {
                    // An open ring (a line) is closed back to its start (`_ringPathIndices`).
                    let open = len >= 2 && points[start] != points[start + len - 1];
                    // Solid Mercator, smooth projected, and on-map pure-globe outlines have no varyings, seams or bent edges.
                    if let Some(blender) = &solid_blender
                        && (!ctx.transform.is_projected() || is_smooth_poly || certified || pure_globe_outline)
                    {
                        let ring = &screen[start..start + len];
                        #[cfg(feature = "scene-capture")]
                        if let (Some(scene), Some(color)) = (scene.as_deref_mut(), stroke) {
                            scene.push_fill([0; 4], Some(color), ring, &[len], clip_rect);
                        }
                        for &[a, b] in ring.array_windows::<2>() {
                            raster::line_solid(target, clip_rect, outline_mask, &visible, a, b, blender);
                        }
                        if open {
                            raster::line_solid(
                                target,
                                clip_rect,
                                outline_mask,
                                &visible,
                                ring[len - 1],
                                ring[0],
                                blender,
                            );
                        }
                        start += len;
                        continue;
                    }
                    #[cfg(feature = "scene-capture")]
                    let mut segments = Vec::new();
                    for i in 1..len + open as usize {
                        let (a, b) = (start + i - 1, start + i % len);
                        let (mut pa, mut pb) = (points[a], points[b]);
                        let (mut sa, mut sb) = (screen[a], screen[b]);
                        let (mut va, mut vb) =
                            if pattern_size.is_some() { (vary[a], vary[b]) } else { ([0.; 2], [0.; 2]) };
                        if let Some([lo, hi]) = clip_z0 {
                            // Half-open matching GL JS `clipAntimeridian()`.
                            if (pa[0] < lo && pb[0] < lo) || (pa[0] >= hi && pb[0] >= hi) {
                                continue;
                            }
                            if pa[0] < lo || pa[0] >= hi || pb[0] < lo || pb[0] >= hi {
                                let dx = pb[0] - pa[0];
                                if dx == 0.0 {
                                    continue;
                                }
                                let (t0, t1) = if dx > 0.0 {
                                    (((lo - pa[0]) / dx).max(0.0), ((hi - pa[0]) / dx).min(1.0))
                                } else {
                                    (((hi - pa[0]) / dx).max(0.0), ((lo - pa[0]) / dx).min(1.0))
                                };
                                if t0 >= t1 {
                                    continue;
                                }
                                let lerp_p = |t: f64| [pa[0] + (pb[0] - pa[0]) * t, pa[1] + (pb[1] - pa[1]) * t];
                                let lerp_v = |t: f32| [va[0] + (vb[0] - va[0]) * t, va[1] + (vb[1] - va[1]) * t];
                                (pa, pb) = (lerp_p(t0), lerp_p(t1));
                                (sa, sb) = (to_screen(pa), to_screen(pb));
                                (va, vb) = (lerp_v(t0 as f32), lerp_v(t1 as f32));
                            }
                        }
                        // Where the tile cuts a polygon that goes on to the pole.
                        if edge
                            && pa[1] == pb[1]
                            && !(0.0 < pa[1] && pa[1] < EXTENT)
                            && ctx.transform.warp().is_some_and(|w| !w.is_globe())
                        {
                            continue;
                        }
                        if ctx.transform.is_projected() && bent(to_screen, pa, pb, sa, sb, BENT_MIN) {
                            continue;
                        }
                        #[cfg(feature = "scene-capture")]
                        if stroke.is_some() && sa.into_iter().chain(sb).all(f64::is_finite) {
                            segments.extend([sa, sb]);
                        }
                        let none = [[0.0; 2]; 2];
                        raster::line(target, &|x, y| mask.get(x, y) && visible(y * w + x), sa, sb, &mut |dist, t| {
                            let alpha = 1.0 - raster::smoothstep(0.0, 1.0, dist as f32);
                            let t = t as f32;
                            let v = [va[0] + (vb[0] - va[0]) * t, va[1] + (vb[1] - va[1]) * t];
                            Some(paint.shade(v, &none).map(|c| c * alpha))
                        });
                    }
                    #[cfg(feature = "scene-capture")]
                    if let (Some(scene), Some(color)) = (scene.as_deref_mut(), stroke)
                        && !segments.is_empty()
                    {
                        // Two-point rings keep disjoint clipped segments separate.
                        scene.items.push(crate::SceneItem::Fill {
                            color: [0; 4],
                            outline: Some(color),
                            ring_lens: vec![2; segments.len() / 2],
                            points: segments,
                            clip: clip_rect,
                        });
                    }
                    start += len;
                }
            }
        }
    }
    if !occ.is_empty() {
        target.occ = occ;
    }
    target.cull = cull;
    pass == Pass::Opaque
}

/// Tile masks of a projected output: each pixel belongs to the highest-zoom tile containing its
/// Mercator position (tile boundaries curve there, so they are not drawn as quads), unwrapped
/// to within 0.5 of `central_x` like the drawn geometry.
fn projected_masks(
    tiles: &[RenderTile],
    w: usize,
    h: usize,
    world: &crate::reproject::Warp,
    central_x: Option<f64>,
) -> Vec<Mask> {
    let mut zooms: Vec<u8> = tiles.iter().map(|t| t.canonical.z).collect();
    zooms.sort_unstable();
    zooms.reverse();
    zooms.dedup();
    // (z, x across world copies, y) → tile index.
    let index: HashMap<(u8, i64, i64), usize> = tiles
        .iter()
        .enumerate()
        .map(|(i, t)| {
            ((t.canonical.z, t.wrap as i64 * (1i64 << t.canonical.z) + t.canonical.x as i64, t.canonical.y as i64), i)
        })
        .collect();
    // Neighboring pixels mostly fall in the same tiles: the last lookup per zoom.
    type Lookup = ((i64, i64), Option<usize>);
    let mut last: Vec<Option<Lookup>> = vec![None; zooms.len()];
    Mask::from_owner_runs(w, h, tiles.len(), |emit| {
        world.for_each_owner_run(
            zooms.first().copied().unwrap_or(0),
            |m| {
                if m[0].is_nan() {
                    return u32::MAX;
                }
                let x = central_x.map_or(m[0], |c| m[0] - (m[0] - c).round());
                let found = zooms.iter().zip(&mut last).find_map(|(&z, last)| {
                    let n = (1u64 << z) as f64;
                    let key = ((x * n).floor() as i64, (m[1] * n).floor() as i64);
                    match *last {
                        Some((k, i)) if k == key => i,
                        _ => {
                            let i = index.get(&(z, key.0, key.1)).copied();
                            *last = Some((key, i));
                            i
                        }
                    }
                });
                found.map_or(u32::MAX, |i| i as u32)
            },
            emit,
        );
    })
}

pub(crate) fn dummy_tile() -> RenderTile {
    RenderTile { overscaled_z: 0, wrap: 0, canonical: crate::tile::TileId { z: 0, x: 0, y: 0 } }
}

pub fn query_fill(layer: &Layer, ctx: &Ctx, tiles: &[TileFeatures], clip: [usize; 4], index: &mut crate::FeatureIndex) {
    index.begin_layer(layer, clip);
    let has_pattern = layer.paint_properties().is_set(crate::expression::style::Paint::FillPattern);
    let pattern_prop = layer.paint(crate::expression::style::Paint::FillPattern);
    let const_pattern_ok = (has_pattern && pattern_prop.is_feature_constant()).then(|| {
        let dummy = dummy_tile();
        let v = ctx.eval(pattern_prop, None, &dummy, ctx.transform.zoom.floor());
        pattern::image_name(&v).and_then(|n| ctx.images.get(n)).is_some()
    });
    if const_pattern_ok == Some(false) {
        return;
    }
    let mut screen = Vec::new();
    for tf in tiles {
        let bucket = tf
            .cached_geometry(layer, ctx, 0.0, false)
            .unwrap_or_else(|| tf.store_geometry(layer, ctx, 0.0, false, FillBucket::new(layer, ctx, tf, 0.0)));
        if bucket.groups.is_empty() {
            continue;
        }
        index.begin_tile(tf.mask);
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let world = ctx.tile_to_world(&tf.tile);
        let to_world = move |p| {
            let w = world(p);
            [w[0] + tr[0], w[1] + tr[1]]
        };
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        let tile_clip = TileClipInv::new(&to_screen, clip).and_then(|inv| inv.padded(2.0));
        for (i, polygons) in &bucket.groups {
            if let Some(tc) = tile_clip
                && !polygons.clone().any(|pi| bounds_overlap(bucket.polygons[pi].bounds, tc))
            {
                continue;
            }
            let f = &bucket.features[*i];
            if has_pattern && const_pattern_ok.is_none() {
                let v = ctx.eval_paint(layer, pattern_prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                if pattern::image_name(&v).and_then(|n| ctx.images.get(n)).is_none() {
                    continue;
                }
            }
            for poly_idx in polygons.clone() {
                let polygon = &bucket.polygons[poly_idx];
                let points = &bucket.points[polygon.points.clone()];
                let ring_lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                screen.clear();
                extend_screen(&mut screen, ctx.transform, points, &to_world, to_screen);
                if outside_clip(&screen, clip) {
                    continue;
                }
                index.fill_rings(&screen, ring_lens);
            }
            index.finish_feature(tf, f);
        }
    }
}

/// Index only `subset` (`(tile, feat_idx)` pairs in ascending `(tile_rank, feat_idx)` order)
/// into an already-started delta `FeatureIndex` layer.
pub fn query_fill_subset(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    subset: &[(RenderTile, usize)],
    index: &mut crate::FeatureIndex,
) {
    let has_pattern = layer.paint_properties().is_set(crate::expression::style::Paint::FillPattern);
    let pattern_prop = layer.paint(crate::expression::style::Paint::FillPattern);
    let const_pattern_ok = (has_pattern && pattern_prop.is_feature_constant()).then(|| {
        let dummy = dummy_tile();
        let v = ctx.eval(pattern_prop, None, &dummy, ctx.transform.zoom.floor());
        pattern::image_name(&v).and_then(|n| ctx.images.get(n)).is_some()
    });
    if const_pattern_ok == Some(false) {
        return;
    }
    let mut screen = Vec::new();
    for tf in tiles {
        let mut feat_indices = subset.iter().filter(|&&(t, _)| t == tf.tile).map(|&(_, i)| i).peekable();
        if feat_indices.peek().is_none() {
            continue;
        }
        let bucket = tf
            .cached_geometry(layer, ctx, 0.0, false)
            .unwrap_or_else(|| tf.store_geometry(layer, ctx, 0.0, false, FillBucket::new(layer, ctx, tf, 0.0)));
        if bucket.groups.is_empty() {
            continue;
        }
        index.begin_tile(tf.mask);
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let world = ctx.tile_to_world(&tf.tile);
        let to_world = move |p| {
            let w = world(p);
            [w[0] + tr[0], w[1] + tr[1]]
        };
        let to_screen = |p: [f64; 2]| ctx.transform.world_to_screen(to_world(p));
        let tile_clip = TileClipInv::new(&to_screen, clip).and_then(|inv| inv.padded(2.0));
        for feat_idx in feat_indices {
            let Ok(slot) = bucket.features.binary_search_by_key(&feat_idx, |f| f.index) else {
                continue;
            };
            let Ok(gidx) = bucket.groups.binary_search_by_key(&slot, |(i, _)| *i) else {
                continue;
            };
            let (_, polygons) = &bucket.groups[gidx];
            if let Some(tc) = tile_clip
                && !polygons.clone().any(|pi| bounds_overlap(bucket.polygons[pi].bounds, tc))
            {
                continue;
            }
            let f = &bucket.features[slot];
            if has_pattern && const_pattern_ok.is_none() {
                let v = ctx.eval_paint(layer, pattern_prop, Some(f), &tf.tile, tf.tile.overscaled_z as f64);
                if pattern::image_name(&v).and_then(|n| ctx.images.get(n)).is_none() {
                    continue;
                }
            }
            for poly_idx in polygons.clone() {
                let polygon = &bucket.polygons[poly_idx];
                let points = &bucket.points[polygon.points.clone()];
                let ring_lens = &bucket.ring_lens[polygon.ring_lens.clone()];
                screen.clear();
                extend_screen(&mut screen, ctx.transform, points, &to_world, to_screen);
                if outside_clip(&screen, clip) {
                    continue;
                }
                index.fill_rings(&screen, ring_lens);
            }
            index.finish_feature(tf, f);
        }
    }
}

/// Index only `subset` (`(tile, feat_idx)` pairs in ascending `(tile_rank, feat_idx)` order)
/// into an already-started delta `FeatureIndex` layer.
pub fn query_circle_subset(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    subset: &[(RenderTile, usize)],
    index: &mut crate::FeatureIndex,
) {
    use ex::style::Paint;
    let dpr = ctx.transform.pixel_ratio;
    let const_size = (layer.paint(Paint::CircleRadius).is_feature_constant()
        && layer.paint(Paint::CircleStrokeWidth).is_feature_constant())
    .then(|| {
        let dummy = dummy_tile();
        let r = num(&ctx.eval(layer.paint(Paint::CircleRadius), None, &dummy, ctx.transform.zoom)) as f32;
        let sw = num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, &dummy, ctx.transform.zoom)) as f32;
        (r, sw)
    });
    for tf in tiles {
        let mut feat_indices = subset.iter().filter(|&&(t, _)| t == tf.tile).map(|&(_, i)| i).peekable();
        if feat_indices.peek().is_none() {
            continue;
        }
        let tr = ctx.translate(layer, "circle", &tf.tile);
        let to_world = ctx.tile_to_world(&tf.tile);
        for feat_idx in feat_indices {
            let Some(bf) = ctx.prepare_bucket_feature(layer, tf, feat_idx) else {
                continue;
            };
            let size = match const_size {
                Some((r, sw)) => (r + sw) as f64 * dpr,
                None => {
                    let r = num(&ctx.paint(layer, Paint::CircleRadius, Some(&bf), &tf.tile)) as f32;
                    let sw = num(&ctx.paint(layer, Paint::CircleStrokeWidth, Some(&bf), &tf.tile)) as f32;
                    (r + sw) as f64 * dpr
                }
            };
            for pt in tf.points_in_tile(feat_idx) {
                let w = to_world(pt);
                let Some(c) = ctx.transform.on_map(w) else {
                    continue;
                };
                let c = if tr == [0.0; 2] { c } else { ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]]) };
                if !c[0].is_finite() {
                    continue;
                }
                index.circle(c, size);
            }
            index.finish_feature(tf, &bf);
        }
    }
}

pub fn query_circle(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
    index: &mut crate::FeatureIndex,
) {
    index.begin_layer(layer, clip);
    use ex::style::Paint;
    let dpr = ctx.transform.pixel_ratio;
    let sort_tiles =
        tiles.len() > 1 && !layer.layout(crate::expression::style::Layout::CircleSortKey).is_feature_constant();
    let const_size = (layer.paint(Paint::CircleRadius).is_feature_constant()
        && layer.paint(Paint::CircleStrokeWidth).is_feature_constant())
    .then(|| {
        let dummy = dummy_tile();
        let r = num(&ctx.eval(layer.paint(Paint::CircleRadius), None, &dummy, ctx.transform.zoom)) as f32;
        let sw = num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, &dummy, ctx.transform.zoom)) as f32;
        (r, sw)
    });
    let const_pad = const_size.and_then(|(r, sw)| circle_paint_pad_px(r as f64, sw as f64, dpr));
    let mut index_feature =
        |tf: &TileFeatures, to_world: &dyn Fn([f64; 2]) -> [f64; 2], tr: [f64; 2], f: &BucketFeature, size: f64| {
            for pt in tf.points_in_tile(f.index) {
                let w = to_world(pt);
                let Some(c) = ctx.transform.on_map(w) else {
                    continue;
                };
                let c = if tr == [0.0; 2] { c } else { ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]]) };
                if !c[0].is_finite() {
                    continue;
                }
                index.circle(c, size);
            }
            index.finish_feature(tf, f);
        };
    let mut batches = Vec::new();
    for tf in tiles {
        let tr = ctx.translate(layer, "circle", &tf.tile);
        let raw_bounds = match const_pad.map(|pad| circle_raw_clip(ctx, tf, tr, clip, pad)) {
            Some(RawTileClip::Empty) => continue,
            Some(RawTileClip::Bounds(b)) => Some(b),
            Some(RawTileClip::All) | None => None,
        };
        let features = ctx.bucket_features_in_bounds(layer, tf, Some("circle-sort-key"), raw_bounds);
        if features.is_empty() {
            continue;
        }
        let to_world = ctx.tile_to_world(&tf.tile);
        let size_of = |f: &BucketFeature| match const_size {
            Some((r, sw)) => (r + sw) as f64 * dpr,
            None => {
                let r = num(&ctx.paint(layer, Paint::CircleRadius, Some(f), &tf.tile)) as f32;
                let sw = num(&ctx.paint(layer, Paint::CircleStrokeWidth, Some(f), &tf.tile)) as f32;
                (r + sw) as f64 * dpr
            }
        };
        if sort_tiles {
            let sizes: Vec<f64> = features.iter().map(size_of).collect();
            batches.push((tf, to_world, tr, features, sizes));
        } else {
            for f in &features {
                index_feature(tf, &to_world, tr, f, size_of(f));
            }
        }
    }
    let mut runs = Vec::new();
    for (tf, to_world, tr, features, sizes) in &batches {
        let mut offset = 0;
        for run in features.chunk_by(|a, b| a.sort_key == b.sort_key) {
            let end = offset + run.len();
            runs.push((*tf, to_world, *tr, run, &sizes[offset..end]));
            offset = end;
        }
    }
    runs.sort_by(|(_, _, _, a, _), (_, _, _, b, _)| {
        a[0].sort_key.partial_cmp(&b[0].sort_key).unwrap_or(std::cmp::Ordering::Equal)
    });
    for (tf, to_world, tr, run, sizes) in runs {
        for (f, &size) in run.iter().zip(sizes) {
            index_feature(tf, to_world, tr, f, size);
        }
    }
}

/// Conservative physical-pixel padding beyond raw feature geometry for a circle layer's
/// painted output (radius + stroke width + subpixel/AA margin).
pub(crate) fn circle_paint_pad_px(radius: f64, stroke_width: f64, dpr: f64) -> Option<f64> {
    if !(radius >= 0.0 && stroke_width >= 0.0 && (radius + stroke_width).is_finite() && dpr.is_finite() && dpr > 0.0) {
        return None;
    }
    Some((radius + stroke_width) * dpr + 2.0)
}

/// Conservative physical-pixel padding for a fill layer's painted output (interior + 1px AA outline).
pub(crate) const FILL_PAINT_PAD_PX: f64 = 2.0;

/// Conservative physical-pixel padding for a line layer's painted output.
///
/// Separate from picking (`query::LayerIndex`), which clips to the buffered centerline and omits
/// miter spikes, blur, and antialias outlines. Matches `line.rs` extrusion bounds:
/// - `outset = gap/2 + width * (if gap > 0 { 1 } else { 0.5 }) + 0.5 / dpr`
/// - join extrusion is bounded by `miter_limit.max(2.05)` (miter/bevel) or `round_limit.max(2.05)`
///   (round), which also covers `i8` extrusion quantization (`128 / 63 ≈ 2.032`) and square caps (`√2`)
/// - offset extrusion is bounded by `|offset| * 2.05` (`MAX_OFFSET_MITER_LENGTH = 2.0`)
#[allow(clippy::too_many_arguments)]
pub(crate) fn line_paint_pad_px(
    width: f64,
    gap: f64,
    offset: f64,
    blur: f64,
    join: Option<&str>,
    miter_limit: f64,
    round_limit: f64,
    dpr: f64,
) -> Option<f64> {
    if ![width, gap, offset, blur, miter_limit, round_limit, dpr].iter().all(|v| v.is_finite())
        || width < 0.0
        || gap < 0.0
        || blur < 0.0
        || !(dpr > 0.0)
    {
        return None;
    }
    let half_stroke = if gap > 0.0 { gap * 0.5 + width } else { width * 0.5 };
    let outset = half_stroke + 0.5 / dpr;
    let join_scale = match join {
        Some("miter") | Some("bevel") => miter_limit.max(2.05),
        Some("round") => round_limit.max(2.05),
        _ => miter_limit.max(round_limit).max(2.05),
    };
    let pad = (outset * join_scale + offset.abs() * 2.05 + blur) * dpr + 2.5;
    pad.is_finite().then_some(pad)
}

/// Conservative feature-constant paint padding `(pad_px, translate_world)` for a style layer.
/// Returns `None` when the layer's painted extent cannot be bounded conservatively without
/// per-feature evaluation (e.g. symbol/heatmap, transitioning size, rounded fill corners,
/// or data-driven circle/line dimensions).
pub(crate) fn constant_layer_paint_extent(
    layer: &Layer,
    ctx: &Ctx,
    tile: &RenderTile,
    transitioning: bool,
) -> Option<(f64, [f64; 2])> {
    use crate::LayerType;
    use crate::expression::style::{Layout, Paint};
    let dpr = ctx.transform.pixel_ratio;
    let zoom = ctx.transform.zoom;
    let (pad_px, tr) = match layer.layer_type() {
        LayerType::Circle => {
            if transitioning
                || !layer.paint(Paint::CircleRadius).is_feature_constant()
                || !layer.paint(Paint::CircleStrokeWidth).is_feature_constant()
            {
                return None;
            }
            let r = num(&ctx.eval(layer.paint(Paint::CircleRadius), None, tile, zoom));
            let sw = num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, tile, zoom));
            (circle_paint_pad_px(r, sw, dpr)?, ctx.translate(layer, "circle", tile))
        }
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return None;
            }
            (FILL_PAINT_PAD_PX, ctx.translate(layer, "fill", tile))
        }
        LayerType::Line => {
            if transitioning
                || !layer.paint(Paint::LineWidth).is_feature_constant()
                || !layer.paint(Paint::LineGapWidth).is_feature_constant()
                || !layer.paint(Paint::LineOffset).is_feature_constant()
                || !layer.paint(Paint::LineBlur).is_feature_constant()
                || !layer.layout(Layout::LineJoin).is_feature_constant()
                || !layer.layout(Layout::LineMiterLimit).is_feature_constant()
                || !layer.layout(Layout::LineRoundLimit).is_feature_constant()
            {
                return None;
            }
            let width = num(&ctx.eval(layer.paint(Paint::LineWidth), None, tile, zoom));
            let gap = num(&ctx.eval(layer.paint(Paint::LineGapWidth), None, tile, zoom));
            let offset = num(&ctx.eval(layer.paint(Paint::LineOffset), None, tile, zoom));
            let blur = num(&ctx.eval(layer.paint(Paint::LineBlur), None, tile, zoom));
            let join = ctx.eval(layer.layout(Layout::LineJoin), None, tile, zoom);
            let miter = num(&ctx.eval(layer.layout(Layout::LineMiterLimit), None, tile, zoom));
            let round = num(&ctx.eval(layer.layout(Layout::LineRoundLimit), None, tile, zoom));
            let pad = line_paint_pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr)?;
            (pad, ctx.translate(layer, "line", tile))
        }
        _ => return None,
    };
    (pad_px.is_finite() && tr[0].is_finite() && tr[1].is_finite()).then_some((pad_px, tr))
}

/// Whether any geometry-sizing paint property of `layer` depends on `feature-state`
/// (requiring both pre- and post-mutation dirty bounds and a per-layer `LayerIndex` refresh).
pub(crate) fn layer_size_depends_on_feature_state(layer: &Layer) -> bool {
    use crate::LayerType;
    use crate::expression::{analysis::Dependencies as D, style::Paint};
    match layer.layer_type() {
        LayerType::Circle => {
            layer.paint(Paint::CircleRadius).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::CircleStrokeWidth).dependencies().contains(D::FEATURE_STATE)
        }
        LayerType::Line => {
            layer.paint(Paint::LineWidth).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineGapWidth).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineOffset).dependencies().contains(D::FEATURE_STATE)
                || layer.paint(Paint::LineBlur).dependencies().contains(D::FEATURE_STATE)
        }
        _ => false,
    }
}

/// Whether `feature-state` can change what queries find in `layer`: the size of its shapes, or
/// whether a fill's pattern resolves (`query_fill` leaves out polygons without their image).
pub(crate) fn layer_queries_depend_on_feature_state(layer: &Layer) -> bool {
    use crate::expression::{analysis::Dependencies as D, style::Paint};
    layer_size_depends_on_feature_state(layer)
        || (layer.layer_type() == &crate::LayerType::Fill
            && layer.paint(Paint::FillPattern).dependencies().contains(D::FEATURE_STATE))
}

/// World-space translation `[tx, ty]` for a dirty-region-eligible layer type (`Circle`, `Fill`, `Line`).
/// Returns `None` for unsupported layer types (e.g. `Symbol`, `Heatmap`) or non-finite values.
pub(crate) fn layer_paint_translate(layer: &Layer, ctx: &Ctx, tile: &RenderTile) -> Option<[f64; 2]> {
    use crate::LayerType;
    use crate::expression::style::Paint;
    let kind = match layer.layer_type() {
        LayerType::Circle => "circle",
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return None;
            }
            "fill"
        }
        LayerType::Line => "line",
        _ => return None,
    };
    let tr = ctx.translate(layer, kind, tile);
    (tr[0].is_finite() && tr[1].is_finite()).then_some(tr)
}

/// Evaluate conservative physical-pixel paint padding for one matched source feature `f` in `layer`.
///
/// Returns `Ok(None)` when `f` is excluded by `layer.filter()`, `Ok(Some(pad_px))` with the
/// conservative paint padding under the current `ctx` state, or `Err(())` when the layer is
/// ineligible (transitioning, unsupported type, or non-finite size).
#[allow(clippy::too_many_arguments)]
pub(crate) fn feature_layer_paint_pad_px(
    layer: &Layer,
    ctx: &Ctx,
    tile: &RenderTile,
    extent: u32,
    feat_index: usize,
    f: &crate::mvt::Feature,
    transitioning: bool,
) -> Result<Option<f64>, ()> {
    use crate::LayerType;
    use crate::expression::style::{Layout, Paint};
    if transitioning || extent == 0 {
        return Err(());
    }
    let scale = EXTENT / extent as f64;
    let canonical = Ctx::canonical(tile);
    let mut id = f.id.clone();
    let mut feature = ex::Feature::new(f.properties.clone());
    feature.id = id.as_ref().map(crate::mvt::FeatureId::to_value);
    feature.geometry_type = Some(geometry_type(f.ty));
    let input = HostShape { geometry: &f.geometry, ty: f.ty, scale, tile: canonical };
    let row = ex::spatial::SpatialRow::new(feat_index, &input);
    if let Some(filter) = layer.filter() {
        let zoom = tile.overscaled_z as f64;
        let eval_ctx = ctx.eval_context(zoom).with_feature(&feature);
        if !filter.evaluate_spatial(&eval_ctx, &row).is_truthy() {
            return Ok(None);
        }
    }
    let needs_geometry = ctx
        .bucket_inputs
        .and_then(|b| b.get(&layer.bucket_id))
        .map_or_else(|| BucketInputs::retains_geometry(layer), |g| g.geometry_readers != 0);
    let spatial = needs_geometry.then(|| Box::new(input.store()));
    layer.promote_bucket_id(&mut feature);
    if layer.promote_id.is_some() {
        id = feature.id.clone().map(crate::mvt::FeatureId::from);
    }
    let bf = BucketFeature { feature, id, ty: f.ty, sort_key: 0.0, index: feat_index, spatial };
    let dpr = ctx.transform.pixel_ratio;
    let pad = match layer.layer_type() {
        LayerType::Circle => {
            let r = num(&ctx.paint(layer, Paint::CircleRadius, Some(&bf), tile));
            let sw = num(&ctx.paint(layer, Paint::CircleStrokeWidth, Some(&bf), tile));
            circle_paint_pad_px(r, sw, dpr).ok_or(())?
        }
        LayerType::Fill => {
            if layer.paint_properties().is_set(Paint::FillRoundedCornerDistance) {
                return Err(());
            }
            FILL_PAINT_PAD_PX
        }
        LayerType::Line => {
            let width = num(&ctx.paint(layer, Paint::LineWidth, Some(&bf), tile));
            let gap = num(&ctx.paint(layer, Paint::LineGapWidth, Some(&bf), tile));
            let offset = num(&ctx.paint(layer, Paint::LineOffset, Some(&bf), tile));
            let blur = num(&ctx.paint(layer, Paint::LineBlur, Some(&bf), tile));
            let join = ctx.layout(layer, Layout::LineJoin, Some(&bf), tile);
            let miter = num(&ctx.layout(layer, Layout::LineMiterLimit, Some(&bf), tile));
            let round = num(&ctx.layout(layer, Layout::LineRoundLimit, Some(&bf), tile));
            line_paint_pad_px(width, gap, offset, blur, join.as_str(), miter, round, dpr).ok_or(())?
        }
        _ => return Err(()),
    };
    Ok(Some(pad))
}

/// Optional per-layer paint-padding bound for flat-Mercator early culling:
/// - `Observe(&mut f64)`: full-frame render that will be retained; records the maximum
///   conservative paint padding across every drawn feature in the layer (`f64::INFINITY` if
///   unbounded or non-finite).
/// - `Clip(f64)`: dirty-region redraw reusing that bound (updated with post-mutation
///   `feature-state` or edited GeoJSON pads) so data-driven and `feature-state`-sized layers can
///   cull off-clip features before building `BucketFeature`s or evaluating `PaintScan`.
pub(crate) enum PaintPadHint<'a> {
    Observe(&'a mut f64),
    Clip(f64),
}

pub use line::{draw_line, query_line, query_line_subset};

// A map-aligned circle on a globe uses the same subdivided tangent plane
// for rasterization and picking. Omit any quad crossing the horizon.
const CIRCLE_STEPS: usize = 4;
pub(crate) type CircleGrid = [[Option<[f64; 2]>; CIRCLE_STEPS + 1]; CIRCLE_STEPS + 1];

pub(crate) fn circle_triangles(grid: &CircleGrid) -> impl Iterator<Item = ([[f64; 2]; 3], [[f32; 2]; 3])> {
    let coord = |i| -1. + 2. * i as f32 / CIRCLE_STEPS as f32;
    (0..CIRCLE_STEPS).flat_map(move |y| {
        (0..CIRCLE_STEPS)
            .filter_map(move |x| {
                let (a, b, c, d) = (grid[y][x]?, grid[y][x + 1]?, grid[y + 1][x + 1]?, grid[y + 1][x]?);
                let (u, v, s, t) = (coord(x), coord(y), coord(x + 1), coord(y + 1));
                Some([([a, b, c], [[u, v], [s, v], [s, t]]), ([a, c, d], [[u, v], [s, t], [u, t]])])
            })
            .flatten()
    })
}

/// Result of mapping a padded screen clip rectangle into raw MVT tile coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawTileClip {
    /// Entire tile is inside the padded clip (or bounds cannot be narrowed safely): skip per-feature checks.
    All,
    /// Padded clip misses the tile's owned `[0, EXTENT)^2` interior completely.
    Empty,
    /// Conservative inclusive bounds `[min_x, min_y, max_x, max_y]` in raw MVT coordinates.
    Bounds([i32; 4]),
}

/// Conservatively map `clip` (expanded by `pad_px` physical pixels on all sides) into raw MVT
/// integer coordinates for a flat Mercator tile translated by `tr` world pixels.
fn circle_raw_clip(ctx: &Ctx, tf: &TileFeatures, tr: [f64; 2], clip: [usize; 4], pad_px: f64) -> RawTileClip {
    if ctx.transform.is_projected() || tf.layer.extent == 0 || !pad_px.is_finite() || pad_px < 0.0 {
        return RawTileClip::All;
    }
    let scale = EXTENT / tf.layer.extent as f64;
    let s = ctx.tile_px(&tf.tile) / EXTENT;
    if !(scale.is_finite() && scale > 0.0 && s.is_finite() && s > 0.0) {
        return RawTileClip::All;
    }
    let o = ctx.tile_origin(&tf.tile);
    let [x0, y0, x1, y1] = clip.map(|v| v as f64);
    let pad = pad_px;
    let corners = [[x0 - pad, y0 - pad], [x1 + pad, y0 - pad], [x1 + pad, y1 + pad], [x0 - pad, y1 + pad]];
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for sc in corners {
        let w = ctx.transform.screen_to_world(sc);
        let tx = (w[0] - tr[0] - o[0]) / s;
        let ty = (w[1] - tr[1] - o[1]) / s;
        if !(tx.is_finite() && ty.is_finite()) {
            return RawTileClip::All;
        }
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    if max_x < 0.0 || min_x >= EXTENT || max_y < 0.0 || min_y >= EXTENT {
        return RawTileClip::Empty;
    }
    if min_x <= 0.0 && max_x >= EXTENT && min_y <= 0.0 && max_y >= EXTENT {
        return RawTileClip::All;
    }
    let tx0 = min_x.max(0.0);
    let ty0 = min_y.max(0.0);
    let tx1 = max_x.min(EXTENT);
    let ty1 = max_y.min(EXTENT);
    let rx0 = ((tx0 - 1.0) / scale).floor();
    let ry0 = ((ty0 - 1.0) / scale).floor();
    let rx1 = ((tx1 + 1.0) / scale).ceil();
    let ry1 = ((ty1 + 1.0) / scale).ceil();
    if [rx0, ry0, rx1, ry1].iter().all(|&v| v.is_finite() && v >= i32::MIN as f64 && v <= i32::MAX as f64) {
        RawTileClip::Bounds([rx0 as i32, ry0 as i32, rx1 as i32, ry1 as i32])
    } else {
        RawTileClip::All
    }
}

pub fn draw_circle(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    mut index: Option<&mut crate::FeatureIndex>,
    mut pad_hint: Option<PaintPadHint<'_>>,
    #[cfg(feature = "scene-capture")] mut scene: Option<&mut crate::Scene>,
) {
    if let Some(index) = &mut index {
        index.begin_layer(layer, target.clip);
    }
    use ex::style::Paint;
    const KEYS: [Paint; 7] = [
        Paint::CircleRadius,
        Paint::CircleBlur,
        Paint::CircleStrokeWidth,
        Paint::CircleColor,
        Paint::CircleOpacity,
        Paint::CircleStrokeColor,
        Paint::CircleStrokeOpacity,
    ];
    #[derive(Clone, Copy)]
    struct CirclePaint {
        radius: f32,
        blur: f32,
        stroke_width: f32,
        fill: Rgba,
        stroke: Rgba,
    }
    let paint_from = |row: &[Value]| CirclePaint {
        radius: num(&row[0]) as f32,
        blur: num(&row[1]) as f32,
        stroke_width: num(&row[2]) as f32,
        fill: color(&row[3], num(&row[4])),
        stroke: color(&row[5], num(&row[6])),
    };
    let dpr = ctx.transform.pixel_ratio;
    let sort_tiles =
        tiles.len() > 1 && !layer.layout(crate::expression::style::Layout::CircleSortKey).is_feature_constant();
    let transitioning = ctx.has_paint_transition(layer.index);
    let shared_paint = !transitioning && KEYS.iter().all(|&k| layer.paint(k).is_feature_constant());
    let shared = shared_paint.then(|| {
        let dummy = dummy_tile();
        let row = KEYS.map(|k| ctx.eval(layer.paint(k), None, &dummy, ctx.transform.zoom));
        paint_from(&row)
    });
    let const_circle_size = (!transitioning
        && !ctx.transform.is_projected()
        && layer.paint(Paint::CircleRadius).is_feature_constant()
        && layer.paint(Paint::CircleStrokeWidth).is_feature_constant())
    .then(|| {
        let (radius, stroke_width) = match shared {
            Some(p) => (p.radius as f64, p.stroke_width as f64),
            None => {
                let dummy = dummy_tile();
                (
                    num(&ctx.eval(layer.paint(Paint::CircleRadius), None, &dummy, ctx.transform.zoom)),
                    num(&ctx.eval(layer.paint(Paint::CircleStrokeWidth), None, &dummy, ctx.transform.zoom)),
                )
            }
        };
        circle_paint_pad_px(radius, stroke_width, dpr)
    })
    .flatten();
    #[cfg(feature = "scene-capture")]
    let const_circle_size = if scene.is_some() { None } else { const_circle_size };
    if let Some(PaintPadHint::Observe(max_pad)) = &mut pad_hint {
        if transitioning || ctx.transform.is_projected() {
            **max_pad = f64::INFINITY;
        } else if let Some(pad) = const_circle_size {
            **max_pad = max_pad.max(pad);
        }
    }
    let clip_pad_px = const_circle_size.or_else(|| match &pad_hint {
        Some(PaintPadHint::Clip(pad)) if !transitioning && !ctx.transform.is_projected() && pad.is_finite() => {
            Some(*pad)
        }
        _ => None,
    });
    #[cfg(feature = "scene-capture")]
    let clip_pad_px = if scene.is_some() { None } else { clip_pad_px };
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut scan = None;
    let globe_warp = ctx.transform.warp().filter(|w| w.is_globe());
    let pitch_with_map = globe_warp.is_some()
        && ctx.paint(layer, crate::expression::style::Paint::CirclePitchAlignment, None, &dummy_tile()).as_str()
            == Some("map");
    let scale_with_map = globe_warp.is_some()
        && ctx.paint(layer, crate::expression::style::Paint::CirclePitchScale, None, &dummy_tile()).as_str()
            != Some("viewport");
    let mut draw_feature = |target: &mut Target,
                            tf: &TileFeatures,
                            to_world: &dyn Fn([f64; 2]) -> [f64; 2],
                            tr: [f64; 2],
                            f: &BucketFeature,
                            p: CirclePaint| {
        let CirclePaint { radius, blur, stroke_width, fill, stroke } = p;
        let base_size = (radius + stroke_width) as f64 * dpr;
        let aa_blur = -(1.0 / dpr as f32 / (radius + stroke_width)).max(blur);
        // The color where `opacity_t` is 1 and `color_t` 0 (see `shade`), with its visibility.
        let interior: Rgba = std::array::from_fn(|k| 1.0 * (fill[k] + (stroke[k] - fill[k]) * 0.0));
        let interior = interior.iter().any(|&x| x >= 0.5 / 255.0).then_some(interior);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let circle4 = x4::Circle::new(fill, stroke, radius, stroke_width, aa_blur, interior);
        for pt in tf.points_in_tile(f.index) {
            let w = to_world(pt);
            let Some(c) = ctx.transform.on_map(w) else {
                continue;
            };
            let shifted = [w[0] + tr[0], w[1] + tr[1]];
            let c = if tr == [0.0; 2] { c } else { ctx.transform.world_to_screen(shifted) };
            if !c[0].is_finite() {
                continue;
            }
            let mut shade = |e: &[f32; 2]| {
                let len2 = e[0] * e[0] + e[1] * e[1];
                // Outside the unit circle `opacity_t` is 0 (`aa_blur` < 0), so nothing is drawn.
                if len2 >= 1.0 {
                    return None;
                }
                let len = len2.sqrt();
                // `smoothstep(0, aa_blur, x)` is 1 for x <= aa_blur < 0: x / aa_blur >= 1.
                if stroke_width < 0.01 && aa_blur.is_finite() && len - 1.0 <= aa_blur {
                    return interior;
                }
                let opacity_t = raster::smoothstep(0.0, aa_blur, len - 1.0);
                let color_t = if stroke_width < 0.01 {
                    0.0
                } else {
                    raster::smoothstep(aa_blur, 0.0, len - radius / (radius + stroke_width))
                };
                let c: Rgba = std::array::from_fn(|k| opacity_t * (fill[k] + (stroke[k] - fill[k]) * color_t));
                (c.iter().any(|&x| x >= 0.5 / 255.0)).then_some(c)
            };
            if let Some(warp) = globe_warp
                && pitch_with_map
            {
                // `circle-pitch-alignment: map` on a globe: subdivide `[-1, 1]^2` onto the
                // sphere's surface tangent frame (`granularitySettingsGlobe.circle = 3`).
                let m = [shifted[0] / ctx.transform.world_size, shifted[1] / ctx.transform.world_size];
                let persp = warp.globe_perspective_scale(m);
                let mut angle_scale = (radius + stroke_width) as f64 / warp.globe_radius_px().max(1e-6);
                if !scale_with_map {
                    angle_scale /= persp;
                }
                const N: usize = CIRCLE_STEPS;
                let mut grid = [[None; N + 1]; N + 1];
                for gy in 0..=N {
                    let ey = -1.0 + 2.0 * gy as f64 / N as f64;
                    for gx in 0..=N {
                        let ex = -1.0 + 2.0 * gx as f64 / N as f64;
                        grid[gy][gx] = warp.globe_rotate_to_screen(m, ex * angle_scale, ey * angle_scale);
                    }
                }
                for (p, uv) in circle_triangles(&grid) {
                    raster::triangle(target, None, p, uv, &mut shade);
                }
                if let Some(index) = &mut index {
                    index.globe_circle(c, grid);
                }
                continue;
            }
            let size = match globe_warp {
                Some(warp) if scale_with_map => {
                    let m = [shifted[0] / ctx.transform.world_size, shifted[1] / ctx.transform.world_size];
                    base_size * warp.globe_perspective_scale(m)
                }
                _ => base_size,
            };
            if let Some(index) = &mut index {
                index.circle(c, size);
            }
            #[cfg(feature = "scene-capture")]
            if let Some(scene) = scene.as_deref_mut() {
                scene.push_circle(
                    c,
                    f64::from(radius) * dpr,
                    crate::scene::rgba8(fill),
                    crate::scene::rgba8(stroke),
                    f64::from(stroke_width) * dpr,
                );
            }
            let q = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
            let pos = q.map(|e| [c[0] + e[0] * size, c[1] + e[1] * size]);
            let v = q.map(|e| [e[0] as f32, e[1] as f32]);
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                let mut shade4 = |e: &[core::arch::wasm32::v128; 2], k: &x4::K| circle4.shade(e, k);
                x4::triangle(target, None, [pos[0], pos[1], pos[2]], [v[0], v[1], v[2]], &mut shade, &mut shade4);
                x4::triangle(target, None, [pos[0], pos[2], pos[3]], [v[0], v[2], v[3]], &mut shade, &mut shade4);
            }
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            {
                raster::triangle(target, None, [pos[0], pos[1], pos[2]], [v[0], v[1], v[2]], &mut shade);
                raster::triangle(target, None, [pos[0], pos[2], pos[3]], [v[0], v[2], v[3]], &mut shade);
            }
        }
        if let Some(index) = &mut index {
            index.finish_feature(tf, f);
        }
    };
    let observe_per_feature = matches!(pad_hint, Some(PaintPadHint::Observe(_))) && const_circle_size.is_none();
    let mut batches = Vec::new();
    for tf in tiles {
        let tr = ctx.translate(layer, "circle", &tf.tile);
        let raw_bounds = match clip_pad_px.map(|pad| circle_raw_clip(ctx, tf, tr, target.clip, pad)) {
            Some(RawTileClip::Empty) => continue,
            Some(RawTileClip::Bounds(b)) => Some(b),
            Some(RawTileClip::All) | None => None,
        };
        let features = ctx.bucket_features_in_bounds(layer, tf, Some("circle-sort-key"), raw_bounds);
        if features.is_empty() {
            continue;
        }
        let to_world = ctx.tile_to_world(&tf.tile);
        if !transitioning && shared.is_none() && scan.is_none() {
            let plan = layer.circle_plan.get_or_init(|| Box::new(layer.property_plan(KEYS)));
            scan = Some(PaintScan::new(ctx, layer, plan, &env));
        }
        let mut eval_paint = |scan: &mut Option<PaintScan<'_>>, f: &BucketFeature| {
            let p = if let Some(p) = shared {
                p
            } else if transitioning {
                let row = KEYS.map(|k| ctx.paint(layer, k, Some(f), &tf.tile));
                paint_from(&row)
            } else {
                let scan = scan.as_mut().expect("circle scan initialized");
                paint_from(scan.evaluate(f))
            };
            if observe_per_feature && let Some(PaintPadHint::Observe(max_pad)) = &mut pad_hint {
                match circle_paint_pad_px(f64::from(p.radius), f64::from(p.stroke_width), dpr) {
                    Some(pad) => **max_pad = max_pad.max(pad),
                    None => **max_pad = f64::INFINITY,
                }
            }
            p
        };
        if sort_tiles {
            let paints: Vec<CirclePaint> = features.iter().map(|f| eval_paint(&mut scan, f)).collect();
            batches.push((tf, to_world, tr, features, paints));
        } else {
            for f in &features {
                let p = eval_paint(&mut scan, f);
                draw_feature(target, tf, &to_world, tr, f, p);
            }
        }
    }

    // Each tile is already sorted. Stable sorting equal-key runs preserves
    // tile order on ties and keeps the paint bindings with their source tile.
    let mut runs = Vec::new();
    for (tf, to_world, tr, features, paints) in &batches {
        let mut offset = 0;
        for run in features.chunk_by(|a, b| a.sort_key == b.sort_key) {
            let end = offset + run.len();
            runs.push((*tf, to_world, *tr, run, &paints[offset..end]));
            offset = end;
        }
    }
    runs.sort_by(|(_, _, _, a, _), (_, _, _, b, _)| {
        a[0].sort_key.partial_cmp(&b[0].sort_key).unwrap_or(std::cmp::Ordering::Equal)
    });
    for (tf, to_world, tr, run, paints) in runs {
        for (f, &p) in run.iter().zip(paints) {
            draw_feature(target, tf, to_world, tr, f, p);
        }
    }
}

/// Clip a tile-space triangle (carrying its varying) to `x ∈ [lo, hi]` for zoom-0 globe antimeridian clipping.
fn clip_tri_x(tri: [[f64; 2]; 3], vary: [[f32; 2]; 3], lo: f64, hi: f64) -> ([([f64; 2], [f32; 2]); 5], usize) {
    let mut poly = [([0.0; 2], [0.0; 2]); 5];
    for i in 0..3 {
        poly[i] = (tri[i], vary[i]);
    }
    let mut len = 3usize;
    let mut out = [([0.0; 2], [0.0; 2]); 5];
    for &(bound, keep_ge) in &[(lo, true), (hi, false)] {
        let mut out_len = 0usize;
        for i in 0..len {
            let (pa, va) = poly[i];
            let (pb, vb) = poly[(i + 1) % len];
            let ia = if keep_ge { pa[0] >= bound } else { pa[0] <= bound };
            let ib = if keep_ge { pb[0] >= bound } else { pb[0] <= bound };
            if ia {
                out[out_len] = (pa, va);
                out_len += 1;
            }
            if ia != ib {
                let t = (bound - pa[0]) / (pb[0] - pa[0]);
                let p = [bound, pa[1] + (pb[1] - pa[1]) * t];
                let tf = t as f32;
                let v = [va[0] + (vb[0] - va[0]) * tf, va[1] + (vb[1] - va[1]) * tf];
                out[out_len] = (p, v);
                out_len += 1;
            }
        }
        poly = out;
        len = out_len;
        if len < 3 {
            break;
        }
    }
    (poly, len)
}

/// `Warp::world_range` for fills, whose two ends overlap by half a pixel in a projected view: their
/// curved edges are divided at different points, which would leave gaps between them.
fn padded_world_range(ctx: &Ctx, tile: &RenderTile) -> Option<[f64; 2]> {
    let warp = ctx.transform.warp()?;
    let pad = if warp.is_globe() { 0.0 } else { 0.5 * EXTENT / ctx.tile_px(tile) };
    warp.world_range(tile).map(|[lo, hi]| [lo - pad, hi + pad])
}

/// A concave ring can double back along the world cut. Remove paired
/// edges before clipping against the horizon: a tiny rounding difference
/// between opposite crossings can otherwise trace the entire limb.
fn clip_globe_rings(rings: &[Vec<[f64; 2]>], lo: f64, hi: f64) -> Vec<Vec<[f64; 2]>> {
    let clipped = mvt::clip_axis(rings, GeomType::Polygon, lo, hi, 0);
    // Preserve the original vertices unless a cut has edges in both directions.
    let mut directions = [0u8; 2];
    for edge in clipped.iter().flat_map(|ring| ring.windows(2)) {
        let ([x, y], [xx, yy]) = (edge[0], edge[1]);
        if x == xx && (x == lo || x == hi) && y != yy {
            let seen = &mut directions[usize::from(x == hi)];
            *seen |= if y < yy { 1 } else { 2 };
            if *seen == 3 {
                // Only the outer ring and holes touching a cut can share cut edges.
                // project_screen assigns untouched holes to their projected outer rings.
                let mut rings = clipped.into_iter();
                let mut boundary = vec![rings.next().unwrap()];
                let mut holes = Vec::new();
                for ring in rings {
                    if ring.iter().any(|p| p[0] == lo || p[0] == hi) {
                        boundary.push(ring);
                    } else {
                        holes.push(ring);
                    }
                }
                return crate::union(boundary).into_iter().flatten().chain(holes).collect();
            }
        }
    }
    clipped
}

/// An `edge` polygon's rings projected along the edge of the map, in output device pixels, and their
/// triangles.
#[allow(clippy::too_many_arguments)]
fn edge_triangles(
    ctx: &Ctx,
    to_world: impl Fn([f64; 2]) -> [f64; 2],
    tf: &TileFeatures,
    warp: &crate::reproject::Warp,
    points: &[[f64; 2]],
    ring_lens: &[usize],
    earcut: &mut earcut::Earcut<f64>,
    holes: &mut Vec<usize>,
    indices: &mut Vec<usize>,
) -> (Vec<[f64; 2]>, Vec<usize>) {
    let ws = ctx.transform.world_size;
    let mut start = 0;
    let mut rings: Vec<Vec<[f64; 2]>> = ring_lens
        .iter()
        .map(|&len| {
            let ring = &points[start..start + len];
            start += len;
            ring.iter().map(|&p| to_world(p).map(|v| v / ws)).collect()
        })
        .collect();
    if let Some([lo, hi]) = padded_world_range(ctx, &tf.tile).map(|r| r.map(|x| x / EXTENT + tf.tile.wrap as f64))
        && rings.iter().flatten().any(|p| p[0] < lo || p[0] > hi)
    {
        rings = if warp.is_globe() {
            clip_globe_rings(&rings, lo, hi)
        } else {
            mvt::clip_axis(&rings, GeomType::Polygon, lo, hi, 0)
        };
    }
    // As densified in the bucket: the union in `project_screen` merges collinear points again,
    // and an edge with both ends off the map would lose what is on it in between.
    let tile = EXTENT * (1u64 << tf.tile.canonical.z) as f64;
    let split = if warp.is_globe() {
        Split::Grid { cell: Granularity::Fill.cell(tf.tile.canonical.z) / tile, unit: 1.0 / tile }
    } else {
        Split::Even(PROJECTED_SEGMENT / tile)
    };
    let rings = warp.project_screen(GeomType::Polygon, rings, split);
    let (mut points, mut triangles) = (Vec::new(), Vec::new());
    for polygon in classify_ring_indices(&rings, usize::MAX) {
        let base = points.len();
        holes.clear();
        for (i, j) in polygon.into_iter().enumerate() {
            if i > 0 {
                holes.push(points.len() - base);
            }
            points.extend_from_slice(&rings[j]);
        }
        indices.clear();
        earcut.earcut_slice(&points[base..], holes, indices);
        triangles.extend(indices.iter().map(|&i| base + i));
    }
    (points, triangles)
}

/// Whether triangles turn over when projected, covering area outside their polygon by over 1% of its own:
/// each edge can be nearly straight while a polygon curves around a singularity.
fn folded(projected: &[[f64; 2]], indices: &[usize]) -> bool {
    let (mut covered, mut area) = (0.0, 0.0);
    for &[a, b, c] in indices.as_chunks::<3>().0 {
        let [a, b, c] = [projected[a], projected[b], projected[c]];
        let v = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        covered += v.abs();
        area += v;
    }
    covered > 1.01 * area.abs()
}

/// Subdivision can place distinct vertices a few ulps apart. At that scale projection
/// roundoff can dominate the relative midpoint test, even on a smooth tile. Keep the
/// original check when an edge is shorter than sqrt(epsilon) times the tile extent.
fn bent_short_edge(points: &[[f64; 2]], indices: &[usize], project: impl Fn([f64; 2]) -> [f64; 2]) -> bool {
    indices.as_chunks::<3>().0.iter().any(|&[a, b, c]| {
        let check = |i: usize, j: usize| {
            let (p, q) = (points[i], points[j]);
            (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) < f64::EPSILON * EXTENT * EXTENT
                && p != q
                && bent(&project, p, q, project(p), project(q), 0.)
        };
        check(a, b) || check(b, c) || check(c, a)
    })
}

/// Device pixels under which `bent` chords are not checked when drawing: they are most edges.
pub const BENT_MIN: f64 = 32.0;

/// Whether the projected segment `a`–`b` (tile units, drawn from `sa` to `sb`) strays from its chord by
/// over a quarter of the chord's length at its midpoint: it passes a singularity of the projection,
/// and its chord cuts across the map. Chords under `min` projected units are not checked: they can
/// only misdraw that much.
fn bent(
    to_screen: impl Fn([f64; 2]) -> [f64; 2],
    a: [f64; 2],
    b: [f64; 2],
    sa: [f64; 2],
    sb: [f64; 2],
    min: f64,
) -> bool {
    let len2 = (sb[0] - sa[0]).powi(2) + (sb[1] - sa[1]).powi(2);
    if len2 < min * min {
        return false;
    }
    let m = to_screen([(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]);
    let d = [(sa[0] + sb[0]) / 2.0 - m[0], (sa[1] + sb[1]) / 2.0 - m[1]];
    16.0 * (d[0] * d[0] + d[1] * d[1]) > len2
}

fn signed_area(ring: &[[f64; 2]]) -> f64 {
    let mut sum = 0.0;
    let len = ring.len();
    for i in 0..len {
        let j = if i == 0 { len - 1 } else { i - 1 };
        sum += (ring[j][0] - ring[i][0]) * (ring[i][1] + ring[j][1]);
    }
    sum
}

/// Group rings into polygons by winding (first ring's winding = outer), keeping at most
/// `max_rings` rings per polygon (largest holes first), like MapLibre's `classifyRings`.
pub fn classify_rings(rings: &[Vec<[f64; 2]>], max_rings: usize) -> Vec<Vec<Vec<[f64; 2]>>> {
    classify_ring_indices(rings, max_rings)
        .into_iter()
        .map(|p| p.into_iter().map(|i| rings[i].clone()).collect())
        .collect()
}

/// `classify_rings` as indices into `rings`.
pub fn classify_ring_indices(rings: &[Vec<[f64; 2]>], max_rings: usize) -> Vec<Vec<usize>> {
    classify_paths(rings.iter().map(Vec::as_slice), max_rings)
}

fn classify_paths<'a>(rings: impl ExactSizeIterator<Item = &'a [[f64; 2]]>, max_rings: usize) -> Vec<Vec<usize>> {
    if rings.len() <= 1 {
        return vec![(0..rings.len()).collect()];
    }
    let mut polygons: Vec<Vec<(f64, usize)>> = Vec::new();
    let mut ccw: Option<bool> = None;
    for (i, ring) in rings.enumerate() {
        let area = signed_area(ring);
        if area == 0.0 {
            continue;
        }
        let ccw = *ccw.get_or_insert(area < 0.0);
        if ccw == (area < 0.0) || polygons.is_empty() {
            polygons.push(vec![(area.abs(), i)]);
        } else {
            polygons.last_mut().unwrap().push((area.abs(), i));
        }
    }
    polygons
        .into_iter()
        .map(|mut p| {
            if max_rings > 1 && p.len() > max_rings {
                p[1..].sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
                p.truncate(max_rings);
            }
            p.into_iter().map(|(_, r)| r).collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile::TileId;

    #[test]
    fn simple_world_cut_preserves_densified_vertices() {
        let ring = vec![[0.5, 0.], [0.75, 0.], [1.5, 0.], [1.5, 0.5], [0.5, 0.5], [0.5, 0.]];
        let rings = [ring];
        assert_eq!(clip_globe_rings(&rings, 0., 1.), mvt::clip_axis(&rings, GeomType::Polygon, 0., 1., 0));
    }

    #[test]
    fn world_cut_keeps_interior_holes_in_their_original_coordinates() {
        let outer = vec![[0., 0.], [1.1, 0.], [1.1, 1.], [0., 1.], [0., 0.]];
        let cut = vec![[0.9, 0.5], [0.9, 0.75], [1.1, 0.75], [1.1, 0.5], [0.9, 0.5]];
        let inner = vec![[0.1, 0.1], [0.1, 0.2], [0.2, 0.2], [0.2, 0.1], [0.1, 0.1]];
        let parts = clip_globe_rings(&[outer, cut, inner.clone()], 0., 1.);
        assert_eq!(parts.len(), 2);
        assert!(parts.contains(&inner));
    }

    #[test]
    fn globe_world_cut_separates_disconnected_parts_before_horizon_clipping() {
        // Two arms connected only in the tile buffer. Connecting them across
        // the gap on the antimeridian would introduce a zero-width spike.
        let ring = [
            [0.75, 0.125],
            [1.125, 0.125],
            [1.125, 0.875],
            [0.75, 0.875],
            [0.75, 0.75],
            [1.0625, 0.75],
            [1.0625, 0.25],
            [0.75, 0.25],
            [0.75, 0.125],
        ];
        for wrap in [-1., 0., 1.] {
            let shifted = ring.iter().map(|&[x, y]| [x + wrap, y]).collect();
            let parts = clip_globe_rings(&[shifted], wrap, wrap + 1.);
            assert_eq!(parts.len(), 2);
            assert!(
                parts.iter().all(|part| part.first() == part.last()
                    && part.windows(2).all(|edge| (edge[0][1] - edge[1][1]).abs() < 0.2))
            );
            assert!(parts.iter().any(|part| part[0][1] < 0.5));
            assert!(parts.iter().any(|part| part[0][1] > 0.5));
        }
    }

    #[test]
    fn polygon_scan_cancels_a_diagonal_with_duplicated_vertices() {
        let points = [[0., 0.], [4., 0.], [4., 4.], [0., 4.], [0., 0.], [4., 4.]];
        // The second triangle uses copies of the diagonal's endpoints and opposite winding.
        let mut outline = Vec::new();
        triangle_outline(&points, &[0, 1, 2, 4, 3, 5], &mut outline, &mut Vec::new());
        let mut rows = Vec::new();
        assert!(raster::Scan::default().runs([0, 0, 4, 4], &points, &outline, |y, x0, x1, _| {
            rows.push((y, x0, x1));
        }));
        assert_eq!(rows, [(0, 0, 4), (1, 0, 4), (2, 0, 4), (3, 0, 4)]);
    }

    #[test]
    fn fill_bounds_enclose_fractional_and_large_coordinates() {
        for x in [0.1, 8192.0001, 33554433.5] {
            let [l, t, r, b] = FillPolygon::bounds_of(&[[-x, -x], [x, x]]).map(f64::from);
            assert!(l <= -x && t <= -x && r >= x && b >= x);
        }
    }

    #[test]
    fn fill_outline_defers_persistent_triangles_until_a_pattern_needs_them() {
        let points = [[0., 0.], [8., 0.], [8., 4.], [4., 4.], [4., 8.], [0., 8.]];
        let rings = [points.len()];
        let polygon = FillPolygon {
            crs: 0,
            points: 0..points.len(),
            ring_lens: 0..1,
            triangles: Default::default(),
            outline: Default::default(),
            bounds: FillPolygon::bounds_of(&points),
            edge: false,
            ring_outline: false,
            rings: false,
        };
        let mut outline = Vec::new();
        let mut triangles = vec![9, 10, 11];
        let (mut earcut, mut holes, mut indices, mut edges) = (None, vec![], vec![], vec![]);
        for _ in 0..2 {
            let boundary = polygon.boundary_lazy(
                &points,
                &rings,
                &mut outline,
                &mut triangles,
                &mut earcut,
                &mut holes,
                &mut indices,
                &mut edges,
            );
            assert_eq!(boundary.unwrap().len(), 6);
            assert!(polygon.triangles.get().is_none());
            assert_eq!(triangles, [9, 10, 11]);
        }
        let expected = indices.clone();
        assert_eq!(expected.len(), 12);
        indices.clear();
        for _ in 0..2 {
            let actual =
                polygon.ensure_triangles(&points, &rings, &mut triangles, &mut earcut, &mut holes, &mut indices);
            assert_eq!(actual, expected);
            assert_eq!(triangles.len(), 15);
        }
        assert_eq!(outline.len(), 6);
    }

    #[test]
    fn fill_boundaries_share_storage_and_cache_failed_attempts() {
        let polygon = || FillPolygon {
            crs: 0,
            points: 0..4,
            ring_lens: 0..1,
            triangles: std::cell::OnceCell::from(0..6),
            outline: Default::default(),
            bounds: [0.0, 0.0, 4096.0, 4096.0],
            edge: false,
            ring_outline: false,
            rings: false,
        };
        let points = [[0., 0.], [8., 0.], [8., 8.], [0., 8.]];
        let mut storage = Vec::new();
        let mut scratch = Vec::new();
        let (first, second, invalid) = (polygon(), polygon(), polygon());
        let triangles = [0, 1, 2, 2, 3, 0];
        let expected = first.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap().to_vec();
        assert_eq!(expected.len(), 4);
        assert!(invalid.boundary(&points, &[0, 1, 2, 2, 3, 3], &mut storage, &mut scratch).is_none());
        assert!(invalid.outline.get().unwrap().is_empty());
        second.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap();
        assert_eq!(first.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap(), expected);
        assert_eq!(storage.len(), 8);
    }

    #[test]
    fn convex_ring_outline_matches_earcut_and_rejects_nonconvex_cases() {
        let mut earcut = earcut::Earcut::new();
        let mut tris = Vec::new();
        let mut scratch = Vec::new();
        let mut check_matches = |pts: &[[f64; 2]]| {
            let mut fast = Vec::new();
            assert!(convex_ring_outline(pts, &mut fast), "expected convex fast path for {pts:?}");
            tris.clear();
            earcut.earcut_slice(pts, &[], &mut tris);
            let mut ref_out = Vec::new();
            triangle_outline(pts, &tris, &mut ref_out, &mut scratch);
            let coords = |edges: &[[u32; 2]]| {
                let mut v: Vec<([u64; 2], [u64; 2])> = edges
                    .iter()
                    .map(|&[i, j]| (pts[i as usize].map(f64::to_bits), pts[j as usize].map(f64::to_bits)))
                    .collect();
                v.sort_unstable();
                v
            };
            assert_eq!(coords(&fast), coords(&ref_out), "mismatch for {pts:?}");
        };
        // CW and CCW quads, closed and open, and convex octagons.
        check_matches(&[[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]]);
        check_matches(&[[0., 0.], [0., 10.], [10., 10.], [10., 0.], [0., 0.]]);
        check_matches(&[[2., 0.], [6., 0.], [8., 2.], [8., 6.], [6., 8.], [2., 8.], [0., 6.], [0., 2.]]);

        // Reject lone triangles (drawn directly by `Setup::runs`), concave L-shapes, collinear
        // vertices, 5-point self-intersecting stars, non-integer coordinates, and large coordinates.
        let mut out = Vec::new();
        let rejected: &[&[[f64; 2]]] = &[
            &[[1., 2.], [9., 3.], [5., 11.]],
            &[[0., 0.], [10., 0.], [10., 4.], [4., 4.], [4., 10.], [0., 10.]],
            &[[0., 0.], [5., 0.], [10., 0.], [10., 10.], [0., 10.]],
            // Pentagram: all turns same sign, winds twice (dx_flips == 4).
            &[[0., -100.], [59., 81.], [-95., -31.], [95., -31.], [-59., 81.]],
            &[[0.5, 0.], [10., 0.], [10., 10.], [0., 10.]],
            &[[0., 0.], [20_000_000., 0.], [20_000_000., 10.], [0., 10.]],
        ];
        for &pts in rejected {
            out.clear();
            assert!(!convex_ring_outline(pts, &mut out), "expected rejection for {pts:?}");
            assert!(out.is_empty());
        }
    }

    #[test]
    fn translucent_scan_matches_overlapping_triangles_with_mask_and_depth() {
        let points = [[0., 0.], [6., 0.], [6., 4.], [0., 4.], [2., 0.], [8., 0.], [8., 4.], [2., 4.]];
        // Two overlapping rectangles with opposite orientations and a repeated triangle.
        let indices = [0, 1, 2, 2, 3, 0, 4, 6, 5, 4, 7, 6, 0, 1, 2];
        let mut outline = Vec::new();
        triangle_outline(&points, &indices, &mut outline, &mut Vec::new());
        let c = [0.23, 0.07, 0.17, 0.37];
        let mask = raster::Mask::from_owners(8, 4, 1, (0..32).map(|i| if i % 8 == 3 { u32::MAX } else { 0 }));
        for mask in [None, Some(&mask[0])] {
            let mut expected = raster::Target::cleared(8, 4, [27, 18, 9, 124]);
            let mut actual = raster::Target::cleared(8, 4, [27, 18, 9, 124]);
            for t in [&mut expected, &mut actual] {
                t.cull = true;
                t.occ = vec![0; 32];
                t.occ[4] = 1;
            }
            for t in indices.as_chunks::<3>().0 {
                raster::triangle(&mut expected, mask, t.map(|i| points[i]), [[]; 3], &mut |_| Some(c));
            }
            let mut max_count = 0;
            assert!(raster::Scan::default().runs(actual.clip, &points, &outline, |y, x0, x1, count| {
                max_count = max_count.max(count);
                actual.blend_run(mask, y, x0..x1, c, count);
            }));
            assert_eq!(max_count, 3);
            assert_eq!(actual.px, expected.px);
            assert_eq!(actual.occ, expected.occ);
        }
    }

    #[test]
    fn polygon_scan_matches_its_triangles() {
        // xorshift: reproducible without a dependency.
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let (w, h) = (48usize, 40usize);
        let mut earcut = earcut::Earcut::new();
        let (mut scan, mut edges) = (raster::Scan::default(), Vec::new());
        let (mut scanned, mut outlined, mut refused, mut overlapped, mut single) = (0, 0, 0, 0, 0);
        for case in 0..6000 {
            // Rings of a few points on a coarse or fine grid: coarse grids give collinear,
            // repeated and crossing edges; some rings are holes, some lie outside the first.
            let grid = [4, 16, 256][case % 3] as u64;
            let mut points: Vec<[f64; 2]> = Vec::new();
            let mut holes = Vec::new();
            for ring in 0..1 + next(3) {
                if ring != 0 {
                    holes.push(points.len());
                }
                for _ in 0..3 + next(6) {
                    points.push([next(grid) as f64 * (256 / grid) as f64, next(grid) as f64 * (256 / grid) as f64]);
                }
            }
            let mut indices: Vec<usize> = Vec::new();
            earcut.earcut_slice(&points, &holes, &mut indices);
            let mut outline = Vec::new();
            triangle_outline(&points, &indices, &mut outline, &mut edges);
            // Screen transforms that put corners on pixel centers and rows, and rotated ones.
            let (scale, angle, shift) = match next(4) {
                0 => (0.125, 0.0, 0.5),
                1 => (0.25, std::f64::consts::FRAC_PI_2, 0.0),
                2 => (0.03 + next(1000) as f64 / 2000.0, next(628) as f64 / 100.0, next(100) as f64 / 7.0),
                _ => (1.0 + next(100) as f64, next(628) as f64 / 100.0, -(next(3000) as f64)),
            };
            let (sin, cos) = f64::sin_cos(angle);
            let screen: Vec<[f64; 2]> = points
                .iter()
                .map(|p| {
                    let x = scale * (cos * p[0] - sin * p[1]) + shift + 4.0;
                    [x, scale * (sin * p[0] + cos * p[1]) + shift + 2.0]
                })
                .collect();
            let clip = [next(6) as usize, next(6) as usize, w - next(6) as usize, h - next(6) as usize];
            let mut expected = vec![0usize; w * h];
            for t in indices.as_chunks::<3>().0 {
                if let Some(setup) = raster::Setup::new(clip, t.map(|i| screen[i])) {
                    setup.runs(|y, x0, x1| expected[y * w + x0..y * w + x1].iter_mut().for_each(|n| *n += 1));
                }
            }
            if outline.is_empty() {
                continue;
            }
            outlined += 1;
            let mut actual = vec![0usize; w * h];
            let mut rows = Vec::new();
            let drawn = scan.runs(clip, &screen, &outline, |y, x0, x1, count| {
                assert!(x0 < x1 && clip[0] <= x0 && x1 <= clip[2] && clip[1] <= y && y < clip[3]);
                // Runs of a row are disjoint and ascending.
                assert!(rows.last().is_none_or(|&(py, px)| py < y || (py == y && px <= x0)), "case {case}");
                rows.push((y, x1));
                actual[y * w + x0..y * w + x1].fill(count);
            });
            if !drawn {
                assert!(rows.is_empty());
                refused += 1;
                continue;
            }
            scanned += expected.iter().filter(|c| **c > 0).count();
            if expected.iter().any(|&count| count > 1) {
                overlapped += 1;
            } else {
                single += 1;
            }
            assert!(actual == expected, "case {case}: {points:?} {holes:?} scale {scale} angle {angle} shift {shift}");
        }
        assert!(outlined > 3000 && scanned > 100_000 && refused < outlined / 20, "{outlined} {scanned} {refused}");
        assert!(overlapped > 100 && single > 1000, "{overlapped} {single}");
        // Too large for the row arithmetic: the caller draws triangles instead.
        assert!(!scan.runs(
            [0, 0, 8, 8],
            &[[0.0, 0.0], [1e300, 0.0], [0.0, f64::NAN]],
            &[[0, 1], [1, 2], [2, 0]],
            |_, _, _, _| panic!()
        ));
    }

    #[test]
    fn fill_clip_requires_a_common_outside_edge() {
        let clip = [10, 20, 80, 90];
        for ring in [
            [[8., 25.], [6., 40.], [7., 95.]],
            [[82., 25.], [86., 40.], [87., 95.]],
            [[20., 18.], [45., 16.], [85., 17.]],
            [[20., 92.], [45., 96.], [85., 97.]],
        ] {
            assert!(outside_clip(&ring, clip));
        }
        // No vertex inside, but the polygon surrounds the entire visible area.
        assert!(!outside_clip(&[[0., 0.], [100., 0.], [100., 100.], [0., 100.]], clip));
        // The first point is off both edges. Later points cross different edges.
        assert!(!outside_clip(&[[0., 0.], [50., 0.], [0., 80.]], clip));
        assert!(!outside_clip(&[[0., 30.], [9.5, 40.], [0., 50.]], clip));
        assert!(!outside_clip(&[[30., 30.], [35., 40.], [30., 50.]], clip));
    }

    #[test]
    fn point_layers_round_before_clipping_and_keep_source_order() {
        let layer = mvt::Layer {
            name: "dots".into(),
            extent: 32768,
            features: vec![mvt::Feature {
                id: None,
                ty: GeomType::Point,
                properties: Default::default(),
                geometry: mvt::Geometry::from_paths(vec![
                    vec![[-1, 4], [-2, 4], [32766, 0]],
                    vec![],
                    vec![[32765, 5], [0, 32768], [4, 8]],
                ]),
            }],
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &layer, buckets: None };
        assert!(tf.points_in_tile(0).eq([[0., 1.], [8191., 1.], [1., 2.]]));
        // A query still returns the original feature, including its buffered points.
        assert_eq!(tf.scaled_geometry(0).iter().flatten().count(), 6);
    }

    #[test]
    fn borrowed_spatial_paths_match_owned_lines_and_polygon_holes() {
        use serde_json::json;
        let tile = CanonicalTileId { z: 0, x: 0, y: 0 };
        let within = ex::compile_expression(
            &json!(["within",{"type":"Polygon","coordinates":[[[-5,-5],[5,-5],[5,5],[-5,5],[-5,-5]]]}]),
            &json!({"type":"boolean"}),
            None,
        )
        .unwrap();
        let distance = ex::compile_expression(
            &json!(["distance",{"type":"Point","coordinates":[0,0]}]),
            &json!({"type":"number"}),
            None,
        )
        .unwrap();
        for (kind, paths, inside) in [
            (
                ex::GeometryType::LineString,
                vec![vec![[1497, 1501], [1504, 1502]], vec![[1491, 1492], [1495, 1498]]],
                true,
            ),
            (ex::GeometryType::LineString, vec![vec![[-1, 1500], [1502, 1500]]], false),
            (
                ex::GeometryType::Polygon,
                vec![
                    vec![[1470, 1470], [1530, 1470], [1530, 1530], [1470, 1530], [1470, 1470]],
                    vec![[1490, 1490], [1490, 1510], [1510, 1510], [1510, 1490], [1490, 1490]],
                ],
                false,
            ),
        ] {
            let scale = EXTENT / 3000.;
            let mut bare = ex::Feature::default();
            bare.geometry_type = Some(kind);
            let geometry = mvt::Geometry::from_paths(paths);
            let ty = if kind == ex::GeometryType::Polygon { GeomType::Polygon } else { GeomType::LineString };
            let host = HostShape { geometry: &geometry, ty, scale, tile };
            let stored = host.store();
            let stored = stored.input();
            for h in [&host, &stored] {
                let row = ex::spatial::SpatialRow::new(0, h);
                let ctx = ex::EvalContext::new(&bare);
                assert_eq!(within.try_evaluate_spatial(&ctx, &row).unwrap().is_truthy(), inside);
                assert!(distance.try_evaluate_spatial(&ctx, &row).unwrap().as_f64().unwrap() > 0.);
            }
        }
    }

    #[test]
    fn spatial_filters_borrow_paths_only_when_reached_and_retain_them_for_paint() {
        use crate::mvt::Geometry;
        use serde_json::json;
        let inside = json!(["within",{"type":"Polygon","coordinates":[[[-5,-5],[5,-5],[5,5],[-5,5],[-5,-5]]]}]);
        let distance = json!(["distance",{"type":"Point","coordinates":[0,0]}]);
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"a","source":"s","type":"circle","filter":["all",["has","keep"],inside]},
            {"id":"b","source":"s","type":"circle","filter":["<",distance,10]},
            {"id":"c","source":"s","type":"circle","filter":["all",["has","keep"],inside],
             "paint":{"circle-radius":["case",inside,["number",["feature-state","radius"],4],2]}}
        ]}));
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let features = [json!({"keep":true}), json!({})]
            .into_iter()
            .enumerate()
            .map(|(i, props)| {
                let Value::Object(obj) = Value::from_json(&props) else { unreachable!() };
                let x = if i == 0 { 2048 } else { 1024 };
                mvt::Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: ex::Properties::Object(obj),
                    geometry: Geometry::from_paths(vec![vec![[x, 2048]], vec![[x + 1, 2048]]]),
                }
            })
            .collect();
        let bytes = mvt::encode(&[mvt::Layer { name: "p".into(), extent: 4096, features }]);
        let layers = mvt::decode(&bytes, |_| true).unwrap();
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &layers[0], buckets: None };
        let Geometry::Packed(skipped) = &tf.layer.features[1].geometry else { unreachable!() };
        let selected = ctx.bucket_features(&style.layers[0], &tf, None);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].index, 0);
        assert!(selected[0].spatial.is_none());
        assert!(skipped.cached().is_none());
        let selected = ctx.bucket_features(&style.layers[1], &tf, None);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].index, 0);
        assert!(selected[0].spatial.is_none());
        let groups = bucket_inputs(&style.layers);
        assert_eq!(style.layers[0].bucket_id, style.layers[2].bucket_id);
        let ctx = ctx.with_bucket_inputs(&groups, false);
        let selected = ctx.bucket_features(&style.layers[0], &tf, None);
        assert_eq!(
            selected[0].spatial.as_ref().unwrap().input().paths().map(|p| p.collect::<Vec<_>>()).collect::<Vec<_>>(),
            tf.scaled_geometry(0)
        );
        let plan = style.layers[2].property_plan([ex::style::Paint::CircleRadius]);
        let mut scan = plan.scan(&ex::Environment::at_zoom(0.));
        let state = ex::Object::from_iter([("radius".into(), Value::Number(9.))]);
        for (input, radius) in [(None, 4.), (Some(&state), 9.), (None, 4.)] {
            assert_eq!(selected[0].properties(&mut scan, input)[0].as_f64(), Some(radius));
        }
    }

    #[test]
    fn projected_rings_bound_a_polygon_unless_they_turn_over() {
        // Tile units have y down, and the CRS has y up.
        let flip = |p: &[[f64; 2]]| p.iter().map(|&[x, y]| [x, -y]).collect::<Vec<_>>();
        let square = |[l, t, r, b]: [f64; 4]| vec![[l, t], [r, t], [r, b], [l, b], [l, t]];
        let outer = square([0., 0., 8., 8.]);
        let hole = square([2., 2., 4., 4.]);
        let reversed = |p: &[[f64; 2]]| p.iter().rev().copied().collect::<Vec<_>>();
        // Whatever the direction of either ring, the outline winds around the area between them once.
        for outer in [outer.clone(), reversed(&outer)] {
            for hole in [hole.clone(), reversed(&hole)] {
                let points = [outer.clone(), hole].concat();
                let mut outline = vec![[7, 7]];
                assert!(projected_ring_outline(&points, &flip(&points), &[5, 5], |_, _| true, &mut outline));
                let area: f64 = outline[1..]
                    .iter()
                    .map(|&[i, j]| {
                        let (a, b) = (points[i as usize], points[j as usize]);
                        a[0] * b[1] - a[1] * b[0]
                    })
                    .sum();
                assert_eq!(area / 2., 64. - 4.);
                assert_eq!(outline.len(), 1 + 8);
            }
        }
        // A ring around a singularity turns over, and an edge can jump. Neither leaves edges behind.
        let mut outline = vec![[7, 7]];
        assert!(!projected_ring_outline(&outer, &outer, &[5], |_, _| true, &mut outline));
        assert!(!projected_ring_outline(&outer, &flip(&outer), &[5], |i, _| i != 2, &mut outline));
        assert_eq!(outline, [[7, 7]]);
    }

    #[test]
    fn buckets_keep_crs_points() {
        use crate::projection::test_crs::{WGS84, projected};
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[{"id":"f","source":"s","type":"fill"}]}));
        let ring = |[l, t, r, b]: [i32; 4]| vec![[l, t], [r, t], [r, b], [l, b], [l, t]];
        // Small and tile-sized rings, a hole, and one that an orthographic horizon cuts.
        let features = [
            vec![ring([1900, 1500, 2300, 1900]), ring([2000, 1700, 2010, 1600])],
            vec![ring([2000, 1800, 2020, 1810])],
            vec![ring([-128, -128, 4224, 4224])],
            vec![ring([100, 1000, 2300, 3000])],
        ]
        .map(|rings| mvt::Feature {
            id: None,
            ty: GeomType::Polygon,
            properties: ex::Properties::Object(ex::Object::default().into()),
            geometry: mvt::Geometry::from_paths(rings),
        });
        let layer = mvt::Layer { name: "p".into(), extent: 4096, features: features.into() };
        let images = crate::sprite::ImageMap::default();
        for name in ["Robinson", "Orthographic", "Azimuthal Equidistant", "Transverse Mercator"] {
            let crs = projected(name, WGS84, &[]);
            let view = crate::reproject::ProjectedView::fit(&crs, [-6e6, -6e6, 6e6, 6e6], 512, 1., 0);
            let (mut tests, mut rings) = (0, 0);
            for (z, x, y) in [(0, 0, 0), (1, 1, 0), (9, 256, 200)] {
                let base = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
                let warp = Rc::new(crate::reproject::Warp::new(&view).unwrap().0);
                let transform = base.reprojected(Rc::clone(&warp));
                let ctx = Ctx::new(&transform, &images);
                let tile = RenderTile { canonical: crate::tile::TileId { z, x, y }, overscaled_z: z, wrap: 0 };
                let tf = TileFeatures { tile, mask: &Mask::empty(), layer: &layer, buckets: None };
                let same = |crs: &[[f64; 2]], points: &[[f64; 2]]| {
                    assert_eq!(crs.len(), points.len());
                    let project = Ctx::tile_projector(&warp, &tile);
                    crs.iter().zip(points).filter(|(q, _)| **q != UNPROJECTED).for_each(|(q, &p)| {
                        assert_eq!(q.map(f64::to_bits), project(p).map(f64::to_bits), "{name} {tile:?} {p:?}");
                    });
                    crs.iter().filter(|q| q[0].is_finite()).count()
                };
                let mut paths = BucketPaths::default();
                for f in ctx.bucket_features(&style.layers[0], &tf, None) {
                    paths.load(&ctx, &tf, &f);
                    if !paths.crs.is_empty() {
                        tests += same(&paths.crs, &paths.points);
                    }
                }
                let bucket = FillBucket::new(&style.layers[0], &ctx, &tf, 0.0);
                rings += bucket.polygons.iter().filter(|p| p.rings).count();
                assert!(bucket.polygons.iter().all(|p| !p.rings || !p.edge && p.triangles.get().is_none()));
                let project = Ctx::tile_projector(&warp, &tile);
                for p in bucket.polygons.iter().filter(|p| bucket.crs.len() > 0 && !p.edge) {
                    let points = &bucket.points[p.points.clone()];
                    for (q, &p) in bucket.polygon_crs(p, points.len()).zip(points) {
                        let [q, exact] = [q, project(p)].map(|p| warp.crs_to_screen(p));
                        assert!((q[0] - exact[0]).hypot(q[1] - exact[1]) < 1e-3, "{name} {tile:?} {p:?}");
                        tests += 1;
                    }
                }
                let stored: usize = bucket.polygons.iter().filter(|p| !p.edge).map(|p| p.points.len()).sum();
                assert!([0, stored].contains(&bucket.crs.len()));
            }
            assert!(tests > 100, "{name}: {tests}");
            // The Transverse Mercator series folds over itself far from its center.
            assert_eq!(rings > 0, name != "Transverse Mercator", "{name}: {rings}");
        }
    }

    #[test]
    fn packed_paths_are_shared_only_after_filtering() {
        use crate::mvt::Geometry;
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"first","source":"s","type":"circle","filter":["==","class","road"]},
            {"id":"second","source":"s","type":"circle","filter":["has","class"]}
        ]}));
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let features = ["road", "park"]
            .into_iter()
            .map(|class| {
                let Value::Object(obj) = Value::from_json(&json!({"class":class})) else { unreachable!() };
                mvt::Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: ex::Properties::Object(obj),
                    // Multipoints stay packed until a filter selects them.
                    geometry: Geometry::from_paths(vec![vec![[2, 3]], vec![[4, 5]]]),
                }
            })
            .collect();
        let bytes = mvt::encode(&[mvt::Layer { name: "p".into(), extent: 4096, features }]);
        let layers = mvt::decode(&bytes, |_| true).unwrap();
        drop(bytes);
        let layer = &layers[0];
        let cached = |i: usize| {
            let Geometry::Packed(packed) = &layer.features[i].geometry else { unreachable!() };
            packed.cached().map(std::ptr::from_ref)
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer, buckets: None };
        assert_eq!((cached(0), cached(1)), (None, None));
        let selected = ctx.bucket_features(&style.layers[0], &tf, None);
        assert_eq!(selected.len(), 1);
        let mut paths = BucketPaths::default();
        paths.load(&ctx, &tf, &selected[0]);
        assert_eq!(paths.points, [[4., 6.], [8., 10.]]);
        assert_eq!(paths.offsets, [0, 1, 2]);
        assert_eq!((cached(0), cached(1)), (None, None));
        assert!(tf.points_in_tile(selected[0].index).eq([[4., 6.], [8., 10.]]));
        let original = cached(0).unwrap();
        paths.load(&ctx, &tf, &selected[0]);
        assert!(paths.iter().eq(tf.scaled_geometry(selected[0].index).iter().map(Vec::as_slice)));
        assert!(cached(1).is_none());
        let second = ctx.bucket_features(&style.layers[1], &tf, None);
        assert_eq!(second.len(), 2);
        assert!(cached(1).is_none());
        assert_eq!(second.iter().flat_map(|f| tf.points_in_tile(f.index)).count(), 4);
        assert_eq!(cached(0), Some(original));
        assert!(cached(1).is_some());
    }

    #[test]
    fn projected_fill_grid_checks_boundaries_between_samples() {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};

        let tile = |z, x, y| RenderTile { canonical: TileId { z, x, y }, overscaled_z: z, wrap: 0 };
        // The antipode (51 E, 34 N) falls between grid lines and midpoint samples in 5/20/12.
        let aeqd = projected(
            "Azimuthal Equidistant",
            WGS84,
            &[("Longitude of natural origin", -129.), ("Latitude of natural origin", -34.)],
        );
        // The eastern horizon crosses the interior of 5/23/16 near 81 E.
        let geos = projected("Geostationary Satellite (Sweep Y)", WGS84, &[("Satellite Height", 35785863.)]);
        let robin = projected("Robinson", WGS84, &[]);
        for (crs, extent, boundary, interior) in [
            (aeqd, 20_020_000., tile(5, 20, 12), tile(5, 4, 19)),
            (geos, 5_600_000., tile(5, 23, 16), tile(5, 16, 16)),
            // Robinson's 45° joins lie at y=5893.735 and its southern reflection.
            (robin.clone(), 17_100_000., tile(14, 14552, 5893), tile(14, 14552, 5892)),
            // The tile just north of the southern join includes it only in its buffer.
            (robin, 17_100_000., tile(13, 7276, 5244), tile(13, 7276, 5243)),
        ] {
            let view = ProjectedView::fit(&crs, [-extent, -extent, extent, extent], 256, 1., 0);
            let (warp, _) = Warp::new(&view).unwrap();
            assert!(Ctx::grid_is_smooth(&warp, &interior), "{interior:?}");
            assert!(!Ctx::grid_is_smooth(&warp, &boundary), "{boundary:?}");
        }
    }

    #[test]
    fn smooth_grids_keep_a_four_by_four_view_and_evict_the_least_recent_tile() {
        let grids = SmoothGrids::default();
        let id = |i: u32| TileId { z: 15, x: i % 4, y: i / 4 };
        let nodes = vec![[0.0; 2]; (SMOOTH_GRID + 1).pow(2)];
        let build = || Some(Rc::new((nodes.clone().into(), Rc::new(Cubic::fit(&nodes)))));
        for i in 0..16 {
            grids.get(id(i), build).unwrap();
        }
        for i in 0..16 {
            grids.get(id(i), || panic!("rebuilding visible tile {i}")).unwrap();
        }
        grids.get(id(0), || unreachable!()).unwrap();
        grids.get(id(16), build).unwrap();
        grids.get(id(0), || panic!("most recent tile evicted")).unwrap();
        assert!(grids.get(id(1), || None).is_none());
    }

    #[test]
    fn tile_screen_quad_matches_exact_projection() {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};

        let laea = projected(
            "Lambert Azimuthal Equal Area",
            WGS84,
            &[("Latitude of natural origin", 52.0), ("Longitude of natural origin", 10.0)],
        );
        let view = ProjectedView {
            projjson: laea,
            bbox: [220_000.0, 50_000.0, 224_000.0, 54_000.0],
            bearing: 17.0,
            width: 512,
            height: 512,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new(&view).unwrap();
        let tile = RenderTile { canonical: TileId { z: 14, x: 8803, y: 5375 }, overscaled_z: 14, wrap: 0 };
        let (smooth, quad) = Ctx::grid_smoothness(&warp, &tile);
        assert!(smooth != TileSmooth::Rough);
        let quad = quad.expect("high-zoom LAEA tile should certify a screen quadratic");
        let shifted = quad.shifted([30.0, -70.0]);
        let (a, b) = (quad.eval([1030.0, 7930.0]), shifted.eval([1000.0, 8000.0]));
        assert!((a[0] - b[0]).abs() + (a[1] - b[1]).abs() < 1e-9);
        let project = Ctx::tile_projector(&warp, &tile);
        for iy in 0..=16 {
            for ix in 0..=16 {
                let p = [
                    -SMOOTH_BUFFER + (EXTENT + 2.0 * SMOOTH_BUFFER) * ix as f64 / 16.0,
                    -SMOOTH_BUFFER + (EXTENT + 2.0 * SMOOTH_BUFFER) * iy as f64 / 16.0,
                ];
                let exact = warp.crs_to_screen(project(p));
                let approx = quad.eval(p);
                let err = (exact[0] - approx[0]).hypot(exact[1] - approx[1]);
                assert!(err <= 0.005, "point {p:?} err={err}");
            }
        }
    }

    #[test]
    fn a_tile_cubic_matches_the_projection() {
        use crate::projection::test_crs::{WGS84, projected};
        use crate::reproject::{ProjectedView, Warp};

        let origin = [("Latitude of natural origin", 52.0), ("Longitude of natural origin", 10.0)];
        for (method, params) in [
            ("Lambert Azimuthal Equal Area", &origin[..]),
            ("Azimuthal Equidistant", &origin[..]),
            ("Gnomonic", &origin[..]),
            ("Transverse Mercator", &origin[1..]),
            ("Mollweide", &origin[1..]),
        ] {
            let projjson = projected(method, WGS84, params);
            let p = crate::Projection::parse(&projjson).unwrap();
            let [x, y] = p.forward(13.43, 52.5);
            let view = ProjectedView {
                projjson,
                bbox: [x - 1000.0, y - 1000.0, x + 1000.0, y + 1000.0],
                bearing: 0.0,
                width: 512,
                height: 512,
                pixel_ratio: 1.0,
                margin: 0,
                tiled: false,
            };
            let (warp, _) = Warp::new(&view).unwrap();
            let tile = RenderTile { canonical: TileId { z: 14, x: 8803, y: 5375 }, overscaled_z: 14, wrap: 0 };
            let cubic = Rc::clone(&Ctx::smooth_grid(&warp, &tile).unwrap().1);
            let tol = warp.css_pixel(14.0) * CUBIC_PX;
            assert!(cubic.error < tol, "{method}: {}", cubic.error);
            let project = Ctx::tile_projector(&warp, &tile);
            // Between the nodes of the grid as well.
            for k in 0..=50 * 50 {
                let uv = [(k % 50) as f64 / 25.0 - 1.0, (k / 50) as f64 / 25.0 - 1.0];
                let a = cubic.at(uv);
                let b = project(uv.map(|v| v * CUBIC_HALF + EXTENT / 2.0));
                assert!((a[0] - b[0]).hypot(a[1] - b[1]) < tol, "{method} at {uv:?}: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn projected_fill_checks_nearly_coincident_subdivision_vertices() {
        let points = [[1., 2.], [4., 8.], [1., 2.0_f64.next_up()], [4., 2.]];
        let project = |p: [f64; 2]| [p[0], p[1] - 2.];
        assert!(!bent_short_edge(&points, &[0, 1, 3], |_| panic!("unexpected projection")));
        assert!(!bent_short_edge(&points, &[0, 3, 0], project));
        // Only the closing edge of the second triangle is nearly collapsed.
        assert!(bent_short_edge(&points, &[0, 1, 3, 0, 3, 2], project));
    }

    #[test]
    fn smooth_globe_tile_relaxes_the_step_but_the_limb_keeps_dense_samples() {
        let view = crate::View { zoom: 5., ..crate::View::tile(0, 0, 0, 512) };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        let transform = Transform::new([0., 0.], 5., 0., 512., 512., 1.).reprojected(Rc::new(warp));
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let tile = |x| RenderTile { canonical: TileId { z: 5, x, y: 16 }, overscaled_z: 5, wrap: 0 };
        let warp = transform.warp().unwrap();
        let (project, tol, step) =
            (Ctx::tile_projector(warp, &tile(16)), warp.css_pixel(5.) * BEND_PX, ctx.adaptive_step(&tile(16)));
        assert_eq!(step, EXTENT);
        let line = [[0., 0.], [EXTENT, 0.]];
        let dense = densify(&line, PROJECTED_SEGMENT, tol, &project);
        let adaptive = densify(&line, step, tol, &project);
        println!("z5 globe segments: {} dense, {} adaptive", dense.len() - 1, adaptive.len() - 1);
        assert!(adaptive.len() > 2 && adaptive.len() < dense.len());
        assert_eq!(ctx.adaptive_step(&tile(19)), PROJECTED_SEGMENT);
        // The globe itself is split on MapLibre GL JS's grid, whatever the bend.
        let split = |granularity| ctx.tile_to_crs(&tile(16), granularity).unwrap();
        assert_eq!(split(Granularity::Fill).2, Split::Grid { cell: 2048., unit: 1. });
        assert_eq!(split(Granularity::Line).2, Split::Grid { cell: 512., unit: 1. });
        assert_eq!(split(Granularity::Line).1, f64::INFINITY);
    }

    #[test]
    fn globe_granularity_follows_gl_js() {
        // `granularitySettingsGlobe`: fill (128, 2) and line (512, 0), halved each zoom.
        let cells = |g: Granularity| [0, 2, 5, 6, 9, 22].map(|z| g.cell(z));
        assert_eq!(cells(Granularity::Fill), [64., 256., 2048., 4096., 4096., 4096.]);
        assert_eq!(cells(Granularity::Line), [16., 64., 512., 1024., f64::INFINITY, f64::INFINITY]);
    }

    #[test]
    fn ortho_chords_keep_limb_crossings_and_skip_short_interiors() {
        use crate::projection::{Projection, test_crs::projected};
        use std::cell::Cell;

        let tile = RenderTile { canonical: TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 };
        let crs = |ellipsoid| Projection::parse(&projected("Orthographic", ellipsoid, &[])).unwrap();
        let sphere = crs(r#""radius":6378137"#);
        assert!(crs(crate::projection::test_crs::WGS84).orthographic_sphere_radius().is_none());
        let radius = sphere.orthographic_sphere_radius().unwrap();
        let tol = sphere.units_per_turn() * BEND_PX / 512.0;
        let bound = OrthoChords::new(&tile, radius, sphere.center(), tol).unwrap();
        let calls = Cell::new(0);
        let project = |[x, y]: [f64; 2]| {
            calls.set(calls.get() + 1);
            sphere.forward_continuous(x / EXTENT * 360.0 - 180.0, crate::tile::mercator_lat(y / EXTENT))
        };
        let mut path = Vec::new();
        for x in [128.0, 4096.0, 8000.0] {
            let input = [[x, 4096.0], [x + 1.0, 4095.0], [x + 2.0, 4097.0]];
            path.clear();
            densify_into(
                &mut path,
                input.into_iter(),
                Split::Even(PROJECTED_SEGMENT),
                tol,
                (0., 0.),
                Some(&bound),
                project,
            );
            assert_eq!(path, input);
            assert_eq!(calls.get(), 0);
        }
        for x in [EXTENT * 0.25, EXTENT * 0.75] {
            let input = [[x - 1.0, 4096.0], [x + 1.0, 4096.0]];
            let expected = densify(&input, PROJECTED_SEGMENT, tol, project);
            assert!(expected.len() > input.len());
            path.clear();
            densify_into(
                &mut path,
                input.into_iter(),
                Split::Even(PROJECTED_SEGMENT),
                tol,
                (0., 0.),
                Some(&bound),
                project,
            );
            assert_eq!(path, expected);
        }
    }

    #[test]
    fn ortho_chords_detect_an_interior_crossing_with_matching_endpoints() {
        use crate::projection::{Projection, test_crs::projected};

        let tile = RenderTile { canonical: TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 };
        for sign in [-1., 1.] {
            let proj = Projection::parse(&projected(
                "Orthographic",
                r#""radius":6378137"#,
                &[("Latitude of natural origin", 45. * sign)],
            ))
            .unwrap();
            let project = |[x, y]: [f64; 2]| {
                proj.forward_continuous(x / EXTENT * 360. - 180., crate::tile::mercator_lat(y / EXTENT))
            };
            // The latitude grazes the limb at the far meridian for +45°, and
            // at the central meridian for -45°. Both crossings lie inside one short edge.
            let x = if sign > 0. { EXTENT } else { EXTENT / 2. };
            let y = crate::tile::mercator_y(44.9995) * EXTENT;
            let input = [[x - 12., y], [x + 12., y]];
            assert_eq!(project(input[0])[0].is_finite(), project(input[1])[0].is_finite());
            assert_ne!(project(input[0])[0].is_finite(), project([x, y])[0].is_finite());
            let tol = proj.units_per_turn() * BEND_PX / 512.;
            let bound =
                OrthoChords::new(&tile, proj.orthographic_sphere_radius().unwrap(), proj.center(), tol).unwrap();
            assert!(24. * 24. < bound.max_d2);
            let expected = densify(&input, PROJECTED_SEGMENT, tol, project);
            assert!(expected.len() > input.len());
            let mut path = Vec::new();
            densify_into(
                &mut path,
                input.into_iter(),
                Split::Even(PROJECTED_SEGMENT),
                tol,
                (0., 0.),
                Some(&bound),
                project,
            );
            assert_eq!(path, expected);
        }
    }

    #[test]
    fn orthographic_fill_bound_preserves_midpoint_decisions() {
        use crate::projection::{Projection, test_crs::projected};

        let mut skipped = 0;
        let mut bent_edges = 0;
        for (lon, lat) in [(0., 0.), (179.99, 25.), (-90., -80.), (45., 90.)] {
            let proj = Projection::parse(&projected(
                "Orthographic",
                r#""radius":6378137"#,
                &[
                    ("Latitude of natural origin", lat),
                    ("Longitude of natural origin", lon),
                    ("False easting", 500_000.0),
                    ("False northing", -350_000.0),
                ],
            ))
            .unwrap();
            for z in [0, 2, 12, 22] {
                let n = (1_u32 << z) as f64;
                let bound = OrthoBend::new(z, proj.orthographic_sphere_radius().unwrap());
                let project = |[x, y]: [f64; 2]| {
                    let wx = ((n / 2.).floor() + x / EXTENT) / n;
                    let wy = ((n / 2.).floor() + y / EXTENT) / n;
                    proj.forward_continuous(wx * 360. - 180., crate::tile::mercator_lat(wy))
                };
                for j in -4..=20 {
                    for i in -16..=80 {
                        let a = [i as f64 * 128., j as f64 * 512.];
                        let sa = project(a);
                        if !sa[0].is_finite() {
                            continue;
                        }
                        assert!(!bound.straight(a, a, sa, sa));
                        for (dx, dy) in [(1e-5, 0.), (1., -2.), (64., 32.), (-128., 0.), (1024., 1024.)] {
                            let b = [a[0] + dx, a[1] + dy];
                            let sb = project(b);
                            if !sb[0].is_finite() {
                                continue;
                            }
                            let actual = bent(project, a, b, sa, sb, 0.0);
                            bent_edges += usize::from(actual);
                            if bound.straight(a, b, sa, sb) {
                                skipped += 1;
                                assert!(!actual, "origin {lon},{lat} z{z} {a:?} → {b:?}");
                            }
                        }
                    }
                }
            }
        }
        assert!(skipped > 0 && bent_edges > 0);
    }

    #[test]
    fn ortho_chords_match_adaptive_subdivision() {
        use crate::projection::{Projection, test_crs::projected};
        let mut path = Vec::new();
        for (lon, lat) in [(0., 0.), (179.95, 25.), (-170., -75.), (35., 90.)] {
            let proj = Projection::parse(&projected(
                "Orthographic",
                r#""radius":6378137"#,
                &[("Latitude of natural origin", lat), ("Longitude of natural origin", lon)],
            ))
            .unwrap();
            for z in [0, 2, 10] {
                let n = 1u32 << z;
                let tile = RenderTile { canonical: TileId { z, x: n / 2, y: n / 2 }, overscaled_z: z, wrap: 0 };
                let tol = proj.units_per_turn() * BEND_PX / (512. * n as f64);
                let bound =
                    OrthoChords::new(&tile, proj.orthographic_sphere_radius().unwrap(), proj.center(), tol).unwrap();
                let project = |[x, y]: [f64; 2]| {
                    let wx = (tile.canonical.x as f64 + x / EXTENT) / n as f64;
                    let wy = (tile.canonical.y as f64 + y / EXTENT) / n as f64;
                    proj.forward_continuous(wx * 360. - 180., crate::tile::mercator_lat(wy))
                };
                for j in -2..=18 {
                    let input: Vec<_> = (-128..=1152)
                        .map(|i| [i as f64 * 8., j as f64 * 512. + (i as f64 * 0.09).sin() * 100.])
                        .collect();
                    let expected = densify(&input, PROJECTED_SEGMENT, tol, project);
                    path.clear();
                    densify_into(
                        &mut path,
                        input.into_iter(),
                        Split::Even(PROJECTED_SEGMENT),
                        tol,
                        (0., 0.),
                        Some(&bound),
                        project,
                    );
                    assert_eq!(path, expected, "{lon} {lat} z{z} row {j}");
                }
            }
        }
    }

    #[test]
    fn grid_split_leaves_broken_segments_whole() {
        let crossings = |a: [f64; 2], b: [f64; 2], cell: f64| {
            let mut out = Vec::new();
            grid_crossings(a, b, cell, 1.0, |p| out.push(p));
            out
        };
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(crossings([0.0, 0.0], [bad, 5.0], 16.0).is_empty());
            assert!(crossings([bad, 0.0], [5.0, 5.0], 16.0).is_empty());
            assert!(crossings([0.0, bad], [5.0, bad], 16.0).is_empty());
        }
        // An `i32` coordinate of a tile with a small extent, scaled to 8192.
        assert!(crossings([0.0, 0.0], [i32::MAX as f64 * 8192.0, 7.0], 16.0).is_empty());
        assert!(crossings([-1e300, 3.0], [1e300, 4.0], 16.0).is_empty());
        // Huge coordinates where `last / cell + 1.0` loses precision must terminate cleanly.
        assert!(crossings([1e18, 0.0], [1e18 + 1024.0, 0.0], 16.0).is_empty());
        // Too far out to tell one grid line from the next.
        assert!(crossings([1e20, 0.0], [1e20 + 65536.0, 0.0], 16.0).is_empty());
        // Stop before emitting a rounded point on a stationary grid line.
        assert!(crossings([0.25, -1e20], [1., -1e20 - 65536.], 16.).is_empty());
        // Non-positive or non-finite rounding units are rejected.
        for bad_unit in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut out = Vec::new();
            grid_crossings([0.0, 0.0], [12.0, 5.0], 4.0, bad_unit, |p| out.push(p));
            assert!(out.is_empty());
        }
        // The longest segment of GL JS's coordinates is still split.
        assert_eq!(crossings([-32768.0, 0.0], [32767.0, 0.0], 16.0).len(), 4095);
    }

    #[test]
    fn grid_split_matches_gl_js_subdivide_vertex_line() {
        // MapLibre GL JS `subdivision.test.ts`, "Line crosses several cells" (a grid of 4) and the
        // same line in negative coordinates.
        let flat = |p: [f64; 2]| p;
        assert_eq!(
            densify_grid(&[[0., 0.], [12., 5.]], 4., 1., flat),
            [[0., 0.], [4., 2.], [8., 3.], [10., 4.], [12., 5.]]
        );
        assert_eq!(
            densify_grid(&[[-1000., -1000.], [-1012., -1005.]], 4., 1., flat),
            [[-1000., -1000.], [-1004., -1002.], [-1008., -1003.], [-1010., -1004.], [-1012., -1005.]]
        );
        // Along a grid line, and inside one cell.
        assert_eq!(densify_grid(&[[0., 4.], [9., 4.]], 4., 1., flat), [[0., 4.], [4., 4.], [8., 4.], [9., 4.]]);
        assert_eq!(densify_grid(&[[1., 1.], [3., 2.]], 4., 1., flat), [[1., 1.], [3., 2.]]);
        // No grid (a line at high zoom) leaves the line as it is; the map's edge is still found.
        let line = [[0., 0.], [100., 0.]];
        assert_eq!(densify_grid(&line, f64::INFINITY, 1., flat), line);
        let edge = densify_grid(&line, f64::INFINITY, 1., |p| if p[0] > 30. { [f64::NAN; 2] } else { p });
        assert_eq!(edge.len(), 3);
        assert!((edge[1][0] - 30.).abs() < 1e-6);
    }

    #[test]
    fn mesh_refines_shared_curved_edges_but_leaves_straight_edges_alone() {
        let side = EXTENT / 2.;
        let square = [[0., 0.], [side, 0.], [side, side], [0., side]];
        let triangles = [0, 1, 2, 0, 2, 3];
        let mut flat = square.to_vec();
        let straight = subdivide(&mut flat, 0, &triangles, EXTENT, BEND_PX, 0.0, |p| p, None, &mut Vec::new(), &[]).0;
        assert_eq!(flat.len(), 4);
        assert_eq!(straight.len(), 6);
        let mut bent = square.to_vec();
        let curved = subdivide(
            &mut bent,
            0,
            &triangles,
            EXTENT,
            BEND_PX,
            0.0,
            |[x, y]| [x, y + 4. * (x / side).powi(2)],
            None,
            &mut Vec::new(),
            &[],
        )
        .0;
        assert!(curved.len() > straight.len());
        let center = [side / 2.; 2];
        assert_eq!(bent.iter().filter(|p| **p == center).count(), 1);
        assert!(curved.as_chunks::<3>().0.iter().all(|t| !t.contains(&0) || !t.contains(&2)));
    }

    #[test]
    fn fixed_step_splits_a_shared_diagonal_once_and_preserves_the_boundary() {
        let side = PROJECTED_SEGMENT;
        let mut points = vec![[0., 0.], [side, 0.], [side, side], [0., side]];
        let (triangles, intact) = subdivide(
            &mut points,
            0,
            &[0, 1, 2, 0, 2, 3],
            side,
            f64::INFINITY,
            0.,
            |_| panic!("length alone determines every split"),
            None,
            &mut Vec::new(),
            &[[0, 1], [1, 2], [2, 3], [3, 0]],
        );
        assert!(intact);
        assert_eq!(&points[4..], &[[side / 2.; 2]]);
        assert_eq!(triangles.len(), 12);
        assert!(triangles.as_chunks::<3>().0.iter().all(|t| t.contains(&4) && !(t.contains(&0) && t.contains(&2))));
    }

    #[test]
    fn bend_cache_is_local_and_only_reuses_passed_edges() {
        let mut edges = CheckedEdges::default();
        edges.reset(96);
        assert!(!edges.test(1, 2, || false));
        assert!(!edges.test(2, 1, || panic!("shared edge was retested")));
        assert!(edges.test(1, 2 + CheckedEdges::SLOTS, || true));
        assert!(edges.test(3, 4, || true));
        assert!(edges.test(4, 3, || true));
        edges.reset(96);
        assert!(edges.test(2, 1, || true));
        edges.reset(6);
        assert!(edges.0.is_empty());
    }

    #[test]
    fn cap_pruning_skips_single_boundary_contacts() {
        for (y, north) in [(0., true), (EXTENT, false)] {
            let mut points = vec![[0., y], [EXTENT, EXTENT / 2.], [0., EXTENT / 2.]];
            let tris = subdivide(
                &mut points,
                0,
                &[0, 1, 2],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                Some((north, !north)),
                &mut Vec::new(),
                &[],
            )
            .0;
            assert!(tris.is_empty());
            assert_eq!(points.len(), 3);
        }
    }

    #[test]
    fn pruning_preserves_polar_edges_in_draw_order() {
        let boundary = [[0., -32.], [EXTENT, -32.], [EXTENT, EXTENT + 32.], [0., EXTENT + 32.]];
        let run = |north: bool, south: bool, prune: bool| {
            let mut points = boundary.to_vec();
            let indices = subdivide(
                &mut points,
                0,
                &[0, 1, 2, 0, 2, 3],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                prune.then_some((north, south)),
                &mut Vec::new(),
                &[],
            )
            .0;
            let mut edges = Vec::new();
            for t in indices.as_chunks::<3>().0 {
                for i in 0..3 {
                    let (a, b) = (points[t[i]], points[t[(i + 1) % 3]]);
                    if (north && a[1] <= 0. && b[1] <= 0.) || (south && a[1] >= EXTENT && b[1] >= EXTENT) {
                        edges.push((a, b));
                    }
                }
            }
            (edges, points.len())
        };
        for (n, s) in [(true, false), (false, true), (true, true)] {
            let (expected, full) = run(n, s, false);
            let (actual, pruned) = run(n, s, true);
            assert!(!expected.is_empty());
            assert_eq!(actual, expected);
            assert!(pruned < full);
        }
        // A triangle touching the polar boundary at only one vertex (with none past it) is pruned.
        let mut one_touch = vec![[0., 0.], [EXTENT, EXTENT / 2.], [0., EXTENT / 2.]];
        assert!(
            subdivide(
                &mut one_touch,
                0,
                &[0, 1, 2],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                Some((true, false)),
                &mut Vec::new(),
                &[],
            )
            .0
            .is_empty()
        );
        // A triangle with one vertex strictly past the polar boundary can still produce a polar edge.
        let mut past = vec![[0., -64.], [EXTENT, 32.], [0., 32.]];
        assert!(
            !subdivide(
                &mut past,
                0,
                &[0, 1, 2],
                PROJECTED_SEGMENT,
                BEND_PX,
                0.0,
                |p| p,
                Some((true, false)),
                &mut Vec::new(),
                &[],
            )
            .0
            .is_empty()
        );
    }

    #[test]
    fn subdivision_keeps_indices_relative_to_each_polygon() {
        let polygon = [[0., 0.], [4., 0.], [0., 4.]];
        let mut single = polygon.to_vec();
        let expected = subdivide(&mut single, 0, &[0, 1, 2], 2., BEND_PX, 0.0, |p| p, None, &mut Vec::new(), &[]).0;
        assert!(single.len() > polygon.len());
        // The outline pass projects only this prefix, even after triangulation is refined.
        assert_eq!(&single[..polygon.len()], &polygon);

        let prefix = [[11., 10.], [10., 10.], [11., 11.]];
        let mut shared = prefix.to_vec();
        shared.extend_from_slice(&polygon);
        let actual =
            subdivide(&mut shared, prefix.len(), &[0, 1, 2], 2., BEND_PX, 0.0, |p| p, None, &mut Vec::new(), &[]).0;
        assert_eq!(actual, expected);
        assert_eq!(&shared[..prefix.len()], &prefix);
        assert_eq!(&shared[prefix.len()..], &single);
    }

    #[test]
    fn projected_s_curve_refines_even_when_the_midpoint_is_exact() {
        let line = [[-1., 0.], [1., 0.]];
        let curve = |[x, _]: [f64; 2]| [16. * x, 8. * x * (1. - x * x)];
        let points = densify(&line, 2., BEND_PX, curve);
        assert!(points.len() > 2);
        for pair in points.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            for i in 1..64 {
                let t = i as f64 / 64.;
                let y = curve([a[0] + t * (b[0] - a[0]), 0.])[1];
                assert!((y - ((1. - t) * curve(a)[1] + t * curve(b)[1])).abs() <= BEND_PX);
            }
        }
        let reverse = densify(&[line[1], line[0]], 2., BEND_PX, curve);
        assert!(points.iter().eq(reverse.iter().rev()));
        assert_eq!(densify(&line, 2., BEND_PX, |[x, y]| [16. * x, y]), line);
    }

    #[test]
    fn projected_quarter_sample_finds_both_edges_of_a_visible_sliver() {
        let line = [[0., 0.], [1., 0.]];
        let visible = |p: [f64; 2]| if (0.2..=0.3).contains(&p[0]) { p } else { [f64::NAN; 2] };
        let points = densify(&line, 1., BEND_PX, visible);
        let on: Vec<_> = points.into_iter().filter(|&p| visible(p)[0].is_finite()).collect();
        assert!(on.len() >= 3);
        assert!((on.first().unwrap()[0] - 0.2).abs() < 1e-9);
        assert!((on.last().unwrap()[0] - 0.3).abs() < 1e-9);
    }

    #[test]
    fn globe_keeps_a_parallel_grazing_the_horizon() {
        let view = crate::View { zoom: 1., ..crate::View::tile(0, 0, 0, 512) };
        let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
        // Choose a parallel visible only between longitudes -0.5 and +0.5 degrees.
        let r = warp.globe_radius_px();
        let lat = (r / (r + 768.) / 0.5_f64.to_radians().cos()).acos().to_degrees();
        let xy = |lon: f64| [0.5 + lon / 360., crate::tile::mercator_y(lat)];
        let line = [xy(-1.), xy(3.)];
        let project = |p| warp.world_to_crs(p);
        for p in [line[0], mid(line[0], line[1]), line[1]] {
            assert!(!project(p)[0].is_finite());
        }
        let points = densify(&line, 1. / 64., BEND_PX, project);
        let xs: Vec<_> = points.into_iter().map(project).map(|p| p[0]).filter(|x| x.is_finite()).collect();
        assert!(xs.first().is_some_and(|x| *x < -0.2));
        assert!(xs.last().is_some_and(|x| *x > 0.2));
    }

    #[test]
    fn projected_paths_append_without_joining_at_the_map_edge() {
        let project = |p: [f64; 2]| if p[0] > 1.0 { [f64::NAN; 2] } else { p };
        let mut out = vec![[-5.0, 0.0]];
        densify_into(&mut out, std::iter::empty(), Split::Even(2.0), 0.1, (0.0, 0.0), None, project);
        densify_into(&mut out, [[0.0, 0.0], [2.0, 0.0]].into_iter(), Split::Even(2.0), 0.1, (0.0, 0.0), None, project);
        assert_eq!(out, [[-5.0, 0.0], [0.0, 0.0], [1.0, 0.0], [2.0, 0.0]]);
    }

    #[test]
    fn batch_matches_keep_fallbacks_in_source_order_across_words() {
        use serde_json::json;
        use std::sync::Arc;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"wide","source":"s","type":"circle","filter":[">",["number",["get","lanes"]],1]},
            {"id":"any","source":"s","type":"circle","filter":["has","lanes"]}
        ]}));
        let selection = style.layers[0].filter_batch.as_ref().unwrap();
        let inputs = (0..67)
            .map(|i| {
                // A resolved image cannot be encoded in the batch input frame.
                let lanes = match i {
                    0 | 32 | 63 => Value::ResolvedImage(Arc::new(ex::value::ResolvedImage::new("x", true))),
                    31 | 33 | 64 | 66 => Value::Number(2.),
                    _ => Value::Number(1.),
                };
                let o = Arc::new([("lanes".into(), lanes)].into_iter().collect());
                ex::Properties::Object(o)
            })
            .collect::<Vec<_>>();
        for len in [0, 1, 31, 32, 33, 64, 67] {
            let matches = selection
                .evaluate_many(&ex::Environment::at_zoom(0.), &inputs[..len], |p| (p, ex::GeometryType::Point));
            assert_eq!(
                matches.features_for(selection),
                [31, 33, 64, 66].into_iter().filter(|&i| i < len).collect::<Vec<_>>()
            );
            assert_eq!(
                matches.features_for(style.layers[1].filter_batch.as_ref().unwrap()),
                (0..len).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn shared_classes_keep_each_features_sort_key_geometry_and_id() {
        use serde_json::json;
        let style = crate::style::Style::parse(json!({"layers":[
            {"id":"roads","source":"s","type":"circle","layout":{"circle-sort-key":["get","order"]},
             "filter":["all",["==",["get","class"],"road"],[">",["number",["get","lanes"]],1]]},
            {"id":"selected","source":"s","type":"circle","filter":["has","class"]},
            {"id":"one","source":"s","type":"circle","filter":["==",["id"],1]}
        ]}));
        let transform = Transform::new([0., 0.], 0., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let layer = mvt::Layer {
            name: "points".into(),
            extent: 4096,
            features: [json!(2), json!(2), json!(1), json!("bad"), json!("bad")]
                .into_iter()
                .enumerate()
                .map(|(i, lanes)| {
                    let Value::Object(o) = Value::from_json(&json!({"class":"road", "lanes":lanes,"order":10-i}))
                    else {
                        unreachable!()
                    };
                    mvt::Feature {
                        id: Some(mvt::FeatureId::Number(i as f64)),
                        ty: GeomType::Point,
                        properties: ex::Properties::Object(o),
                        geometry: crate::mvt::Geometry::from_paths(vec![vec![[i as i32, 0]]]),
                    }
                })
                .collect(),
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &layer, buckets: None };
        let first = ctx.bucket_features(&style.layers[0], &tf, Some("circle-sort-key"));
        assert_eq!(first.iter().map(|f| f.index).collect::<Vec<_>>(), [1, 0]);
        assert!(tf.points_in_tile(first[0].index).eq([[2., 0.]]));
        // A failed number guard in the first filter must not suppress the second filter.
        assert_eq!(ctx.bucket_features(&style.layers[1], &tf, None).len(), 5);
        let by_id = ctx.bucket_features(&style.layers[2], &tf, None);
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].index, 1);
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
    }

    #[test]
    fn shared_filters_match_individual_evaluation() {
        use ex::{Properties, TagTable};
        use serde_json::json;

        let filters = json!([
            ["==", ["get", "kind"], 0],
            ["==", "kind", "0"],
            ["==", true, ["get", "kind"]],
            ["==", "kind", null],
            ["all", ["==", ["get", "kind"], 0], ["has", "rank"]],
            ["any", ["==", "kind", "0"], ["has", "rank"]],
            ["==", ["get", "kind"], "A", ["collator", {"case-sensitive": false}]],
            ["==", ["get", "kind", ["get", "nested"]], 0]
        ]);
        let layers: Vec<_> = filters
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, f)| {
                json!({
                    "id": i.to_string(), "type": "circle", "source": "points", "filter": f,
                    "layout": {"circle-sort-key": ["get", "rank"]}
                })
            })
            .collect();
        let mut style = crate::style::Style::parse(json!({"version": 8, "layers": layers}));
        let transform = Transform::new([0.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let mut properties: Vec<_> = [
            json!({"kind": -0.0, "rank": 2}),
            json!({"kind": 0, "rank": 1}),
            json!({"kind": "0"}),
            json!({"kind": true}),
            json!({"kind": null}),
            json!({"nested": {"kind": 0}}),
            json!({"kind": "a"}),
        ]
        .iter()
        .map(|j| {
            let Value::Object(o) = Value::from_json(j) else { unreachable!() };
            Properties::Object(o)
        })
        .collect();
        // Duplicate MVT keys use the last valid tag, even if followed by a bad value index.
        properties.push(Properties::tags(
            std::sync::Arc::new(TagTable::new(
                vec!["kind".into()],
                vec![Value::Bool(true), Value::Number(0.)],
                vec![0, 0, 0, 1, 0, 2],
            )),
            0..6,
        ));
        properties.push(Properties::Object(std::sync::Arc::new(
            [("kind".into(), Value::Number(f64::NAN))].into_iter().collect(),
        )));
        let points = mvt::Layer {
            name: "p".into(),
            extent: 4096,
            features: properties
                .into_iter()
                .map(|properties| mvt::Feature {
                    id: None,
                    properties,
                    ty: GeomType::Point,
                    geometry: crate::mvt::Geometry::from_paths(vec![vec![[1, 2]]]),
                })
                .collect(),
        };
        let tf = TileFeatures { tile: dummy_tile(), mask: &Mask::empty(), layer: &points, buckets: None };
        for (i, layer) in style.layers.iter_mut().enumerate() {
            assert!(layer.filter().is_some(), "filter {i}");
            let indices = |layer: &Layer| {
                ctx.bucket_features(layer, &tf, Some("circle-sort-key")).iter().map(|f| f.index).collect::<Vec<_>>()
            };
            let matched = indices(layer);
            layer.filter_batch = None;
            assert_eq!(matched, indices(layer), "filter {i}");
            if i == 4 {
                assert_eq!(matched, [1, 0]);
            }
        }
        assert_eq!(ctx.filter_matches.borrow().len(), 1);
    }

    #[test]
    fn masks_share_coverage_without_reusing_parent_only_or_wrapped_masks() {
        let transform = Transform::new([0.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let parent = RenderTile { overscaled_z: 0, wrap: 0, canonical: TileId { z: 0, x: 0, y: 0 } };
        let child = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 1, y: 1 } };
        let parent_only = ctx.masks(&[parent], 32, 32);
        let family = ctx.masks(&[parent, child], 32, 32);
        assert!(Rc::ptr_eq(&family, &ctx.masks(&[parent, child], 32, 32)));
        assert!(parent_only[0].get(24, 24));
        assert!(!family[0].get(24, 24));
        assert!(family[1].get(24, 24));
        assert!(family[0].get(8, 8));
        assert!(!family[1].get(8, 8));

        let reversed = ctx.masks(&[child, parent], 32, 32);
        for y in 0..32 {
            for x in 0..32 {
                assert_eq!(reversed[0].get(x, y), family[1].get(x, y));
                assert_eq!(reversed[1].get(x, y), family[0].get(x, y));
            }
        }
        let wrapped = ctx.masks(&[parent, RenderTile { wrap: 1, ..child }], 32, 32);
        assert!(wrapped[0].get(24, 24));
        assert!(!wrapped[1].get(24, 24));
        let larger = ctx.masks(&[parent, child], 64, 32);
        assert!(!larger[0].get(63, 24));
        assert!(larger[1].get(63, 24));
        assert!(!Rc::ptr_eq(&family, &larger));
    }

    #[test]
    fn mask_cache_distinguishes_tile_order_and_clip() {
        let transform = Transform::new([0., 0.], 1., 0., 32., 32., 1.);
        let images = crate::sprite::ImageMap::default();
        let ctx = Ctx::new(&transform, &images);
        let left = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 0, y: 0 } };
        let right = RenderTile { overscaled_z: 2, canonical: TileId { x: 1, ..left.canonical }, ..left };
        let tiles = [left, right];
        let clip = [0, 0, 16, 16];
        let visible = ctx.tiles_inside(&tiles, 32, 32, clip);
        assert_eq!(*visible, [true, false]);
        assert!(Rc::ptr_eq(&visible, &ctx.tiles_inside(&tiles, 32, 32, clip)));
        assert_eq!(*ctx.tiles_inside(&tiles, 32, 32, [16, 0, 32, 16]), [false, true]);
        assert_eq!(*ctx.tiles_inside(&[right, left], 32, 32, clip), [false, true]);
        assert!(ctx.masks(&[], 32, 32).is_empty());
        assert!(ctx.raster_masks(&tiles.map(|t| (t, t.canonical)), 32, 32).is_none());
    }

    #[test]
    fn new_render_context_reprojects_the_same_tile_set() {
        let images = crate::sprite::ImageMap::default();
        let tile = RenderTile { overscaled_z: 1, wrap: 0, canonical: TileId { z: 1, x: 1, y: 1 } };
        let first = Transform::new([0.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let second = Transform::new([30.0, 0.0], 0.0, 0.0, 32.0, 32.0, 1.0);
        let a = Ctx::new(&first, &images).masks(&[tile], 32, 32);
        let b = Ctx::new(&second, &images).masks(&[tile], 32, 32);
        assert!(!a[0].get(8, 24));
        assert!(b[0].get(8, 24));
    }

    #[test]
    fn circle_sort_key_orders_overlapping_points_across_tiles() {
        use crate::{Renderer, View};
        use serde_json::json;

        // Longitude zero is a tile boundary. Both rows use the same two tiles but need opposite draw orders.
        let point = |lng: f64, lat: f64, color: &str, rank: i32| {
            json!({
                "type":"Feature", "properties":{"color":color,"rank":rank},
                "geometry":{"type":"Point","coordinates":[lng,lat]}
            })
        };
        let mut style = json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                point(-0.5, 14., "red", 3), point(0.5, 14., "blue", 2),
                point(-0.5, 6., "red", 0), point(0.5, 6., "blue", 1)
            ]}}},
            "layers":[{"id":"points","source":"s","type":"circle",
                "layout":{"circle-sort-key":["get","rank"]},
                "paint":{"circle-radius":12,"circle-color":["get","color"]}}]
        });
        let view = View { center: [0., 10.], zoom: 2., tiled: false, ..View::tile(0, 0, 0, 128) };
        let render = |style: &serde_json::Value| Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
        let pixels = render(&style);
        let center = |y: usize| &pixels[(128 * y + 64) * 4..][..4];
        assert_eq!(center(41), [255, 0, 0, 255]);
        assert_eq!(center(87), [0, 0, 255, 255]);

        // Equal keys preserve the original tile and feature order.
        for feature in style["sources"]["s"]["data"]["features"].as_array_mut().unwrap() {
            feature["properties"]["rank"] = json!(1);
        }
        let tied = render(&style);
        style["layers"][0]["layout"] = json!({});
        assert!(tied == render(&style));
    }

    #[test]
    fn shared_circle_paint_tracks_zoom_and_per_feature_opacity() {
        use crate::{Renderer, View};
        let mut style = serde_json::json!({
            "version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                {"type":"Feature","properties":{"r":4,"a":0.25},"geometry":{"type":"Point","coordinates":[-8,0]}},
                {"type":"Feature","properties":{"r":7,"a":0.75},"geometry":{"type":"Point","coordinates":[8,0]}}
            ]}}},
            "layers":[{"id":"c","source":"s","type":"circle","paint":{
                "circle-radius":["get","r"], "circle-opacity":["get","a"], "circle-color":"#0088ff",
                "circle-stroke-width":["interpolate",["linear"],["zoom"],2,1,3,5],
                "circle-stroke-color":"#ee8800", "circle-stroke-opacity":0.6
            }}]
        });
        let view = |zoom| View { center: [0., 0.], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut shared = Renderer::new(&style.to_string(), view(2.)).unwrap();
        let paint = &mut style["layers"][0]["paint"];
        paint["circle-stroke-opacity"] = serde_json::json!(["case", ["has", "r"], 0.6, 0.]);
        paint["circle-stroke-width"][4] = serde_json::json!(["case", ["has", "r"], 1, 0]);
        for z in [2., 2.75, 2.25, 2.] {
            let mut reference = Renderer::new(&style.to_string(), view(z)).unwrap();
            assert!(
                !reference.style.layers[0]
                    .paint(crate::expression::style::Paint::CircleStrokeWidth)
                    .is_feature_constant()
            );
            shared.set_view(view(z));
            let actual = shared.render().unwrap();
            assert!(actual.iter().any(|&v| v != 0));
            assert!(actual == reference.render().unwrap(), "zoom {z}");
        }
    }

    #[test]
    fn shared_fill_paint_tracks_zoom_and_matches_per_feature_evaluation() {
        use crate::{Renderer, View};
        // The polygon crosses tile boundaries. Its hole and the second polygon both
        // exercise the separate outline pass after reusing the vertex scratch space.
        let mut style = serde_json::json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {"type": "Feature", "properties": {"alpha": 0.3},
                "geometry": {"type": "MultiPolygon", "coordinates": [
                    [[[-10,-8],[4,-8],[4,8],[-10,8],[-10,-8]], [[-6,-3],[-6,3],[-2,3],[-2,-3],[-6,-3]]],
                    [[[6,-5],[10,1],[6,5],[6,-5]]]
                ]}}}},
            "layers": [{"id": "f", "source": "g", "type": "fill",
                "paint": {"fill-color": "#0088ff", "fill-outline-color": "#f36307",
                    "fill-opacity": ["interpolate", ["linear"], ["zoom"], 2, 0.3, 3, 0.8]}}]
        });
        let view = |zoom| View { center: [0.0, 0.0], zoom, bearing: 17.0, tiled: false, ..View::tile(0, 0, 0, 256) };
        let mut shared = Renderer::new(&style.to_string(), view(2.0)).unwrap();
        assert!(shared.style.layers[0].paint(crate::expression::style::Paint::FillOpacity).is_feature_constant());
        style["layers"][0]["paint"]["fill-opacity"][4] = serde_json::json!(["number", ["get", "alpha"]]);
        let dynamic = style.to_string();
        let mut previous = None;
        for zoom in [2.0, 2.75, 2.25, 2.0] {
            let mut reference = Renderer::new(&dynamic, view(zoom)).unwrap();
            assert!(
                !reference.style.layers[0].paint(crate::expression::style::Paint::FillOpacity).is_feature_constant()
            );
            shared.set_view(view(zoom));
            let rgba = shared.render().unwrap();
            assert!(rgba.iter().any(|&v| v != 0));
            assert!(rgba == reference.render().unwrap(), "zoom {zoom}");
            assert!(previous.as_ref() != Some(&rgba));
            previous = Some(rgba);
        }
    }

    #[test]
    fn circle_early_cull_matches_full_scan_and_queries() {
        use crate::{Renderer, View};
        let mut features = Vec::new();
        for i in 0..400 {
            let lng = -0.02 + (i % 20) as f64 * 0.002;
            let lat = 51.48 + (i / 20) as f64 * 0.002;
            features.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": {"c": if i % 2 == 0 { "#e63946" } else { "#1d3557" }, "k": (i * 7) % 13, "z": 0.0},
                "geometry": {"type": "Point", "coordinates": [lng, lat]}
            }));
        }
        features.push(serde_json::json!({
            "type": "Feature",
            "id": 901,
            "properties": {"c": "#2a9d8f", "k": 1, "z": 0.0},
            "geometry": {"type": "MultiPoint", "coordinates": [[-0.015, 51.49], [0.0, 51.5], [0.015, 51.51]]}
        }));
        features.push(serde_json::json!({
            "type": "Feature",
            "id": 902,
            "properties": {"c": "#f4a261", "k": 2, "z": 0.0},
            "geometry": {"type": "LineString", "coordinates": [[-0.01, 51.495], [0.0, 51.5], [0.01, 51.505]]}
        }));
        let fc = serde_json::json!({"type": "FeatureCollection", "features": features});
        let make_style = |radius: serde_json::Value, translate: [f64; 2], anchor: &str| {
            serde_json::json!({
                "version": 8,
                "sources": {"g": {"type": "geojson", "data": fc}},
                "layers": [{
                    "id": "pts",
                    "type": "circle",
                    "source": "g",
                    "layout": {"circle-sort-key": ["get", "k"]},
                    "paint": {
                        "circle-radius": radius,
                        "circle-stroke-width": 1.5,
                        "circle-color": ["get", "c"],
                        "circle-opacity": 0.7,
                        "circle-stroke-color": "#111111",
                        "circle-translate": translate,
                        "circle-translate-anchor": anchor
                    }
                }]
            })
            .to_string()
        };
        let cases = [
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: 0.0,
                    width: 16,
                    height: 128,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                },
                [0.0, 0.0],
                "map",
            ),
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: 37.0,
                    width: 48,
                    height: 96,
                    pixel_ratio: 2.0,
                    margin: 0,
                    tiled: false,
                },
                [18.0, -14.0],
                "map",
            ),
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 14.95,
                    bearing: -52.0,
                    width: 48,
                    height: 96,
                    pixel_ratio: 2.0,
                    margin: 0,
                    tiled: false,
                },
                [-15.0, 12.0],
                "viewport",
            ),
            (
                View {
                    center: [0.0, 51.5],
                    zoom: 12.0,
                    bearing: 0.0,
                    width: 256,
                    height: 256,
                    pixel_ratio: 1.0,
                    margin: 0,
                    tiled: false,
                },
                [0.0, 0.0],
                "map",
            ),
        ];
        for (i, (view, tr, anchor)) in cases.into_iter().enumerate() {
            let culled_style = make_style(serde_json::json!(4.0), tr, anchor);
            let full_style = make_style(serde_json::json!(["+", 4.0, ["get", "z"]]), tr, anchor);
            let mut culled = Renderer::new(&culled_style, view).unwrap();
            let mut full = Renderer::new(&full_style, view).unwrap();
            culled.enable_feature_queries();
            full.enable_feature_queries();
            let rgba_c = culled.render().unwrap();
            let rgba_f = full.render().unwrap();
            assert!(rgba_c.iter().any(|&b| b != 0), "case {i} should draw visible circles");
            assert_eq!(rgba_c, rgba_f, "case {i} RGBA mismatch");
            let req = serde_json::json!({"bounds": [0.0, 0.0, view.width as f64, view.height as f64]}).to_string();
            let hits_c = culled.take_feature_index().unwrap().query_json(&req).unwrap();
            let hits_f = full.take_feature_index().unwrap().query_json(&req).unwrap();
            assert_eq!(hits_c, hits_f, "case {i} query mismatch");
        }
    }

    #[test]
    fn fill_and_line_early_cull_match_unclipped_draws_and_queries() {
        use crate::{Renderer, View};
        let mut features = Vec::new();
        for i in 0..48 {
            let lng = -0.012 + (i % 8) as f64 * 0.0035;
            let lat = 51.492 + (i / 8) as f64 * 0.0025;
            features.push(serde_json::json!({
                "type": "Feature",
                "id": i + 1,
                "properties": { "cat": i % 3, "w": 1.5 + (i % 4) as f64 * 1.5 },
                "geometry": {
                    "type": "Polygon",
                    "coordinates": [[
                        [lng, lat],
                        [lng + 0.0018, lat],
                        [lng + 0.0018, lat + 0.0012],
                        [lng, lat + 0.0012],
                        [lng, lat]
                    ]]
                }
            }));
            features.push(serde_json::json!({
                "type": "Feature",
                "id": 100 + i,
                "properties": { "cat": i % 3, "w": 1.5 + (i % 4) as f64 * 1.5 },
                "geometry": {
                    "type": "LineString",
                    "coordinates": [
                        [lng - 0.0005, lat + 0.0003],
                        [lng + 0.0010, lat + 0.0016],
                        [lng + 0.0022, lat + 0.0002]
                    ]
                }
            }));
        }
        let style = serde_json::json!({
            "version": 8,
            "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": features } } },
            "layers": [
                { "id": "bg", "type": "background", "paint": { "background-color": "#f8fafc" } },
                {
                    "id": "fills", "type": "fill", "source": "s",
                    "filter": ["==", ["geometry-type"], "Polygon"],
                    "paint": {
                        "fill-color": ["match", ["get", "cat"], 0, "#3182ce", 1, "#38a169", "#d69e2e"],
                        "fill-opacity": 0.75,
                        "fill-outline-color": "#1a202c",
                        "fill-translate": [3, -2]
                    }
                },
                {
                    "id": "thin-lines", "type": "line", "source": "s",
                    "filter": ["==", ["geometry-type"], "LineString"],
                    "paint": { "line-color": "#4a5568", "line-width": 1.2, "line-translate": [-2, 2] }
                },
                {
                    "id": "wide-lines", "type": "line", "source": "s",
                    "filter": ["==", ["geometry-type"], "LineString"],
                    "layout": { "line-join": "miter", "line-cap": "square" },
                    "paint": {
                        "line-color": ["match", ["get", "cat"], 0, "#e53e3e", 1, "#805ad5", "#dd6b20"],
                        "line-width": ["get", "w"],
                        "line-offset": 2.0,
                        "line-blur": 0.8,
                        "line-dasharray": [2, 1]
                    }
                }
            ]
        })
        .to_string();

        for (bearing, dpr) in [(0.0, 1.0), (33.0, 2.0)] {
            let view = View {
                center: [0.0, 51.5],
                zoom: 15.2,
                bearing,
                width: 96,
                height: 96,
                pixel_ratio: dpr,
                margin: 0,
                tiled: false,
            };
            let mut r = Renderer::new(&style, view).unwrap();
            r.enable_feature_queries();
            let px_cull = r.render().unwrap();
            let idx_cull = r.take_feature_index().unwrap();

            let wide_view = View { width: 288, height: 288, ..view };
            let mut rw = Renderer::new(&style, wide_view).unwrap();
            let px_wide = rw.render().unwrap();
            let w_px = (view.width as f64 * dpr) as usize;
            let h_px = (view.height as f64 * dpr) as usize;
            let ww_px = (wide_view.width as f64 * dpr) as usize;
            let ox = (ww_px - w_px) / 2;
            let oy = (ww_px - h_px) / 2;
            let mut cropped = Vec::with_capacity(w_px * h_px * 4);
            for y in 0..h_px {
                let start = ((oy + y) * ww_px + ox) * 4;
                cropped.extend_from_slice(&px_wide[start..start + w_px * 4]);
            }
            assert_eq!(px_cull, cropped, "fill/line cull mismatch bearing={bearing} dpr={dpr}");
            let hits = idx_cull
                .query_json(&serde_json::json!({"bounds": [0, 0, view.width, view.height]}).to_string())
                .unwrap();
            assert!(!hits.is_empty());
        }
    }
}
