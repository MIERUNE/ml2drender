//! The grid of elevations for a style's `terrain`, from the tiles of its `raster-dem` source.
use super::camera::{Camera, HeightField};
use crate::{
    ActiveProjection, Error, Renderer, View,
    expression::{Value, style::Terrain},
    query::Plane,
    render::{self, dem::DemTile},
    reproject::Warp,
    source::{Source, SourceKind},
    tile::{Reach, RenderTile, Transform},
};
use std::{rc::Rc, sync::Arc};

/// Cells of the grid across a tile of 512 pixels at a whole zoom, so that each is 6 to 12 CSS pixels wide.
const CELLS: f64 = 64.;
/// The grid begins and ends at a multiple of so many cells. Until the view leaves it, a camera sends nothing.
const STEP: f64 = 32.;
/// The same on a globe, whose distance can have larger cells.
const ROUND_STEP: f64 = 64.;
/// The cells beyond the view that a new grid has at least, so that a camera at its edge does not swap two grids.
const PAD: f64 = 8.;
/// The most cells on each side.
const MOST: f64 = 512.;
/// How many cells of the near grid one of the far grid replaces on each side, at least and at most. The edges of the
/// near grid stay between blocks of the far one.
const COARSER: [f64; 2] = [2., 4.];
/// The most on a globe.
const ROUND_COARSER: f64 = 8.;
/// By how much the ground may rise above the center or sink below it, as a part of the camera's height, for a view to
/// show all of it.
const RELIEF: f64 = 0.5;
/// How many pixels the picture of a globe or of an explicit CRS has at most outside the view, which are 16 MiB.
const LARGEST_EDGE: f64 = (4 << 20) as f64;

/// A grid and what it was made of.
pub(crate) struct Surface {
    source: String,
    pub(super) host: Option<Arc<HeightField>>,
    /// Whether it is that of a globe.
    round: bool,
    lattice: Lattice,
    /// That of the distance, if a tilted camera shows it.
    beyond: Option<Lattice>,
    exaggeration: f64,
    /// Also those that the view has left, as long as the grid stays.
    tiles: Vec<(RenderTile, Rc<DemTile>)>,
    pub(super) grid: Arc<HeightField>,
    /// Its cells and those that it leaves to the near grid.
    pub(super) far: Option<(Arc<HeightField>, [usize; 4])>,
}

/// Points at multiples of `1 / count` of the world.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lattice {
    count: f64,
    start: [f64; 2],
    end: [f64; 2],
}

impl Lattice {
    /// Around the part of the map that the view shows without a pitch. `held` stays while it covers that.
    fn around(t: &Transform, held: Option<Self>) -> Option<Self> {
        Self::over(&in_world(t, &view_corners(t)), CELLS * 2f64.powi(t.zoom.round() as i32), 0., STEP, held)
    }

    /// Around the center of a globe, and around all that its view shows, unless that is the same. `flat` is the flat
    /// map with the same center and scale, and `shown` the one whose tiles the globe needs. `None` if a grid would
    /// need too many cells, such as close to a pole.
    fn on_globe(flat: &Transform, shown: &Transform, held: [Option<Self>; 2]) -> Option<(Self, Option<Self>)> {
        let middle = flat.center[0] / flat.world_size;
        // A globe has one world.
        let once = |points: Vec<[f64; 2]>| -> Vec<_> {
            points.into_iter().map(|[x, y]| [x.clamp(middle - 0.5, middle + 0.5), y]).collect()
        };
        let mut points = once(in_world(flat, &view_corners(flat)));
        let near = Self::over(&points, CELLS * 2f64.powi(flat.zoom.round() as i32), 0., ROUND_STEP, held[0])?;
        points.extend(once(in_world(shown, &view_corners(shown))));
        let far = near.wider(&points, ROUND_COARSER, ROUND_STEP, held[1]);
        let covers = |lattice: &Self| {
            points.iter().all(|p| {
                let inside = |i: usize| {
                    let at = if i == 1 { p[1].clamp(0., 1.) } else { p[0] } * lattice.count;
                    lattice.start[i] - 1e-6 <= at && at <= lattice.end[i] + 1e-6
                };
                inside(0) && inside(1)
            })
        };
        (far.is_some() || covers(&near)).then_some((near, far))
    }

    /// Around all that a tilted camera shows, unless `near` covers it.
    fn beyond(t: &Transform, near: Self, held: Option<Self>) -> Option<Self> {
        let mut corners = view_corners(t);
        corners.extend(&t.reach.as_ref()?.corners);
        near.wider(&in_world(t, &corners), COARSER[1], STEP, held)
    }

    /// Larger cells around points that this does not cover.
    fn wider(self, points: &[[f64; 2]], coarser: f64, step: f64, held: Option<Self>) -> Option<Self> {
        let count = self.count / COARSER[0];
        let held = held.filter(|held| (count / held.count).fract() == 0. && held.count <= count);
        let least = self.count / coarser;
        let far = Self::over(points, count, least, step, held.filter(|held| held.count >= least))?;
        let unit = |lattice: &Self| [lattice.start, lattice.end].map(|p| p.map(|v| v / lattice.count));
        let ([a, b], [c, d]) = (unit(&self), unit(&far));
        (0..2).any(|i| c[i] < a[i] || d[i] > b[i]).then_some(far)
    }

    /// Around points, with `count` cells across the world, or fewer if they are too many.
    fn over(corners: &[[f64; 2]], mut count: f64, least: f64, step: f64, held: Option<Self>) -> Option<Self> {
        let range = |i: usize| {
            corners.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p[i]), hi.max(p[i])))
        };
        let ranges = [range(0), range(1)];
        // The map goes on in the east and west, but not in the north and south.
        let start_of = |i: usize, count: f64| (ranges[i].0 * count).max(if i == 1 { 0. } else { f64::NEG_INFINITY });
        let end_of = |i: usize, count: f64| (ranges[i].1 * count).min(if i == 1 { count } else { f64::INFINITY });
        while count >= least.max(1.) {
            let start = [0, 1].map(|i| ((start_of(i, count) - PAD) / step).floor() * step);
            let end = [0, 1].map(|i| ((end_of(i, count) + PAD) / step).ceil() * step);
            let (start, end) = ([start[0], start[1].max(0.)], [end[0], end[1].min(count)]);
            let size = [end[0] - start[0], end[1] - start[1]];
            if size.iter().any(|n| n.is_nan() || *n < 1.) {
                return None;
            }
            let covers = |held: &Self| {
                held.count == count
                    && (0..2).all(|i| held.start[i] <= start_of(i, count) && held.end[i] >= end_of(i, count))
            };
            if size.iter().all(|n| *n <= MOST) {
                if let Some(held) = held.filter(covers) {
                    return Some(held);
                }
                return Some(Self { count, start, end });
            }
            count /= 2.;
        }
        None
    }

    /// The grid of these samples.
    fn grid(&self, samples: Vec<f32>) -> HeightField {
        let step = 1. / self.count;
        HeightField::on([self.start.map(|v| v * step), [step; 2]], self.size(), samples)
    }

    /// Put the edge of the samples on `far`, so that no gap is between them, and return the cells of `far` inside.
    fn join(&self, samples: &mut [f32], far: &Self, ground: &HeightField) -> [usize; 4] {
        let [columns, rows] = self.size();
        for i in
            (0..columns).flat_map(|x| [[x, 0], [x, rows - 1]]).chain((0..rows).flat_map(|y| [[0, y], [columns - 1, y]]))
        {
            let at = [0, 1].map(|k| (self.start[k] + i[k] as f64) / self.count);
            if ground.covers(at) {
                samples[i[1] * columns + i[0]] = ground.sample(at) as f32;
            }
        }
        let size = far.size();
        let cell = |edge: [f64; 2], k: usize| {
            (edge[k] * far.count / self.count - far.start[k]).clamp(0., (size[k] - 1) as f64) as usize
        };
        [cell(self.start, 0), cell(self.start, 1), cell(self.end, 0), cell(self.end, 1)]
    }

    fn size(&self) -> [usize; 2] {
        [0, 1].map(|i| (self.end[i] - self.start[i]) as usize + 1)
    }

    /// The elevation at each point in meters. Where there is no tile, it is that of the nearest point in the row, or
    /// else of the nearest row, so that the ground has no cliff there. `None` if there is no tile at all.
    fn sample(&self, tiles: &[(RenderTile, Rc<DemTile>)]) -> Option<Vec<f32>> {
        let [columns, rows] = self.size();
        let mut out = vec![f32::NAN; columns * rows];
        // Finer tiles come last and win.
        for (tile, dem) in tiles {
            let across = 2f64.powi(tile.canonical.z.into());
            let scale = across / self.count;
            let corner = [f64::from(tile.canonical.x) + f64::from(tile.wrap) * across, f64::from(tile.canonical.y)];
            let dem = dem.elevations();
            let dim = dem.dim() as f64;
            let range = |i: usize, points: usize| {
                let at = |edge: f64| (corner[i] + edge) / scale - self.start[i];
                let first = at(0.).ceil().max(0.) as usize;
                first..(at(1.).floor() + 1.).clamp(0., points as f64) as usize
            };
            for y in range(1, rows) {
                let v = ((self.start[1] + y as f64) * scale - corner[1]) * dim;
                for x in range(0, columns) {
                    let u = ((self.start[0] + x as f64) * scale - corner[0]) * dim;
                    out[y * columns + x] = dem.elevation_at(u, v) as f32;
                }
            }
        }
        for row in out.chunks_exact_mut(columns) {
            for x in 1..columns {
                if row[x].is_nan() {
                    row[x] = row[x - 1];
                }
            }
            for x in (1..columns).rev() {
                if row[x - 1].is_nan() {
                    row[x - 1] = row[x];
                }
            }
        }
        let known = (0..rows).find(|y| !out[y * columns].is_nan())?;
        for y in (0..known).rev() {
            out.copy_within((y + 1) * columns..(y + 2) * columns, y * columns);
        }
        for y in known + 1..rows {
            if out[y * columns].is_nan() {
                out.copy_within((y - 1) * columns..y * columns, y * columns);
            }
        }
        Some(out)
    }
}

/// Points of the picture of the ground as parts of the world.
fn in_world(t: &Transform, points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    points.iter().map(|&p| t.screen_to_world(p).map(|v| v / t.world_size)).collect()
}

/// By which part of the camera's height the ground rises above the center or sinks below it, in steps, so that a small
/// move seldom changes the tiles.
fn relief_step(part: f64) -> f64 {
    let steps = [0., 1. / 32., 1. / 16., 1. / 8., 1. / 4., RELIEF];
    steps.into_iter().find(|&step| part <= step + 1e-9).unwrap_or(RELIEF)
}

/// The same for the lowest and the highest place of grids.
fn relief_steps(camera: &Camera, near: Option<&Arc<HeightField>>, far: Option<&Far>) -> [f64; 2] {
    let part = |h: f64| camera.elevation(h) / camera.altitude();
    let ranges = near.into_iter().chain(far.map(|(grid, _)| grid)).map(|grid| grid.range);
    let [low, high] = ranges.fold([0_f64; 2], |[low, high], [lo, hi]| [low.min(part(lo)), high.max(part(hi))]);
    [relief_step(-low), relief_step(high)]
}

/// How far points of the ground, before its tilt, are outside a view on the left, at the top, on the right and at the
/// bottom.
fn rough_more(plane: &Plane, [w, h]: [f64; 2], points: impl Iterator<Item = [f64; 2]>) -> [f64; 4] {
    let mut more = [0_f64; 4];
    for p in points {
        let [x, y] = plane.project(p);
        for (most, over) in more.iter_mut().zip([-x, -y, x - w, y - h]) {
            // The corners of level ground are those of the view.
            *most = most.max((over - 1e-3).ceil());
        }
    }
    more
}

/// How far points of a picture are outside the view.
pub(super) struct Beyond {
    half: [f64; 2],
    focal: f64,
    /// Both from the middle of the view, in focal lengths.
    low: [f64; 2],
    high: [f64; 2],
}

impl Beyond {
    /// More pixels come in steps, so that they seldom change with the camera.
    const STEP: f64 = 8.;

    pub(super) fn new(half: [f64; 2], focal: f64) -> Self {
        Self { half, focal, low: half.map(|n| -n / focal), high: half.map(|n| n / focal) }
    }

    /// A triangle of the ground: where its corners are for the camera, which are the pixels from the middle of the view
    /// to the right and down and the distance, and the same for the point of the picture that they show.
    pub(super) fn add(&mut self, tri: [[f64; 6]; 3]) {
        // How far inside each side of the view something is. These are linear, also behind the camera.
        let [x, y] = self.half.map(|n| n / self.focal);
        let sides = [
            |p: &[f64; 6], [x, _]: [f64; 2]| p[2] * x + p[0],
            |p: &[f64; 6], [_, y]: [f64; 2]| p[2] * y + p[1],
            |p: &[f64; 6], [x, _]: [f64; 2]| p[2] * x - p[0],
            |p: &[f64; 6], [_, y]: [f64; 2]| p[2] * y - p[1],
        ];
        // Most triangles are outside the view or show what the picture has already.
        let known = |[_, _, _, a, b, q]: &[f64; 6]| {
            *q > 0.
                && *a >= self.low[0] * q
                && *a <= self.high[0] * q
                && *b >= self.low[1] * q
                && *b <= self.high[1] * q
        };
        if sides.iter().any(|inside| tri.iter().all(|p| inside(p, [x, y]) < 0.)) || tri.iter().all(known) {
            return;
        }
        // Up to seven corners are left within the four sides.
        let (mut shape, mut count) = ([[0.; 6]; 8], 3);
        shape[..3].copy_from_slice(&tri);
        for inside in sides {
            if shape[..count].iter().all(|p| inside(p, [x, y]) >= 0.) {
                continue;
            }
            let (before, corners) = (shape, count);
            count = 0;
            for k in 0..corners {
                let (a, b) = (before[(k + corners - 1) % corners], before[k]);
                let (from, to) = (inside(&a, [x, y]), inside(&b, [x, y]));
                if (from >= 0.) != (to >= 0.) {
                    let t = from / (from - to);
                    shape[count] = std::array::from_fn(|n| a[n] + (b[n] - a[n]) * t);
                    count += 1;
                }
                if to >= 0. {
                    shape[count] = b;
                    count += 1;
                }
            }
        }
        for [_, _, _, a, b, q] in &shape[..count] {
            if *q > 0. {
                let [x, y] = [a / q, b / q];
                self.low = [self.low[0].min(x), self.low[1].min(y)];
                self.high = [self.high[0].max(x), self.high[1].max(y)];
            }
        }
    }

    /// On the left, at the top, on the right and at the bottom.
    pub(super) fn more(&self) -> [f64; 4] {
        let ([left, top], [right, bottom], [x, y]) = (self.low, self.high, self.half);
        // Level ground ends where the view does.
        [-left * self.focal - x, -top * self.focal - y, right * self.focal - x, bottom * self.focal - y]
            .map(|over| ((over - 0.05) / Self::STEP).ceil().max(0.) * Self::STEP)
    }
}

type Far = (Arc<HeightField>, [usize; 4]);

/// What `Renderer::fitted` was last computed for, since one frame asks for the same several times.
pub(super) struct Extent {
    camera: ExtentCamera,
    near: Arc<HeightField>,
    far: Option<Far>,
    more: [f64; 4],
}

#[derive(PartialEq)]
enum ExtentCamera {
    Flat(Box<Transform>, f64),
    /// `Warp::screen_key` of the view, and the pitch. The Mercator view behind it does not matter.
    Projected(u64, f64),
    Globe(super::bent::Eye),
}

/// The pixels of a picture outside the view.
fn edge(more: [f64; 4], [w, h]: [f64; 2]) -> f64 {
    (w + more[0] + more[2]) * (h + more[1] + more[3]) - w * h
}

/// Rather leave some ground without its map than have no picture at all.
fn within_limit(mut more: [f64; 4], size: [f64; 2]) -> [f64; 4] {
    while edge(more, size) > LARGEST_EDGE {
        more = more.map(|n| (n * 0.9).floor());
    }
    more
}

/// The corners of the view from above in the picture of the ground.
fn view_corners(t: &Transform) -> Vec<[f64; 2]> {
    let ([x, y], [w, h]) = (t.ground_margin(), t.pixel_size().map(|n| n as f64));
    vec![[x, y], [w - x, y], [w - x, h - y], [x, h - y]]
}

/// The corners of the smallest convex shape around points, clockwise if y points down.
fn hull(mut points: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    points.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    let side = |points: &mut dyn Iterator<Item = &[f64; 2]>| {
        let mut out: Vec<[f64; 2]> = Vec::new();
        for &p in points {
            while let [.., a, b] = out[..]
                && (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]) <= 1e-6
            {
                out.pop();
            }
            out.push(p);
        }
        out.pop();
        out
    };
    let mut out = side(&mut points.iter());
    out.extend(side(&mut points.iter().rev()));
    out
}

/// The flat map from above, with all that a tilted camera shows of it. Its size comes in steps, so that it does not
/// change with every pitch.
pub(crate) fn from_above(flat: &Transform, pitch: f64) -> Transform {
    const STEP: f64 = 64.;
    let camera = Camera::new(flat, pitch, None, false);
    let corners = hull(camera.shown(0.).to_vec());
    let half = flat.pixel_size().map(|size| size as f64 / 2.);
    let margin = [0, 1].map(|i| {
        let most = corners.iter().fold(0_f64, |most, p| most.max(p[i].abs() - half[i]));
        (most / STEP).ceil() * STEP
    });
    let corners = corners.iter().map(|p| [0, 1].map(|i| p[i] + half[i] + margin[i])).collect();
    let mut above = flat.clone();
    above.set_reach(Some(Reach { margin, corners }));
    above
}

/// The picture of a tilted flat map that the CPU lays on the ground.
#[derive(Clone, PartialEq)]
pub(crate) struct Draped {
    /// The view from above, with all that the camera shows of the ground.
    pub(super) flat: Transform,
    /// By how many output pixels the picture is larger than the view on the left, at the top, on the right and at the
    /// bottom. Ground above or below the center shows what would be outside the view if it were level.
    pub(super) more: [f64; 4],
}

impl Draped {
    /// Those of the ground that shows, in the world.
    pub(crate) fn corners(&self) -> Vec<[f64; 2]> {
        let t = &self.flat;
        let all = || view_corners(t);
        t.reach.as_ref().map_or_else(all, |r| r.corners.clone()).iter().map(|&p| t.screen_to_world(p)).collect()
    }
}

impl Renderer {
    /// Note the picture that the CPU lays on the ground for a view, and return its `more`.
    pub(crate) fn drape_picture(&mut self, view: &View, globeness: f64) -> [f64; 4] {
        self.gpu.larger = self.globe_more(view, globeness);
        self.gpu.projected_view = None;
        self.gpu.draped = (self.gpu.drapes && globeness == 0.).then(|| self.picture_of(view));
        self.gpu.draped.as_ref().map_or(self.gpu.larger, |draped| draped.more)
    }

    /// The same as `Draped::more` for the picture of a globe.
    fn globe_more(&self, view: &View, globeness: f64) -> [f64; 4] {
        if !self.gpu.drapes || globeness == 0. {
            return [0.; 4];
        }
        let pitch: [f64; 2] = self.pitch.to_radians().sin_cos().into();
        let eye = super::bent::Eye::tilted(view, globeness, pitch);
        let (focus, relief) = self.relief_of(view, &eye);
        let size = [view.width, view.height].map(|n| (f64::from(n) * view.pixel_ratio).round());
        let rough = eye.more([focus - relief[0] * eye.altitude(), focus + relief[1] * eye.altitude()], focus);
        let mut more = self.fitted(rough, relief, size, ExtentCamera::Globe(eye.clone()), |near, far| {
            super::bent::Bent::with_picture(eye, near, far, Some([0.; 4])).expect("tilted picture").more()
        });
        if self.pitch == 0. {
            // The sky of a camera that looks straight down is symmetric.
            let [x, y] = [0, 1].map(|i| more[i].max(more[i + 2]));
            more = [x, y, x, y];
        }
        within_limit(more, size)
    }

    /// Whether the picture of a globe or of an explicit CRS is larger than the view without a reason.
    pub(crate) fn has_old_picture(&self) -> bool {
        self.gpu.larger != [0.; 4] && !(self.gpu.drapes && self.lifts_ground())
    }

    /// Show no more than the view again, unless the picture is for the ground.
    pub(crate) fn forget_larger_picture(&mut self) {
        if self.gpu.larger == [0.; 4] || self.gpu.ground_pitch.is_some() {
            return;
        }
        self.gpu.drapes = false;
        if let Some(ActiveProjection::Projected(view, _)) = self.projection.active() {
            self.set_projected_view(&view.clone()).expect("previously validated projected view");
        } else {
            self.refresh_style_projection();
        }
    }

    /// Make the picture of a view in an explicit CRS as large as the CPU needs it for the ground.
    pub(crate) fn drape_projected(
        &mut self,
        next: ActiveProjection,
        mercator: Option<View>,
        pitch: f64,
    ) -> Result<(ActiveProjection, Option<View>), Error> {
        (self.gpu.larger, self.gpu.projected_view) = ([0.; 4], None);
        let (ActiveProjection::Projected(view, warp), true) = (&next, self.gpu.drapes) else {
            return Ok((next, mercator));
        };
        let more = self.projected_more(warp, pitch);
        if more == [0.; 4] {
            return Ok((next, mercator));
        }
        let (picture, mercator) = Warp::for_camera(view, Some(warp), pitch, more)?;
        (self.gpu.larger, self.gpu.projected_view) = (more, Some(Rc::clone(warp)));
        Ok((ActiveProjection::Projected(view.clone(), Rc::new(picture)), mercator))
    }

    /// The same as `Draped::more` for the picture of an explicit CRS. `warp` is that of the view.
    fn projected_more(&self, warp: &Rc<Warp>, pitch: f64) -> [f64; 4] {
        let t = self.transform.reprojected(Rc::clone(warp));
        let grid = self.gpu.ground().0.filter(|_| self.lifts_ground());
        let camera = Camera::new(&t, pitch, grid.map(|grid| &**grid), false);
        if grid.is_none() || camera.meter() == 0. || warp.margin != 0 {
            return [0.; 4];
        }
        let plane = Plane::new(warp.size, pitch.to_radians().sin_cos().into(), 0.);
        let relief = relief_steps(&camera, grid, None);
        let corners = [-relief[0], relief[1]].into_iter().flat_map(|z| camera.shown(z * camera.altitude()));
        let size = warp.size.map(|n| n as f64);
        let corners = corners.map(|p| [0, 1].map(|i| p[i] + size[i] / 2.));
        let rough = rough_more(&plane, size, corners);
        let key = ExtentCamera::Projected(warp.screen_key(), pitch);
        within_limit(self.fitted(rough, relief, size, key, |_, _| camera.more()), size)
    }

    /// How much larger than the view, whose size this has, the picture is. `rough` is enough if the ground has the
    /// heights of `relief` anywhere in the view. Mountains can be higher, and then this may also be far too large, so
    /// `compute` finds what the ground really shows. That takes much longer.
    fn fitted(
        &self,
        rough: [f64; 4],
        relief: [f64; 2],
        size: [f64; 2],
        camera: ExtentCamera,
        compute: impl FnOnce(&Arc<HeightField>, Option<&Far>) -> [f64; 4],
    ) -> [f64; 4] {
        let (Some(near), far) = self.gpu.ground() else { return rough };
        if !self.lifts_ground() || (!relief.contains(&RELIEF) && edge(rough, size) <= LARGEST_EDGE) {
            return rough;
        }
        let same_far = |held: &Option<Far>| match (held, far) {
            (Some((a, skip)), Some((b, other))) => Arc::ptr_eq(a, b) && skip == other,
            (a, b) => a.is_none() && b.is_none(),
        };
        let mut last = self.gpu.extent.borrow_mut();
        if let Some(held) = &*last
            && Arc::ptr_eq(&held.near, near)
            && same_far(&held.far)
            && held.camera == camera
        {
            return held.more;
        }
        let more = compute(near, far);
        *last = Some(Extent { camera, near: Arc::clone(near), far: far.cloned(), more });
        more
    }

    fn picture_of(&self, view: &View) -> Draped {
        let [w, h] = [view.width, view.height].map(f64::from);
        let mut flat = Transform::new(view.center, view.zoom, view.bearing, w, h, view.pixel_ratio);
        flat.set_reach(self.reach_of(&flat));
        let [w, h] = flat.viewport_size.map(|css| (css * flat.pixel_ratio).round());
        let plane = Plane::new([w as usize, h as usize], self.pitch.to_radians().sin_cos().into(), 0.);
        let margin = flat.ground_margin();
        let corners = flat.reach.iter().flat_map(|reach| &reach.corners);
        let rough = rough_more(&plane, [w, h], corners.map(|[x, y]| [x - margin[0], y - margin[1]]));
        let (near, far) = self.gpu.ground();
        let relief = relief_steps(&Camera::new(&flat, self.pitch, near.map(|grid| &**grid), false), near, far);
        let key = ExtentCamera::Flat(Box::new(flat.clone()), self.pitch);
        let more = self.fitted(rough, relief, [w, h], key, |near, far| {
            let far = far.map(|(grid, skip)| (&**grid, *skip));
            Camera::new(&flat, self.pitch, Some(near), false).with_far(far).more()
        });
        // Mountains right in front of the camera would need a picture without bounds.
        let more = if edge(more, [w, h]) > edge(rough, [w, h]) { within_limit(more, [w, h]) } else { more };
        Draped { flat, more }
    }

    /// What a tilted camera shows of the ground, unless that is within the view from above. The heights are those of
    /// the last grid.
    pub(crate) fn ground_reach(&self) -> Option<Reach> {
        let t = &self.transform;
        let flat = self.gpu_view && !self.projection.is_active() && !self.tiled() && !t.identity;
        if !flat || self.view.margin != 0 || !self.lifts_ground() {
            return None;
        }
        self.reach_of(t)
    }

    fn reach_of(&self, t: &Transform) -> Option<Reach> {
        let (near, far) = self.gpu.ground();
        let far = far.map(|(grid, skip)| (&**grid, *skip));
        let camera = Camera::new(t, self.pitch, near.map(|grid| &**grid), false).with_far(far);
        let [down, up] = relief_steps(&camera, near, self.gpu.ground().1);
        let points = [up, -down].into_iter().flat_map(|z| camera.shown(z * camera.altitude()));
        let mut corners = hull(points.collect());
        let half = [0, 1].map(|i| t.pixel_size()[i] as f64 / 2. - t.ground_margin()[i]);
        let margin = [0, 1].map(|i| corners.iter().fold(0_f64, |most, p| most.max(p[i].abs() - half[i])).ceil());
        if margin == [0.; 2] {
            return None;
        }
        corners.iter_mut().for_each(|p| *p = [p[0] + half[0] + margin[0], p[1] + half[1] + margin[1]]);
        Some(Reach { margin, corners })
    }

    /// Once all resources are there, let the view cover the ground at its heights. This can bring new needs, so call
    /// it before asking for them.
    pub fn settle_gpu_ground(&mut self) {
        for _ in 0..4 {
            if !self.lifts_ground() || !self.frame_needs().is_empty() {
                return;
            }
            let held = self.gpu.surface.take();
            self.gpu.surface = self.terrain_surface(held, self.gpu.host_grid.as_ref());
            if let Some((view, warp)) = self.globe() {
                let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
                let clamped = View { zoom, ..*view };
                if self.globe_relief(&clamped, warp).1 == self.gpu.globe_relief
                    && self.globe_more(&clamped, warp.globeness()) == self.gpu.larger
                {
                    return;
                }
                self.refresh_style_projection();
                continue;
            }
            if let Some(ActiveProjection::Globe { view, .. }) = self.projection.active() {
                let Some(draped) = &self.gpu.draped else { return };
                let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
                // The view of the picture has the center that the projection was made with.
                let [x, y] = draped.flat.center.map(|v| v / draped.flat.world_size);
                let center = [x * 360. - 180., crate::tile::mercator_lat(y)];
                if self.picture_of(&View { zoom, center, ..*view }) == *draped {
                    return;
                }
                self.refresh_style_projection();
                continue;
            }
            if let Some(ActiveProjection::Projected(view, warp)) = self.projection.active() {
                let warp = self.gpu.projected_view.as_ref().unwrap_or(warp);
                let pitch = self.projected_pitch(view);
                if !self.gpu.drapes || self.projected_more(warp, pitch) == self.gpu.larger {
                    return;
                }
                // This asked for the same view before, so it is valid.
                self.show_projected(&view.clone(), pitch).expect("previously validated projected view");
                continue;
            }
            let reach = self.ground_reach();
            if reach == self.transform.reach {
                return;
            }
            self.rebuild_transform();
        }
    }

    pub(crate) fn forget_reach(&mut self) {
        if self.transform.reach.is_some() {
            self.transform.set_reach(None);
            self.invalidate_frame();
        }
    }

    /// The source of the style's `terrain`, if the view of a GPU can show it.
    pub(crate) fn terrain_source(&self) -> Option<(&str, &Source)> {
        let flat = !matches!(self.projection.active(), Some(ActiveProjection::Globe { .. }))
            && !self.tiled()
            && !self.transform.identity;
        self.elevations().filter(|_| {
            self.gpu_view
                && self.gpu.host_grid.is_none()
                && (flat || self.gpu.draped.is_some() || self.globe().is_some())
        })
    }

    /// The view and the camera of a globe, or of a transition.
    fn globe(&self) -> Option<(&View, &Rc<Warp>)> {
        match self.projection.active() {
            Some(ActiveProjection::Globe { view, warp }) if warp.globeness() > 0. => Some((view, warp)),
            _ => None,
        }
    }

    /// The height in meters at which the camera of a globe looks, and how far the ground sinks below that and rises
    /// above it, as parts of the camera's height. The heights are those of the last grid.
    pub(crate) fn globe_relief(&self, view: &View, warp: &Warp) -> (f64, [f64; 2]) {
        if warp.globeness() == 0. {
            return (0., [0.; 2]);
        }
        self.relief_of(view, &super::bent::Eye::new(view, warp))
    }

    fn relief_of(&self, view: &View, eye: &super::bent::Eye) -> (f64, [f64; 2]) {
        let (grid, far) = self.gpu.ground();
        let Some(grid) = grid.filter(|_| self.gpu_view && self.lifts_ground()) else {
            return (0., [0.; 2]);
        };
        let lat = view.center[1].clamp(-crate::tile::MAX_LAT, crate::tile::MAX_LAT);
        let focus = grid.sample([crate::tile::mercator_x(view.center[0]), crate::tile::mercator_y(lat)]);
        let altitude = eye.altitude();
        let ranges = std::iter::once(grid.range).chain(far.map(|(grid, _)| grid.range));
        let [down, up] =
            ranges.fold([0_f64; 2], |[down, up], [low, high]| [down.max(focus - low), up.max(high - focus)]);
        (focus, [relief_step(down / altitude), relief_step(up / altitude)])
    }

    /// The Mercator view with the tiles of a globe, which is `level` for ground without heights. This notes the relief
    /// that it is for.
    pub(crate) fn over_relief(&mut self, view: &View, warp: &Warp, level: Option<View>) -> Option<View> {
        let (focus, relief) = self.globe_relief(view, warp);
        self.gpu.globe_relief = relief;
        let mut level = level?;
        if warp.globeness() > 0. {
            // The center of the tiles is between -180 and 180 degrees. That of the view need not be.
            level.center[0] += ((view.center[0] - level.center[0]) / 360.).round() * 360.;
        }
        if relief == [0.; 2] {
            return Some(level);
        }
        let eye = super::bent::Eye::new(view, warp);
        let shown = eye.shown([focus - relief[0] * eye.altitude(), focus + relief[1] * eye.altitude()], focus);
        // In pixels from the middle of the view, along its axes.
        let world = 512. * 2f64.powf(level.zoom);
        let (sin, cos) = level.bearing.to_radians().sin_cos();
        let middle = [crate::tile::mercator_x(level.center[0]), crate::tile::mercator_y(level.center[1])];
        let half = [level.width, level.height].map(|n| f64::from(n) / 2.);
        let (mut low, mut high) = (half.map(|v| -v), half);
        for m in shown {
            let [x, y] = [m[0] - middle[0], m[1].clamp(0., 1.) - middle[1]].map(|v| v * world);
            let p = [x * cos + y * sin, y * cos - x * sin];
            (low, high) = ([0, 1].map(|i| low[i].min(p[i])), [0, 1].map(|i| high[i].max(p[i])));
        }
        let [x, y] = [0, 1].map(|i| (low[i] + high[i]) / 2. / world);
        let center = [middle[0] + x * cos - y * sin, middle[1] + x * sin + y * cos];
        let [width, height] = [0, 1].map(|i| (high[i] - low[i]).ceil() as u32);
        let center = [center[0] * 360. - 180., crate::tile::mercator_lat(center[1])];
        Some(View { center, width, height, ..level })
    }

    /// Whether the ground of a flat map is not level.
    pub(crate) fn lifts_ground(&self) -> bool {
        self.gpu.host_grid.is_some() || self.elevations().is_some()
    }

    fn elevations(&self) -> Option<(&str, &Source)> {
        let source = self.terrain_value(Terrain::Source).filter(|_| self.exaggeration() > 0.)?;
        let (name, source) = self.sources.get_key_value(source.as_str()?)?;
        (source.kind == SourceKind::RasterDem).then_some((name.as_str(), source))
    }

    fn terrain_value(&self, key: Terrain) -> Option<Value> {
        self.style.terrain.as_ref()?.evaluate(key, &self.ctx().eval_environment(self.transform.zoom))
    }

    fn exaggeration(&self) -> f64 {
        self.terrain_value(Terrain::Exaggeration).as_ref().map_or(1., render::num).max(0.)
    }

    /// The ground of the style's `terrain` for this view. `held` is that of the last frame, which often still fits.
    pub(super) fn terrain_surface(&self, held: Option<Surface>, host: Option<&Arc<HeightField>>) -> Option<Surface> {
        // A host grid can have just four corners. On a globe it must follow the
        // same bounded lattice as a DEM, otherwise the chords cut through the sphere.
        let round = self.globe();
        let source = if host.is_some() {
            round?;
            None
        } else {
            Some(self.terrain_source()?)
        };
        let name = source.map_or("", |(name, _)| name);
        let held = held.filter(|s| {
            s.source == name && s.round == round.is_some() && s.host.as_ref().map(Arc::as_ptr) == host.map(Arc::as_ptr)
        });
        let exaggeration = if host.is_some() { 1. } else { self.exaggeration() };
        if !exaggeration.is_finite() {
            return None;
        }
        let old = [held.as_ref().map(|held| held.lattice), held.as_ref().and_then(|held| held.beyond)];
        let (lattice, beyond) = if let Some((view, _)) = round {
            let zoom = view.zoom.clamp(crate::tile::MIN_ZOOM, self.max_zoom);
            let [w, h] = [view.width, view.height].map(f64::from);
            let flat = Transform::unconstrained(view.center, zoom, view.bearing, w, h, view.pixel_ratio);
            Lattice::on_globe(&flat, &self.transform, old)?
        } else {
            let t = self.gpu.draped.as_ref().map_or(&self.transform, |draped| &draped.flat);
            let lattice = Lattice::around(t, old[0])?;
            (lattice, Lattice::beyond(t, lattice, old[1]))
        };
        let mut tiles: Vec<_> = if let Some((_, source)) = source {
            let resolved = self.resolve(source).0;
            self.backfilled_dems(source, &resolved, false)
                .into_iter()
                .zip(&resolved)
                .filter_map(|(dem, (tile, _))| Some((*tile, dem?)))
                .collect()
        } else {
            Vec::new()
        };
        if let Some(held) = held.as_ref().filter(|held| held.lattice == lattice && held.beyond == beyond) {
            let left = held.tiles.iter().filter(|(old, _)| tiles.iter().all(|(tile, _)| tile != old));
            tiles = left.cloned().chain(tiles.iter().cloned()).collect();
        }
        tiles.sort_by_key(|(tile, _)| tile.canonical.z);
        let same = |old: &Surface| {
            old.round == round.is_some()
                && old.lattice == lattice
                && old.beyond == beyond
                && old.exaggeration == exaggeration
                && old.tiles.len() == tiles.len()
                && old.tiles.iter().zip(&tiles).all(|(a, b)| a.0 == b.0 && Rc::ptr_eq(&a.1, &b.1))
        };
        if let Some(held) = held.filter(same) {
            return Some(held);
        }
        let sample = |lattice: &Lattice| {
            if let Some(grid) = host {
                let [cols, rows] = lattice.size();
                let middle = (grid.point(0, 0)[0] + grid.point(grid.size[0] - 1, 0)[0]) * 0.5;
                return Some(
                    (0..cols * rows)
                        .map(|i| {
                            let mut m =
                                [0, 1].map(|k| (lattice.start[k] + [i % cols, i / cols][k] as f64) / lattice.count);
                            m[0] += (middle - m[0]).round();
                            grid.sample(m) as f32
                        })
                        .collect(),
                );
            }
            let mut samples = lattice.sample(&tiles)?;
            samples.iter_mut().for_each(|h| *h *= exaggeration as f32);
            Some(samples)
        };
        let grid = |lattice: &Lattice, samples: Vec<f32>| {
            let grid = lattice.grid(samples);
            if round.is_some() { grid.with_poles() } else { grid }
        };
        let far = beyond.and_then(|beyond| Some((beyond, grid(&beyond, sample(&beyond)?))));
        // Tiles that only the distance shows are not in the near lattice, which then follows the far one.
        let mut samples = sample(&lattice).or_else(|| {
            let (_, far) = far.as_ref()?;
            let [columns, rows] = lattice.size();
            let at =
                |i: usize| [0, 1].map(|k| (lattice.start[k] + [i % columns, i / columns][k] as f64) / lattice.count);
            Some((0..columns * rows).map(|i| far.sample(at(i)) as f32).collect())
        })?;
        let far = far.map(|(beyond, far)| {
            let skip = lattice.join(&mut samples, &beyond, &far);
            (Arc::new(far), skip)
        });
        let grid = Arc::new(grid(&lattice, samples));
        Some(Surface {
            source: name.to_owned(),
            host: host.cloned(),
            round: round.is_some(),
            lattice,
            beyond,
            exaggeration,
            tiles,
            grid,
            far,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        render::dem::{Dem, SharedDem},
        tile::TileId,
    };

    /// A tile whose elevation rises by `slope` meters across the world, and by twice as much to the south.
    fn tile(z: u8, x: u32, y: u32, wrap: i32, slope: f64) -> (RenderTile, Rc<DemTile>) {
        const SIDE: usize = 32;
        let data = (0..SIDE * SIDE)
            .flat_map(|i| {
                let at = |v: usize, tile: u32| (f64::from(tile) + (v as f64 + 0.5) / SIDE as f64) / f64::from(1 << z);
                let height = slope * (at(i % SIDE, x) + f64::from(wrap) + 2. * at(i / SIDE, y));
                let code = ((height + 10000.) * 10.).round() as u32;
                [(code >> 16) as u8, (code >> 8) as u8, code as u8, 255]
            })
            .collect();
        let image = crate::image::Image { w: SIDE, h: SIDE, data };
        let dem = Dem::new(&image, "mapbox", [0.; 4]).unwrap();
        (
            RenderTile { overscaled_z: z, wrap, canonical: TileId { z, x, y } },
            Rc::new(DemTile::new(Rc::new(SharedDem::new(dem)), Vec::new())),
        )
    }

    #[test]
    fn points_read_the_finest_tile_and_gaps_continue_the_nearest() {
        // Around the antimeridian: 0.75 to 1.25 worlds.
        let lattice = Lattice { count: 64., start: [48., 16.], end: [80., 48.] };
        assert_eq!(lattice.size(), [33, 33]);
        let whole: Vec<_> =
            [(1, 0), (0, 1)].into_iter().flat_map(|(x, wrap)| [0, 1].map(|y| tile(1, x, y, wrap, 6400.))).collect();
        let at = |out: &[f32], x: usize, y: usize| f64::from(out[y * 33 + x]);
        let truth = |x: usize, y: usize| 6400. * ((48 + x) as f64 / 64. + 2. * (16 + y) as f64 / 64.);
        let out = lattice.sample(&whole).unwrap();
        for (x, y) in (0..33).flat_map(|x| (0..33).map(move |y| (x, y))) {
            // A tile without a border repeats its edge, which is half a texel away.
            assert!((at(&out, x, y) - truth(x, y)).abs() < 320., "{x} {y}");
            if !(x + 48).is_multiple_of(32) && !(y + 16).is_multiple_of(32) {
                assert!((at(&out, x, y) - truth(x, y)).abs() < 0.2, "{x} {y}");
            }
        }
        // A finer tile wins inside, and nothing else changes.
        let mut finer = whole.clone();
        finer.push(tile(3, 6, 3, 0, 0.));
        let changed = lattice.sample(&finer).unwrap();
        for (i, (a, b)) in out.iter().zip(&changed).enumerate() {
            let inside = i % 33 <= 8 && (8..=16).contains(&(i / 33));
            assert!((b - if inside { 0. } else { *a }).abs() < 1e-3);
        }
        // Without the northwest and the south, the ground goes on level.
        let part = lattice.sample(&whole[2..3]).unwrap();
        assert!(part.iter().all(|h| h.is_finite()));
        assert_eq!(at(&part, 3, 4), at(&part, 16, 4));
        assert_eq!(at(&part, 20, 30), at(&part, 20, 16));
        assert!(lattice.sample(&[]).is_none());
    }

    #[test]
    fn a_grid_stays_until_the_view_leaves_it() {
        let view = |x: f64, zoom: f64| Transform::new([x, 0.], zoom, 0., 500., 400., 1.);
        let first = Lattice::around(&view(0.01, 12.), None).unwrap();
        let next = Lattice::around(&view(0.03, 12.), Some(first)).unwrap();
        assert_eq!(first, next);
        let far = Lattice::around(&view(0.2, 12.), Some(first)).unwrap();
        assert!(far.start[0] > first.start[0] && far.size() == first.size());
        assert_eq!(Lattice::around(&view(0.03, 13.), Some(first)).unwrap().count, 2. * first.count);
        // Where the map ends in the north, so does the grid.
        let whole = Lattice::around(&view(0., 0.), None).unwrap();
        assert_eq!([whole.start[1], whole.end[1]], [0., 64.]);
        // A large view has larger cells.
        let large = Lattice::around(&Transform::new([0., 0.], 12., 45., 4000., 3000., 1.), None).unwrap();
        assert!(large.size().iter().all(|n| *n <= 513));
    }

    #[test]
    fn a_hull_goes_around_the_points_clockwise() {
        let points = vec![[2., 2.], [0., 0.], [4., 0.], [2., 0.], [4., 4.], [1., 3.], [0., 4.], [0., 0.]];
        assert_eq!(hull(points), [[0., 0.], [4., 0.], [4., 4.], [0., 4.]]);
    }

    /// A view with a pitch of 60 degrees, and what it shows of level ground.
    fn tilted() -> Transform {
        let mut t = Transform::new([0.01, 0.], 12., 30., 500., 400., 2.);
        let corners = Camera::new(&t, 60., None, false).shown(0.).to_vec();
        let margin =
            [0, 1].map(|i| corners.iter().fold(0_f64, |most, p| most.max(p[i].abs() - [500., 400.][i])).ceil());
        let corners = corners.iter().map(|p| [p[0] + 500. + margin[0], p[1] + 400. + margin[1]]).collect();
        t.set_reach(Some(Reach { margin, corners }));
        t
    }

    #[test]
    fn a_tilted_view_asks_only_for_the_tiles_that_it_shows() {
        let (t, above) = (tilted(), Transform::new([0.01, 0.], 12., 30., 500., 400., 2.));
        let [mx, my] = t.ground_margin();
        assert!(mx > 0. && my > 0.);
        // The center stays in the middle, and the view is where it was.
        for p in [[0., 0.], [500., 400.], [1000., 800.]] {
            let ([a, b], [c, d]) = (above.screen_to_world(p), t.screen_to_world([p[0] + mx, p[1] + my]));
            assert!((a - c).abs() < 1e-6 && (b - d).abs() < 1e-6);
        }
        let z = 15;
        let side = t.world_size / f64::from(1 << z);
        let all: Vec<_> =
            (0..1 << 6).flat_map(|x| (0..1 << 6).map(move |y| ((1 << 14) - 32 + x, (1 << 14) - 32 + y, 0))).collect();
        let mut kept = all.clone();
        let ground: Vec<_> = t.reach.as_ref().unwrap().corners.iter().map(|&p| t.screen_to_world(p)).collect();
        t.retain_shown(z, &ground, &mut kept);
        assert!(kept.len() < all.len() / 4);
        // Each point of the ground in view is on a tile that stays.
        let corners = &t.reach.as_ref().unwrap().corners;
        for (u, v) in (0..=40).flat_map(|u| (0..=40).map(move |v| (f64::from(u) / 40., f64::from(v) / 40.))) {
            let [a, b, c, d] = [0, 1, 2, 3].map(|i| corners[i]);
            let p = [0, 1].map(|k| (a[k] * (1. - u) + b[k] * u) * (1. - v) + (d[k] * (1. - u) + c[k] * u) * v);
            let [x, y] = t.screen_to_world(p).map(|w| (w / side).floor() as i32);
            assert!(kept.contains(&(x, y, 0)), "{u} {v}");
        }
    }

    #[test]
    fn the_edge_of_the_near_grid_lies_on_the_far_one() {
        let t = tilted();
        let near = Lattice::around(&t, None).unwrap();
        let beyond = Lattice::beyond(&t, near, None).unwrap();
        assert!(beyond.count < near.count);
        assert_eq!(Lattice::beyond(&t, near, Some(beyond)), Some(beyond));
        // From above, the near grid is enough.
        assert_eq!(Lattice::beyond(&Transform::new([0.01, 0.], 12., 30., 500., 400., 2.), near, None), None);
        let bumps = |lattice: &Lattice| -> Vec<f32> {
            let [columns, rows] = lattice.size();
            let at = |i: usize, k: usize| (lattice.start[k] + i as f64) * 1024. / lattice.count;
            (0..columns * rows).map(|i| (at(i % columns, 0).sin() * at(i / columns, 1).cos() * 500.) as f32).collect()
        };
        let far = beyond.grid(bumps(&beyond));
        let mut samples = bumps(&near);
        let before = samples.clone();
        let [x0, y0, x1, y1] = near.join(&mut samples, &beyond, &far);
        // The cells that the far grid leaves out are those that the near one covers.
        assert_eq!(
            ((x1 - x0) as f64 * near.count / beyond.count, (y1 - y0) as f64 * near.count / beyond.count),
            (near.end[0] - near.start[0], near.end[1] - near.start[1])
        );
        let ([columns, rows], grid) = (near.size(), near.grid(samples.clone()));
        for i in 0..samples.len() {
            let (x, y) = (i % columns, i / columns);
            if x > 0 && y > 0 && x < columns - 1 && y < rows - 1 {
                assert_eq!(samples[i], before[i]);
                continue;
            }
            // Also between two points of the edge.
            for part in [0., 0.5] {
                let along = if y == 0 || y == rows - 1 { [part, 0.] } else { [0., part] };
                let at = [
                    (near.start[0] + x as f64 + along[0]) / near.count,
                    (near.start[1] + y as f64 + along[1]) / near.count,
                ];
                if at[0] <= near.end[0] / near.count && at[1] <= near.end[1] / near.count {
                    assert!((grid.sample(at) - far.sample(at)).abs() < 1e-2, "{x} {y}");
                }
            }
        }
    }
}
