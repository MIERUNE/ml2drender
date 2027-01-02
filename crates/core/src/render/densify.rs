//! Projected curve densification, smooth-tile bicubic fits, and triangle subdivision.

use super::{EXTENT, HashMap, Rc, RefCell, RenderTile};

/// Conservative step at a projection boundary or on a tile with an unreliable grid.
pub(super) const PROJECTED_SEGMENT: f64 = EXTENT / 32.0;

// Cap the initial step at 1/32 of the world and one canonical tile. On
// smooth tiles, projected error decides whether shorter segments are needed.
pub(super) fn projected_step(z: u8) -> f64 {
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
pub(crate) const SMOOTH_BUFFER: f64 = EXTENT / 4.0;
pub(super) const SMOOTH_GRID: usize = 24;
pub(super) const CUBIC_HALF: f64 = EXTENT / 2.0 + SMOOTH_BUFFER;
/// How far a tile's `Cubic` may be off, in CSS pixels.
pub(super) const CUBIC_PX: f64 = 1e-4;

// Only the projected grid and the chord test are camera-independent. Recheck
// flatness, the screen-space fit and its error for each new view.
pub(super) type SmoothGrid = Rc<(Box<[[f64; 2]]>, Rc<Cubic>)>;

/// The projection over a smooth tile and its buffer as a bicubic, fitted to nodes of its grid.
#[derive(Debug)]
pub(crate) struct Cubic {
    c: [[[f64; 2]; 4]; 4],
    /// The largest distance from the grid's nodes, in CRS units.
    pub(super) error: f64,
}

impl Cubic {
    pub(super) fn fit(grid: &[[f64; 2]]) -> Self {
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
    pub(super) fn at(&self, [u, v]: [f64; 2]) -> [f64; 2] {
        let row = |c: &[[f64; 2]; 4], a: usize| c[0][a] + u * (c[1][a] + u * (c[2][a] + u * c[3][a]));
        [0, 1]
            .map(|a| row(&self.c[0], a) + v * (row(&self.c[1], a) + v * (row(&self.c[2], a) + v * row(&self.c[3], a))))
    }
}
#[derive(Debug, Default)]
pub(crate) struct SmoothGrids(RefCell<Vec<(crate::tile::TileId, SmoothGrid)>>);

impl SmoothGrids {
    pub(super) fn get(
        &self,
        id: crate::tile::TileId,
        build: impl FnOnce() -> Option<SmoothGrid>,
    ) -> Option<SmoothGrid> {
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

pub(super) fn mid(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}

/// Split at most `max` apart in source space, then refine where projected samples
/// stray from linear interpolation by more than `tol` or cross the map boundary.
/// Keep the along-chord error too, since dashes and gradients depend on progress.
pub fn densify(line: &[[f64; 2]], max: f64, tol: f64, project: impl Fn([f64; 2]) -> [f64; 2]) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(line.len());
    densify_into(&mut out, line.iter().copied(), Split::Even(max), tol, DensifyBounds::default(), project);
    out
}

/// `line` split as MapLibre GL JS splits a globe's (`subdivideVertexLine`): where it crosses the
/// lines of a grid of `cell`, the crossings rounded to `unit` along those lines, and at the map's
/// edge. Its segments are drawn straight however much they bend.
#[cfg(test)]
pub fn densify_grid(line: &[[f64; 2]], cell: f64, unit: f64, project: impl Fn([f64; 2]) -> [f64; 2]) -> Vec<[f64; 2]> {
    densify_grid_bounded(line, cell, unit, (0.0, 0.0), None, project)
}

/// Like `densify_grid`, with `(safe_r2, safe_d2)` certifying that any segment of squared length
/// at most `safe_d2` with both projected endpoints inside squared radius `safe_r2` cannot cross
/// the horizon, and optional `visible_y` skipping intermediate grid crossings and bend probes on
/// segments strictly on one hidden side of a pure globe's horizon.
pub(crate) fn densify_grid_bounded(
    line: &[[f64; 2]],
    cell: f64,
    unit: f64,
    safe_disk: (f64, f64),
    visible_y: Option<[f64; 2]>,
    project: impl Fn([f64; 2]) -> [f64; 2],
) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(line.len());
    let bounds = DensifyBounds { safe_disk, ortho: None, visible_y, skip_hidden_split: visible_y.is_some() };
    densify_into(&mut out, line.iter().copied(), Split::Grid { cell, unit }, f64::INFINITY, bounds, project);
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
pub(super) struct OrthoChords {
    origin: [f64; 2],
    view: (f64, f64),
    scale: f64,
    pub(super) max_d2: f64,
}

impl OrthoChords {
    pub(super) fn new(tile: &RenderTile, radius: f64, [lon, lat]: [f64; 2], tol: f64) -> Option<Self> {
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
pub(super) struct OrthoBend {
    scale2: f64,
    radius: f64,
}

impl OrthoBend {
    pub(super) fn new(z: u8, radius: f64) -> Self {
        let scale = std::f64::consts::TAU / (EXTENT * (1u64 << z) as f64);
        Self { scale2: scale * scale, radius }
    }

    pub(super) fn straight(&self, a: [f64; 2], b: [f64; 2], sa: [f64; 2], sb: [f64; 2]) -> bool {
        let d2 = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)) * self.scale2;
        let bound = self.radius * (2.0 * d2 + 1e-10);
        let chord2 = (sa[0] - sb[0]).powi(2) + (sa[1] - sb[1]).powi(2);
        chord2.is_normal() && chord2 > bound * bound
    }
}

/// Marks a point whose projection is not known yet. A point off the map has NaN.
pub(super) const UNPROJECTED: [f64; 2] = [f64::INFINITY; 2];

/// Where `densify_into` writes a path. It has projected most points to test how the path bends,
/// so a destination can keep their CRS coordinates for the next step.
pub(super) trait PathSink {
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

/// Geometric fast-path bounds for [`densify_into`].
#[derive(Clone, Copy, Default)]
pub(super) struct DensifyBounds<'a> {
    pub(super) safe_disk: (f64, f64),
    pub(super) ortho: Option<&'a OrthoChords>,
    /// Source `y` range `[min_y, max_y]` outside which every point is hidden behind a pure globe's horizon.
    pub(super) visible_y: Option<[f64; 2]>,
    /// Skip `Split` intermediate points on segments staying strictly on one hidden side of `visible_y`.
    pub(super) skip_hidden_split: bool,
}

// Each call starts a new path, even when the destination already contains other paths.
pub(super) fn densify_into<S: PathSink>(
    out: &mut S,
    line: impl Iterator<Item = [f64; 2]>,
    split: Split,
    tol: f64,
    bounds: DensifyBounds<'_>,
    project: impl Fn([f64; 2]) -> [f64; 2],
) {
    let DensifyBounds { safe_disk, ortho, visible_y, skip_hidden_split } = bounds;
    let y_hidden = |y: f64| visible_y.is_some_and(|[lo, hi]| y < lo || y > hi);
    let both_y_hidden = |a: [f64; 2], b: [f64; 2], pad: f64| {
        visible_y.is_some_and(|[lo, hi]| (a[1] < lo - pad && b[1] < lo - pad) || (a[1] > hi + pad && b[1] > hi + pad))
    };
    let split_pad = match split {
        Split::Grid { unit, .. } => unit,
        Split::Even(_) => 0.0,
    };
    type P = ([f64; 2], [f64; 2]);
    #[expect(clippy::too_many_arguments)]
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
            if both_y_hidden(a, p, 0.0) {
                if pa.is_none() {
                    out.project_last([f64::NAN; 2]);
                }
                projected = Some([f64::NAN; 2]);
            } else {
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
                        let q = if y_hidden(a[1]) { [f64::NAN; 2] } else { project(a) };
                        out.project_last(q);
                        q
                    });
                    let qp = if y_hidden(p[1]) { [f64::NAN; 2] } else { project(p) };
                    bend((a, qa), (p, qp), BEND_DEPTH, tol, safe_disk, None, &project, out);
                    projected = Some(qp);
                }
            }
        }
        out.add(p, projected.unwrap_or(UNPROJECTED));
        prev = Some((p, projected));
    };
    let mut previous = None::<[f64; 2]>;
    for p in line {
        if let Some(a) = previous.replace(p)
            && !(skip_hidden_split && both_y_hidden(a, p, split_pad))
        {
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
pub(super) struct CheckedEdges(pub(super) Vec<(usize, usize)>);

impl CheckedEdges {
    pub(super) const SLOTS: usize = 128;

    pub(super) fn reset(&mut self, indices: usize) {
        self.0.clear();
        // Avoid initializing the table for small polygons.
        if indices >= 16 * 3 {
            self.0.resize(Self::SLOTS, (usize::MAX, usize::MAX));
        }
    }

    pub(super) fn test(&mut self, a: usize, b: usize, bent: impl FnOnce() -> bool) -> bool {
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
#[expect(clippy::too_many_arguments)]
pub(super) fn subdivide(
    points: &mut Vec<[f64; 2]>,
    start: usize,
    triangles: &[u32],
    max: f64,
    tol: f64,
    safe_r2: f64,
    project: impl Fn([f64; 2]) -> [f64; 2],
    caps: Option<(bool, bool)>,
    crs: &mut Vec<[f64; 2]>,
    boundary: &[[u32; 2]],
) -> (Vec<u32>, bool) {
    let mut mids: HashMap<(u32, u32), u32> = HashMap::default();
    let mut out = Vec::with_capacity(triangles.len());
    let mut todo: Vec<[u32; 3]> = triangles.as_chunks::<3>().0.iter().map(|t| [t[0], t[1], t[2]]).collect();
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
            let ys = t.map(|i| points[start + i as usize][1]);
            let reaches = |d: [f64; 3]| d.iter().any(|&y| y < 0.) || d.iter().filter(|&&y| y == 0.).count() >= 2;
            if !(north && reaches(ys) || south && reaches(ys.map(|y| EXTENT - y))) {
                continue;
            }
        }
        let mut long = |a: u32, b: u32, points: &[[f64; 2]]| {
            // Shared edges have the same length in both directions. Only the
            // adaptive interval can need a cached bend decision. The midpoint
            // itself is shared by mids.entry below for every split.
            let (au, bu) = (a as usize, b as usize);
            let (p, q) = (points[start + au], points[start + bu]);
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
            checked.test(au, bu, || {
                let pa = projected(au, points, crs);
                let pb = projected(bu, points, crs);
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
        let mut mid = |a: u32, b: u32, points: &mut Vec<[f64; 2]>| -> u32 {
            *mids.entry((a.min(b), a.max(b))).or_insert_with(|| {
                let (p, q) = (points[start + a as usize], points[start + b as usize]);
                points.push([(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0]);
                (points.len() - start - 1) as u32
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
    let boundary_intact =
        !boundary.is_empty() && boundary.iter().all(|&[i, j]| !mids.contains_key(&(i.min(j), i.max(j))));
    (out, boundary_intact)
}
