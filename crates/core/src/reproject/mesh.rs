//! The mesh of Mercator positions under an output, and the part of the Mercator picture it reads.

use super::{ExactCell, GRID, Warp};
use crate::tile;

/// Mesh cells per block that `Mesh::fill` tries to interpolate as a whole.
const COARSE: usize = 8;

type Corners = [[f64; 2]; 4];

/// Interpolates between the corners of a cell: top left, top right, bottom left, bottom right.
#[inline]
pub(super) fn bilerp([a, b, c, d]: Corners, fx: f64, fy: f64) -> [f64; 2] {
    std::array::from_fn(|k| (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy)
}

/// Where a pixel's center lies between the nodes around it.
#[inline]
pub(super) fn cell_fraction(pixel: usize) -> f64 {
    ((pixel as f64 + 0.5) / GRID as f64).fract()
}

fn is_finite(p: [f64; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

/// The extent of the corners along an axis.
#[inline]
fn extent(corners: Corners, axis: usize) -> [f64; 2] {
    let v = corners.map(|p| p[axis]);
    [v[0].min(v[1]).min(v[2]).min(v[3]), v[0].max(v[1]).max(v[2]).max(v[3])]
}

#[inline]
fn span(corners: Corners, axis: usize) -> f64 {
    let [min, max] = extent(corners, axis);
    max - min
}

struct Mesh<'a> {
    warp: &'a Warp,
    nodes: Vec<[f64; 2]>,
    computed: Vec<bool>,
}

impl Mesh<'_> {
    fn exact(&mut self, i: usize, j: usize) -> [f64; 2] {
        let k = j * self.warp.cols + i;
        if !self.computed[k] {
            self.nodes[k] = self.warp.node(i, j);
            self.computed[k] = true;
        }
        self.nodes[k]
    }

    /// Fills the nodes `i0..=i1` by `j0..=j1`. Interpolates them from the corners if all five
    /// midpoints agree within the tolerance (squared, world = 1).
    fn fill(&mut self, [i0, i1]: [usize; 2], [j0, j1]: [usize; 2], tolerance: f64) {
        let corners = [self.exact(i0, j0), self.exact(i1, j0), self.exact(i0, j1), self.exact(i1, j1)];
        let (inv_di, inv_dj) = (1.0 / (i1 - i0) as f64, 1.0 / (j1 - j0) as f64);
        let between = |i: usize, j: usize| bilerp(corners, (i - i0) as f64 * inv_di, (j - j0) as f64 * inv_dj);
        let [top, bottom] = extent(corners, 1);
        let (im, jm) = ((i0 + i1) / 2, (j0 + j1) / 2);
        let smooth = i1 - i0 >= 2
            && j1 - j0 >= 2
            && corners.into_iter().all(is_finite)
            && span(corners, 0) <= 0.125
            && !self.warp.crosses_latitude_join(top, bottom)
            && [(im, jm), (im, j0), (im, j1), (i0, jm), (i1, jm)].into_iter().all(|(i, j)| {
                let (exact, approx) = (self.exact(i, j), between(i, j));
                let (dx, dy) = (exact[0] - approx[0], exact[1] - approx[1]);
                is_finite(exact) && dx * dx + dy * dy <= tolerance
            });
        for j in j0..=j1 {
            for i in i0..=i1 {
                let k = j * self.warp.cols + i;
                if !smooth {
                    self.exact(i, j);
                } else if !self.computed[k] {
                    self.nodes[k] = between(i, j);
                    self.computed[k] = true;
                }
            }
        }
    }
}

/// The box of points turned by a bearing, given as its (sin, cos).
struct TurnedBox {
    turn: (f64, f64),
    min: [f64; 2],
    max: [f64; 2],
}

impl TurnedBox {
    fn add(&mut self, [x, y]: [f64; 2]) {
        let (sin, cos) = self.turn;
        let p = [x * cos - y * sin, x * sin + y * cos];
        for k in 0..2 {
            self.min[k] = self.min[k].min(p[k]);
            self.max[k] = self.max[k].max(p[k]);
        }
    }
}

impl Warp {
    /// The Mercator position of a mesh node.
    fn node(&self, i: usize, j: usize) -> [f64; 2] {
        self.merc((i * GRID) as f64, (j * GRID) as f64)
    }

    pub(super) fn corners(&self, i: usize, j: usize) -> Corners {
        let k = j * self.cols + i;
        [self.nodes[k], self.nodes[k + 1], self.nodes[k + self.cols], self.nodes[k + self.cols + 1]]
    }

    /// Whether the pixels of a mesh cell can be interpolated from its corners.
    #[inline]
    pub(super) fn is_linear(&self, corners: Corners) -> bool {
        if !corners.into_iter().all(is_finite) {
            return false;
        }
        if self.globe {
            let [top, bottom] = extent(corners, 1);
            top >= 0.02 && bottom <= 0.98 && span(corners, 0) <= 0.015 && bottom - top <= 0.015
        } else {
            span(corners, 0) <= 0.5 && self.interpolates(corners.map(|p| p[0]), corners.map(|p| p[1]))
        }
    }

    /// The longitude and latitude that longitudes are unwrapped around: at the center or else, e.g.
    /// for a tile on the edge of a world projection, at the node nearest to it in the domain.
    pub(super) fn reference_point(&self, rows: usize) -> Option<[f64; 2]> {
        let (cx, cy) = (self.size[0] as f64 / 2.0, self.size[1] as f64 / 2.0);
        self.lnglat(cx, cy).or_else(|| {
            let mut best: Option<(f64, [f64; 2])> = None;
            for j in 0..rows {
                for i in 0..self.cols {
                    let (x, y) = ((i * GRID) as f64, (j * GRID) as f64);
                    let dist = (x - cx).powi(2) + (y - cy).powi(2);
                    if best.is_none_or(|(b, _)| dist < b)
                        && let Some(ll) = self.lnglat(x, y)
                    {
                        best = Some((dist, ll));
                    }
                }
            }
            best.map(|(_, ll)| ll)
        })
    }

    /// Whether both sides of the antimeridian meet somewhere on the map.
    pub(super) fn meets_itself(&self) -> bool {
        self.central_x.is_some_and(|c| {
            (1..20).map(|i| i as f64 / 20.0).any(|y| {
                let [p, q, r] = [c, c + 1.0, c + 0.1].map(|x| self.world_to_crs([x, y]));
                // `r` tells how large the map is.
                (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-6 * (p[0] - r[0]).hypot(p[1] - r[1])
            })
        })
    }

    /// The Mercator positions of the mesh nodes. Projections other than the globe are mostly smooth,
    /// so blocks of cells are interpolated where that stays within 0.005 device pixels.
    pub(super) fn mesh(&self, rows: usize, px_per_world: f64) -> Vec<[f64; 2]> {
        let cols = self.cols;
        if self.globe || cols <= COARSE || rows <= COARSE {
            let mut nodes = Vec::with_capacity(rows * cols);
            for j in 0..rows {
                nodes.extend((0..cols).map(|i| self.node(i, j)));
            }
            return nodes;
        }
        let tolerance = (0.005 / px_per_world).powi(2);
        let mut mesh = Mesh { warp: self, nodes: vec![[f64::NAN; 2]; cols * rows], computed: vec![false; cols * rows] };
        for j0 in (0..rows - 1).step_by(COARSE) {
            for i0 in (0..cols - 1).step_by(COARSE) {
                mesh.fill([i0, (i0 + COARSE).min(cols - 1)], [j0, (j0 + COARSE).min(rows - 1)], tolerance);
            }
        }
        mesh.nodes
    }

    /// The box of the pixels, which are what is read of the picture, along the axes of the Mercator
    /// view, which has the view's bearing. Also returns whether every pixel is on the map.
    pub(super) fn picture_box(&self, turn: (f64, f64)) -> Option<([f64; 4], bool)> {
        let size = self.size;
        let cells = size.map(|v| v.div_ceil(GRID));
        let center_x = size[0] as f64 / 2.0;
        let ref_x = tile::mercator_x(self.reference_lng);
        let mut all_valid = true;
        let mut bounds = TurnedBox { turn, min: [f64::MAX; 2], max: [f64::MIN; 2] };
        let globe_poles = [90.0, -90.0].map(|lat| {
            let c = self.globe.then(|| self.proj.forward_continuous(self.reference_lng, lat))?;
            c[0].is_finite().then(|| self.crs_to_screen(c))
        });
        let north_up = turn.0 == 0.0 && self.roll == 0.;
        let half_rows = self.globe && self.globeness == 1. && north_up && self.proj.center()[0].abs() <= 360.;
        let near_pole = |[x_lo, x_hi]: [usize; 2], [y_lo, y_hi]: [usize; 2]| {
            let near =
                |p: f64, lo: usize, hi: usize| p >= lo as f64 - GRID as f64 && p <= hi as f64 + 1.0 + GRID as f64;
            globe_poles.into_iter().flatten().any(|[px, py]| near(px, x_lo, x_hi) && near(py, y_lo, y_hi))
        };
        let surrounded = |i: usize, j: usize| {
            let finite = |(i, j): (usize, usize)| is_finite(self.nodes[j * self.cols + i]);
            i > 0
                && i + 1 < cells[0]
                && j > 0
                && j + 1 < cells[1]
                && [(i - 1, j), (i - 1, j + 1), (i + 2, j), (i + 2, j + 1)].into_iter().all(finite)
                && [(i, j - 1), (i + 1, j - 1), (i, j + 2), (i + 1, j + 2)].into_iter().all(finite)
        };
        for j in 0..cells[1] {
            let [y_lo, y_hi] = [j * GRID, ((j + 1) * GRID).min(size[1]) - 1];
            for i in 0..cells[0] {
                let [x_lo, x_hi] = [i * GRID, ((i + 1) * GRID).min(size[0]) - 1];
                let corners = self.corners(i, j);
                if self.is_linear(corners) {
                    // Interpolation attains its rotated extrema at the corner pixels.
                    for y in [y_lo, y_hi] {
                        for x in [x_lo, x_hi] {
                            bounds.add(bilerp(corners, cell_fraction(x), cell_fraction(y)));
                        }
                    }
                    continue;
                }
                // On a globe, the visible disk is convex and the projection is a smooth local
                // diffeomorphism away from poles and the antimeridian: an interior cell surrounded
                // by finite neighbor nodes and away from the poles and antimeridian seam contains
                // neither non-finite pixels nor global extrema of the rotated Mercator axes.
                if self.globe
                    && corners.into_iter().all(is_finite)
                    && surrounded(i, j)
                    && span(corners, 0) <= 0.5
                    && corners.iter().all(|p| (p[0] - ref_x).abs() < 0.45)
                    && !near_pole([x_lo, x_hi], [y_lo, y_hi])
                {
                    continue;
                }
                if !corners.iter().any(|p| p[0].is_finite()) && !self.cell_touches_globe(i, j) {
                    all_valid = false;
                    continue;
                }
                // This cell either failed the interpolation test or has a NaN
                // corner. Every pixel in it takes world_row's exact path.
                let cell = self.exact.cell(j * self.cols + i, self.nodes.len());
                let sample = |x, y| ExactCell::sample(cell, x, y, || self.merc(x as f64 + 0.5, y as f64 + 0.5));
                // On a north-up globe, inverse_vp's s increases with |a| at fixed b.
                // sin(latitude) is affine in s. Longitude relative to the center is
                // atan2(a, (P/s - 1) cos(phi0) - b sin(phi0)). Its second argument
                // decreases with |a| and stays positive inside a quarter turn.
                // Thus both coordinates are monotone on this half-row. Leave room
                // for rounding at the bounds and the quarter turn. The limb mask
                // may still hide pixels, so only skip once all_valid is settled.
                let monotone = half_rows && !all_valid && (x_lo as f64 >= center_x || (x_hi as f64) < center_x);
                for y in y_lo..=y_hi {
                    let ([x0, y0], [x1, y1]) = (bounds.min, bounds.max);
                    let inside = |[x, y]: [f64; 2]| {
                        (x - ref_x).abs() < 0.24 && x0 + 1e-8 < x && x < x1 - 1e-8 && y0 + 1e-8 < y && y < y1 - 1e-8
                    };
                    if monotone && inside(sample(x_lo, y)) && inside(sample(x_hi, y)) {
                        continue;
                    }
                    for x in x_lo..=x_hi {
                        let p = sample(x, y);
                        if p[0].is_finite() {
                            bounds.add(p);
                        } else {
                            all_valid = false;
                        }
                    }
                }
            }
        }
        let ([x0, y0], [x1, y1]) = (bounds.min, bounds.max);
        (x0 <= x1 && y0 <= y1).then_some(([x0, y0, x1, y1], all_valid))
    }
}
