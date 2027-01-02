//! Store projected paths in the shared feature index, splitting at projection breaks.
use super::{Bounds, FeatureIndex, LayerIndex, Point, Shape, tile::overlaps};
use crate::{projection::GlobeInverse, reproject::Warp, tile};

pub(super) struct Line {
    pub(super) bounds: Bounds,
    points: std::ops::Range<usize>,
    radius: f64,
    mask: usize,
}

/// What the lines of a layer lie on, if their width on the screen changes from place to place.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ground {
    /// Of a globe, the plane that touches it in the middle of the view.
    plane: Plane,
    globe: Option<Globe>,
    /// Half a CSS pixel in output pixels, for the soft edge of strokes.
    edge: f64,
}

/// A globe. Its lines are as wide as on the map at the middle of the view, and so wider close to the camera and
/// thinner towards the edge.
#[derive(Clone, Copy, Debug)]
struct Globe {
    inverse: GlobeInverse,
    /// The position of the output pixel (0, 0) for the camera, and the steps from there to the right and down.
    pixels: [Point; 3],
    /// Output pixels around the world at the middle of the view.
    world: f64,
    globeness: f64,
    planet_scale: f64,
}

impl Globe {
    fn new(warp: &Warp, world: f64) -> Option<Self> {
        Some(Self {
            inverse: warp.globe_inverse()?,
            pixels: warp.pixels_to_crs(),
            world,
            globeness: warp.globeness(),
            planet_scale: warp.planet_scale(),
        })
    }

    /// The Mercator position (world = 1) at an output position. NaN beyond the edge.
    fn on_map(&self, [x, y]: Point) -> Point {
        let [start, right, down] = self.pixels;
        let crs = [0, 1].map(|k| start[k] + right[k] * x + down[k] * y);
        self.inverse.lnglat(crs).map_or([f64::NAN; 2], |[lng, lat]| {
            [tile::mercator_x(lng), tile::mercator_y(lat.clamp(-tile::MAX_LAT, tile::MAX_LAT))]
        })
    }

    /// Whether a segment is within a distance of another on the map. Both are given by their output positions.
    fn near(&self, [a, b]: [Point; 2], radius: f64, [p, q]: [Point; 2]) -> bool {
        // An end on the edge of the globe can be off it by rounding.
        let end = |p: Point, q: Point| {
            let place = self.on_map(p);
            if place[0].is_finite() { place } else { self.on_map([0, 1].map(|k| p[k] + (q[k] - p[k]) * 1e-6)) }
        };
        let mut from = self.on_map(p);
        let mut to = if p == q { from } else { self.on_map(q) };
        if !from[0].is_finite() || !to[0].is_finite() {
            return false;
        }
        let (a_map, mut b_map) = (end(a, b), end(b, a));
        if !a_map[0].is_finite() || !b_map[0].is_finite() {
            return segments_near([a, b], [p, q], radius);
        }
        // Use the copies of the world closest to each other.
        b_map[0] -= (b_map[0] - a_map[0]).round();
        let world = (from[0] - (a_map[0] + b_map[0]) / 2.).round();
        from[0] -= world;
        to[0] -= (to[0] - from[0]).round() + world;
        // `Warp::globe_pitched_correction`
        let y = ((from[1] + to[1]) / 2.).clamp(a_map[1].min(b_map[1]), a_map[1].max(b_map[1]));
        let cos_lat = tile::mercator_lat(y).to_radians().cos();
        let scale = 1. + self.globeness * (self.planet_scale / cos_lat - 1.);
        segments_near([a_map, b_map], [from, to], radius * scale / self.world)
    }
}

/// Whether two segments that do not cross are closer than a distance.
fn segments_near([a, b]: [Point; 2], [p, q]: [Point; 2], distance: f64) -> bool {
    let near = |a, b, [x, y]: Point| crate::render::line::intersects(a, b, distance, [x, y, x, y]);
    near(a, b, p) || p != q && (near(a, b, q) || near(p, q, a) || near(p, q, b))
}

impl Ground {
    /// How far from its middle a stroke can reach on the screen.
    fn reach(&self, radius: f64) -> f64 {
        // The ground of a globe falls away from the plane, so nothing is closer.
        (radius + self.edge) * self.plane.most()
    }

    /// Whether the stroke of a segment reaches a part of the output.
    fn stroke_reaches(&self, [a, b]: [Point; 2], radius: f64, rect: Bounds) -> bool {
        let reach = self.reach(radius);
        let [l, t, r, bottom] = [
            rect[0].max(a[0].min(b[0]) - reach),
            rect[1].max(a[1].min(b[1]) - reach),
            rect[2].min(a[0].max(b[0]) + reach),
            rect[3].min(a[1].max(b[1]) + reach),
        ];
        if l > r || t > bottom {
            return false;
        }
        if l == r && t == bottom {
            return self.near([a, b], radius, [[l, t]; 2]);
        }
        // A stroke that does not cross the sides is inside with its middle, or around the whole part.
        let corners = [[l, t], [r, t], [r, bottom], [l, bottom]];
        crate::render::line::intersects(a, b, 0., [l, t, r, bottom])
            || (0..4).any(|i| self.near([a, b], radius, [corners[i], corners[(i + 1) % 4]]))
    }

    /// Whether the stroke of a segment reaches another segment that does not cross its middle.
    fn near(&self, [a, b]: [Point; 2], radius: f64, [p, q]: [Point; 2]) -> bool {
        // The soft edge is half outside of the line. It is a pixel wide on the screen, but starts from a fixed place on
        // the map, so strokes close to the camera are a little wider (`v_gamma_scale` of GL JS).
        let scale = self.plane.scale(p).max(self.plane.scale(q));
        let radius = radius + self.edge * (1. - 1. / scale.max(1.));
        let Some(globe) = &self.globe else {
            return self.plane.below_horizon([p, q]).is_some_and(|side| {
                segments_near([a, b].map(|p| self.plane.untilted(p)), side.map(|p| self.plane.untilted(p)), radius)
            });
        };
        // A straight side is curved on the map.
        let parts = if p == q { 1 } else { ((q[0] - p[0]).hypot(q[1] - p[1]) / 4.).ceil().clamp(1., 16.) as u32 };
        let at = |i: u32| [0, 1].map(|k| p[k] + (q[k] - p[k]) * f64::from(i) / f64::from(parts));
        (0..parts).any(|i| globe.near([a, b], radius, [at(i), at(i + 1)]))
    }
}

/// The camera of a tilted flat map. Its lines are as wide as on the map, and so thinner in the distance.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Plane {
    /// The middle of the output.
    pub(crate) center: Point,
    /// Its distance from the camera.
    pub(crate) focal: f64,
    /// The sine and cosine of the pitch.
    pub(crate) pitch: [f64; 2],
    /// Those of the roll.
    pub(crate) roll: [f64; 2],
}

impl Plane {
    pub(crate) fn new(size: [usize; 2], pitch: [f64; 2], roll_deg: f64) -> Self {
        let center = size.map(|n| n as f64 / 2.);
        Self { center, focal: 3. * center[1], pitch, roll: roll_deg.to_radians().sin_cos().into() }
    }

    /// A direction on the screen to the right of the camera and towards its feet. `turned_back` is the inverse.
    fn turned(&self, [x, y]: Point) -> Point {
        let [sin, cos] = self.roll;
        [x * cos - y * sin, x * sin + y * cos]
    }

    fn turned_back(&self, [x, y]: Point) -> Point {
        let [sin, cos] = self.roll;
        [x * cos + y * sin, y * cos - x * sin]
    }

    /// Tilt a ground point after applying bearing. Keep vertices beyond the
    /// eye on the near side of the viewport instead of folding them into it.
    pub(crate) fn project(&self, [x, y]: Point) -> Point {
        let [cx, cy] = self.center;
        let [sin, cos] = self.pitch;
        let [dx, dy] = self.turned([x - cx, y - cy]);
        let scale = self.focal / (self.focal - dy * sin).max(self.focal / 64.);
        let [dx, dy] = self.turned_back([dx * scale, dy * cos * scale]);
        [cx + dx, cy + dy]
    }

    /// Ground position relative to the center, before applying pitch.
    pub(crate) fn untilted(&self, [x, y]: Point) -> Point {
        let [u, v] = self.turned([x - self.center[0], y - self.center[1]]);
        let [sin, cos] = self.pitch;
        let part = 1. / (1. + v * sin / cos / self.focal);
        self.turned_back([u * part, v * part / cos])
    }

    /// How much larger the map is at a place on the screen than in the middle of the view. Zero at the horizon.
    pub(crate) fn scale(&self, [x, y]: Point) -> f64 {
        let [sin, cos] = self.pitch;
        1. + self.turned([x - self.center[0], y - self.center[1]])[1] * sin / cos / self.focal
    }

    /// The part of a segment on the screen that shows the ground.
    fn below_horizon(&self, [a, b]: [Point; 2]) -> Option<[Point; 2]> {
        let (from, to) = (self.scale(a) - 1e-6, self.scale(b) - 1e-6);
        let cut = || [0, 1].map(|k| a[k] + (b[k] - a[k]) * from / (from - to));
        match (from > 0., to > 0.) {
            (true, true) => Some([a, b]),
            (true, false) => Some([a, cut()]),
            (false, true) => Some([cut(), b]),
            (false, false) => None,
        }
    }

    /// How much larger the map is at most than without the pitch, in any direction.
    fn most(&self) -> f64 {
        let [sin, cos] = self.roll.map(f64::abs);
        let down = (self.center[0] * sin + self.center[1] * cos) / self.focal;
        // Towards the camera, things also get longer than they get wide where it looks down more steeply than the
        // middle of the view is seen.
        (1. + down * self.pitch[0] / self.pitch[1]) * down.hypot(1.)
    }
}

impl FeatureIndex {
    /// Take the following lines of the layer for those of a map like this, `world` output pixels wide.
    pub(crate) fn line_ground(&mut self, warp: Option<&Warp>, world: f64, pixel_ratio: f64) {
        self.active().ground = warp.and_then(|warp| {
            let (plane, globe) = match warp.plane() {
                Some(plane) => (plane, None),
                None => {
                    let globe = Globe::new(warp, world)?;
                    let pitch = warp.tilt().map_or([0., 1.], |(pitch, ..)| pitch);
                    (Plane::new(warp.output_size(), pitch, warp.roll), Some(globe))
                }
            };
            Some(Ground { plane, globe, edge: pixel_ratio / 2. })
        });
    }

    /// A break in the projection must never create a segment across the map.
    pub(crate) fn line_path(&mut self, points: impl Iterator<Item = Option<Point>>, radius: f64) {
        if !radius.is_finite() || radius <= 0. {
            return;
        }
        let clip = self.clip;
        let layer = self.active();
        let empty = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut bounds = empty;
        let mut start = layer.line_points.len();
        for point in points.chain([None]) {
            if let Some([x, y]) = point
                && x.is_finite()
                && y.is_finite()
            {
                bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x), bounds[3].max(y)];
                layer.line_points.push([x, y]);
                continue;
            }
            let [l, t, r, b] = bounds;
            let reach = layer.ground.as_ref().map_or(radius, |ground| ground.reach(radius));
            let bounds_px = [l - reach, t - reach, r + reach, b + reach];
            let end = layer.line_points.len();
            if end - start >= 2 && overlaps(bounds_px, clip) {
                layer.shapes.push(Shape::Line(Line {
                    bounds: bounds_px,
                    points: start..end,
                    radius,
                    mask: layer.masks.len() - 1,
                }));
                start = end;
            } else {
                layer.line_points.truncate(start);
            }
            bounds = empty;
        }
    }
}

impl Line {
    pub(super) fn intersects(&self, layer: &LayerIndex, clip: Bounds, query: Bounds) -> bool {
        let points = &layer.line_points[self.points.clone()];
        layer.intersects_tile(self.mask, clip, self.bounds, query, |rect| {
            points.array_windows().any(|&[a, b]| match &layer.ground {
                Some(ground) => ground.stroke_reaches([a, b], self.radius, rect),
                None => crate::render::line::intersects(a, b, self.radius, rect),
            })
        })
    }
}
