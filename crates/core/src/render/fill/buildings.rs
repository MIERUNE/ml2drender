//! The buildings of a `fill-extrusion` layer before the camera and the light apply: footprints in
//! tile units, heights in metres and unlit colors.
use super::*;
use crate::expression::Value;
use crate::expression::style::{Layout, Paint};
use crate::render::opaque_rgb;
use crate::sprite::StyleImage;

/// How a roof rises above its walls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render) enum RoofShape {
    Flat,
    Skillion,
    Gabled,
    Gambrel,
    Saltbox,
    Round,
    Hipped,
    HalfHipped,
    Mansard,
    Pyramidal,
    Dome,
}

impl RoofShape {
    /// Position along the downhill axis, in units of half the footprint width.
    pub(in crate::render) const SALTBOX_RIDGE: f64 = -0.35;
    /// Where the two pitches of a gambrel or mansard roof meet, from the ridge at 0 to the eaves at 1.
    pub(in crate::render) const PITCH_BREAK: f64 = 0.65;
    /// How much lower the hips of a half-hipped roof start, on the same scale.
    pub(in crate::render) const HALF_HIP: f64 = 0.5;

    /// The height of a gambrel or mansard roof at `r`, from 1 at the ridge to 0 at the eaves, and how
    /// much steeper it is there than a single pitch.
    pub(in crate::render) fn two_pitches(r: f64) -> (f64, f64) {
        const UPPER: f64 = 0.3 / RoofShape::PITCH_BREAK;
        if r < Self::PITCH_BREAK { (1. - UPPER * r, UPPER) } else { (2. * (1. - r), 2.) }
    }

    pub(in crate::render) fn default_rise(half_width_m: f64) -> f64 {
        0.7 * half_width_m
    }

    /// Use the first longest edge, including the closing edge. The sign matters
    /// for skillion and saltbox roofs. Tile and screen coordinates both point down.
    pub(in crate::render) fn default_axis(ring: &[[f64; 2]]) -> [f64; 2] {
        let mut best = 0.;
        let mut normal = [0., 1.];
        for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len2 = dx * dx + dy * dy;
            // Opposite walls can differ slightly after a rotation.
            if len2 > best * (1. + 1e-6) {
                let len = len2.sqrt();
                normal = [-dy / len, dx / len];
                best = len2;
            }
        }
        normal
    }

    pub(super) fn parse(s: Option<&str>) -> Self {
        match s {
            Some("skillion") => Self::Skillion,
            Some("gabled") => Self::Gabled,
            Some("gambrel") => Self::Gambrel,
            Some("saltbox") => Self::Saltbox,
            Some("round") => Self::Round,
            Some("hipped") => Self::Hipped,
            Some("half_hipped") => Self::HalfHipped,
            Some("mansard") => Self::Mansard,
            Some("pyramidal") => Self::Pyramidal,
            Some("dome") => Self::Dome,
            _ => Self::Flat,
        }
    }
}

pub(in crate::render) struct Building<'a> {
    pub(in crate::render) feature: &'a BucketFeature,
    /// Metres above the ground.
    pub(in crate::render) height: f64,
    pub(in crate::render) base: f64,
    pub(in crate::render) opacity: f32,
    pub(in crate::render) wall: [u8; 3],
    pub(in crate::render) roof: [u8; 3],
    pub(in crate::render) pattern: Option<&'a Rc<StyleImage>>,
    pub(in crate::render) shape: RoofShape,
    pub(in crate::render) roof_height: Option<f64>,
    /// Degrees clockwise from north.
    pub(in crate::render) roof_direction: Option<f64>,
    bucket: &'a FillBucket,
    polygons: &'a [FillPolygon],
    triangles: &'a [u32],
    outlines: &'a [[u32; 2]],
}

/// One polygon, its outer ring first. Not clipped to the tile.
pub(in crate::render) struct Footprint<'a> {
    pub(in crate::render) points: &'a [[f64; 2]],
    pub(in crate::render) ring_lens: &'a [usize],
    /// Indices into `points`. Empty if `outline` is enough, until `triangulate`.
    pub(in crate::render) triangles: &'a [u32],
    /// For `raster::Scan`, if `Buildings::new` was to prefer it.
    pub(in crate::render) outline: Option<&'a [[u32; 2]]>,
}

// Clip one triangle in tile x/y and metres above ground, before projection. Only the original ring edges become walls, never the cut edges.
pub(in crate::render) fn clip_roof(points: &[[f64; 3]; 3], sides: [bool; 4], mut emit: impl FnMut([[f64; 3]; 3])) {
    let mut a = [[0.; 3]; 8];
    let mut b = a;
    a[..3].copy_from_slice(points);
    let mut n = 3;
    let boundaries = [(0, 0., 1.), (0, EXTENT, -1.), (1, 0., 1.), (1, EXTENT, -1.)];
    for ((axis, edge, sign), cut) in boundaries.into_iter().zip(sides) {
        if !cut {
            continue;
        }
        if n < 3 {
            return;
        }
        let mut prev = a[n - 1];
        let mut out = 0;
        for &p in &a[..n] {
            let inside = (p[axis] - edge) * sign >= 0.;
            if inside != ((prev[axis] - edge) * sign >= 0.) {
                let t = (edge - prev[axis]) / (p[axis] - prev[axis]);
                b[out] = std::array::from_fn(|i| prev[i] + (p[i] - prev[i]) * t);
                b[out][axis] = edge;
                out += 1;
            }
            if inside {
                b[out] = p;
                out += 1;
            }
            prev = p;
        }
        n = out;
        std::mem::swap(&mut a, &mut b);
    }
    for i in 2..n {
        emit([a[0], a[i - 1], a[i]]);
    }
}

/// GL JS leaves out walls where a tile cut the footprint.
pub(in crate::render) fn on_boundary([a, b]: [[f64; 2]; 2]) -> bool {
    (0..2).any(|k| a[k] == b[k] && !(0. ..=EXTENT).contains(&a[k]))
}

// Clip a vertical wall segment `c -> d` against the tile's `[0, EXTENT]` square.
// Because the walls are vertical, the clip parameter depends only on `(x, y)` and
// always yields at most one quad.
pub(in crate::render) fn clip_wall(c: [f64; 3], d: [f64; 3], foot: f64) -> Option<[[f64; 3]; 4]> {
    let (mut t0, mut t1) = (0_f64, 1_f64);
    for axis in 0..2 {
        let delta = d[axis] - c[axis];
        if delta == 0. {
            if c[axis] < 0. || c[axis] > EXTENT {
                return None;
            }
        } else {
            let (lo, hi) = if delta > 0. {
                ((0. - c[axis]) / delta, (EXTENT - c[axis]) / delta)
            } else {
                ((EXTENT - c[axis]) / delta, (0. - c[axis]) / delta)
            };
            t0 = t0.max(lo);
            t1 = t1.min(hi);
            if t0 >= t1 {
                return None;
            }
        }
    }
    let at = |t: f64| std::array::from_fn(|i| c[i] + (d[i] - c[i]) * t);
    let c = if t0 == 0. { c } else { at(t0) };
    let d = if t1 == 1. { d } else { at(t1) };
    Some([[c[0], c[1], foot], [d[0], d[1], foot], c, d])
}

impl Footprint<'_> {
    /// The triangles of a footprint that came with an outline only.
    pub(in crate::render) fn triangulate(&self) -> Vec<[u32; 3]> {
        let (mut earcut, mut holes, mut indices) = (None, Vec::new(), Vec::new());
        let triangles = FillPolygon::triangulate(self.points, self.ring_lens, &mut earcut, &mut holes, &mut indices);
        triangles.as_chunks::<3>().0.to_vec()
    }

    /// Keep the complete buffered ring for the roof profile and for real
    /// wall edges. Only triangles owned by this tile may cover the map.
    pub(in crate::render) fn roof_triangles<'a>(
        &'a self,
        screen: &mut Vec<[f64; 2]>,
        project: &impl Fn([f64; 2]) -> [f64; 2],
        sides: [bool; 4],
        scratch: &'a mut Vec<[u32; 3]>,
    ) -> &'a [[u32; 3]] {
        let triangles = self.triangles.as_chunks::<3>().0;
        if !sides.contains(&true) || self.points.as_flattened().iter().all(|v| (0.0..=EXTENT).contains(v)) {
            return triangles;
        }
        scratch.clear();
        for tri in triangles {
            let points = tri.map(|i| {
                let [x, y] = self.points[i as usize];
                [x, y, 0.]
            });
            clip_roof(&points, sides, |part| {
                let first = screen.len() as u32;
                screen.extend(part.map(|[x, y, _]| project([x, y])));
                scratch.push([first, first + 1, first + 2]);
            });
        }
        scratch
    }
}

impl Building<'_> {
    /// Whether it has a roof. Lines only have walls.
    pub(in crate::render) fn is_area(&self) -> bool {
        self.feature.ty == GeomType::Polygon
    }

    pub(in crate::render) fn footprints(&self) -> impl Iterator<Item = Footprint<'_>> {
        self.polygons.iter().map(|p| Footprint {
            points: &self.bucket.points[p.points.clone()],
            ring_lens: &self.bucket.ring_lens[p.ring_lens.clone()],
            triangles: p.triangles.get().map_or(&[], |range| &self.triangles[range.clone()]),
            outline: p
                .outline
                .get()
                .filter(|_| p.triangles.get().is_none())
                .map(|o| o.edges(self.outlines))
                .filter(|edges| !edges.is_empty()),
        })
    }
}

/// The buildings of a layer, evaluated once for all that a frame draws from them.
pub(in crate::render) struct Buildings {
    /// By tile.
    buckets: Vec<Rc<FillBucket>>,
    all: Vec<Evaluated>,
}

struct Evaluated {
    tile: usize,
    feature: usize,
    polygons: std::ops::Range<usize>,
    height: f64,
    base: f64,
    opacity: f32,
    wall: [u8; 3],
    roof: [u8; 3],
    pattern: Option<Rc<StyleImage>>,
    shape: RoofShape,
    roof_height: Option<f64>,
    roof_direction: Option<f64>,
}

impl Buildings {
    /// `needed` is the part of a tile, in tile units, outside of which a footprint cannot matter.
    /// `None` keeps the whole tile.
    /// With `prefer_outlines`, a footprint inside its tile with a level roof of one color has an outline instead
    /// of triangles where possible.
    pub(in crate::render) fn new(
        layer: &Layer,
        ctx: &Ctx,
        tiles: &[TileFeatures],
        needed: impl Fn(&RenderTile) -> Option<[f64; 4]>,
        prefer_outlines: bool,
    ) -> Self {
        let paint_set = |key| layer.paint_properties().is_set(key);
        let layout_set = |key| layer.layout_properties().is_set(key);
        let patterned = paint_set(Paint::FillExtrusionPattern);
        let has_base =
            paint_set(Paint::FillExtrusionBase) || ctx.has_paint_transition_key(layer.index, Paint::FillExtrusionBase);
        let has_color = paint_set(Paint::FillExtrusionColor)
            || ctx.has_paint_transition_key(layer.index, Paint::FillExtrusionColor);
        let has_roof_color = paint_set(Paint::FillExtrusionRoofColor)
            || ctx.has_paint_transition_key(layer.index, Paint::FillExtrusionRoofColor);
        let has_roof_height = paint_set(Paint::FillExtrusionRoofHeight)
            || ctx.has_paint_transition_key(layer.index, Paint::FillExtrusionRoofHeight);
        let has_roof_shape = layout_set(Layout::FillExtrusionRoofShape);
        let has_roof_direction = layout_set(Layout::FillExtrusionRoofDirection);
        let rounding = layout_set(Layout::FillExtrusionRoundedCornerDistance)
            .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));

        let dummy = dummy_tile();
        let paint_const =
            |key: Paint| layer.paint(key).is_feature_constant() && !ctx.has_paint_transition_key(layer.index, key);
        let rgb = |v: &Value| opaque_rgb(v).map(|c| c.map(|c| (c * 255.).round() as u8));

        let const_opacity = paint_const(Paint::FillExtrusionOpacity)
            .then(|| num(&ctx.paint(layer, Paint::FillExtrusionOpacity, None, &dummy)).clamp(0., 1.) as f32);
        if const_opacity == Some(0.) {
            return Self { buckets: Vec::new(), all: Vec::new() };
        }
        let const_height = paint_const(Paint::FillExtrusionHeight)
            .then(|| num(&ctx.paint(layer, Paint::FillExtrusionHeight, None, &dummy)).max(0.));
        if let Some(h) = const_height
            && !h.is_finite()
        {
            return Self { buckets: Vec::new(), all: Vec::new() };
        }
        let const_base = if !has_base {
            Some(0.0)
        } else if paint_const(Paint::FillExtrusionBase) {
            Some(num(&ctx.paint(layer, Paint::FillExtrusionBase, None, &dummy)).max(0.))
        } else {
            None
        };
        let const_wall = (!has_color || paint_const(Paint::FillExtrusionColor))
            .then(|| rgb(&ctx.paint(layer, Paint::FillExtrusionColor, None, &dummy)).unwrap_or_default());
        let const_roof = if !has_roof_color {
            const_wall
        } else if paint_const(Paint::FillExtrusionRoofColor) {
            match rgb(&ctx.paint(layer, Paint::FillExtrusionRoofColor, None, &dummy)) {
                Some(c) => Some(c),
                None => const_wall,
            }
        } else {
            None
        };
        let const_shape = if !has_roof_shape {
            Some(RoofShape::Flat)
        } else if layer.layout(Layout::FillExtrusionRoofShape).is_feature_constant() {
            Some(RoofShape::parse(
                ctx.eval(layer.layout(Layout::FillExtrusionRoofShape), None, &dummy, ctx.transform.zoom).as_str(),
            ))
        } else {
            None
        };
        let const_roof_height = if !has_roof_height {
            Some(None)
        } else if paint_const(Paint::FillExtrusionRoofHeight) {
            let v = ctx.paint(layer, Paint::FillExtrusionRoofHeight, None, &dummy);
            Some((!matches!(v, Value::Null)).then(|| num(&v).max(0.)))
        } else {
            None
        };
        let const_roof_direction = if !has_roof_direction {
            Some(None)
        } else if layer.layout(Layout::FillExtrusionRoofDirection).is_feature_constant() {
            Some(ctx.eval(layer.layout(Layout::FillExtrusionRoofDirection), None, &dummy, ctx.transform.zoom).as_f64())
        } else {
            None
        };

        let (mut earcut, mut holes, mut scratch) = (None, Vec::new(), Vec::new());
        let (mut edges, mut rings) = (Vec::new(), RingCheck::default());
        let mut out = Self { buckets: Vec::with_capacity(tiles.len()), all: Vec::new() };
        for (tile, tf) in tiles.iter().enumerate() {
            let bucket = fill_bucket_for_tile(layer, ctx, tf, rounding);
            // A varying opacity picks the compositor, so look at all of them in every view.
            let needed = const_opacity.and_then(|_| needed(&tf.tile));
            let unneeded = |p: &FillPolygon| {
                needed.is_some_and(|[l, t, r, b]| {
                    let [x0, y0, x1, y1] = p.bounds.map(f64::from);
                    x1 < l || y1 < t || x0 > r || y0 > b
                })
            };
            let (mut triangles, mut outlines) = (bucket.triangles.borrow_mut(), bucket.outline.borrow_mut());
            for &(index, ref polygons) in &bucket.groups {
                if bucket.polygons[polygons.clone()].iter().all(unneeded) {
                    continue;
                }
                let feature = &bucket.features[index];
                let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
                let layout = |key| ctx.eval(layer.layout(key), Some(feature), &tf.tile, ctx.transform.zoom);
                let opacity =
                    const_opacity.unwrap_or_else(|| num(&paint(Paint::FillExtrusionOpacity)).clamp(0., 1.) as f32);
                if opacity <= 0. {
                    continue;
                }
                let height = const_height.unwrap_or_else(|| num(&paint(Paint::FillExtrusionHeight)).max(0.));
                if !height.is_finite() {
                    continue;
                }
                let pattern = if patterned {
                    let value = ctx.eval_paint(
                        layer,
                        layer.paint(Paint::FillExtrusionPattern),
                        Some(feature),
                        &tf.tile,
                        ctx.transform.zoom.floor(),
                    );
                    // Omit missing sprites before building the depth and shadow fields.
                    let Some(image) = pattern::image_name(&value).and_then(|key| ctx.images.get(key)) else {
                        continue;
                    };
                    Some(Rc::clone(image))
                } else {
                    None
                };
                let base = const_base.unwrap_or_else(|| num(&paint(Paint::FillExtrusionBase)).max(0.)).min(height);
                let wall = const_wall.unwrap_or_else(|| rgb(&paint(Paint::FillExtrusionColor)).unwrap_or_default());
                let roof = const_roof.unwrap_or_else(|| {
                    has_roof_color.then(|| rgb(&paint(Paint::FillExtrusionRoofColor))).flatten().unwrap_or(wall)
                });
                if feature.ty == GeomType::Polygon {
                    for p in bucket.polygons[polygons.clone()].iter().filter(|p| !unneeded(p)) {
                        let points = &bucket.points[p.points.clone()];
                        let ring_lens = &bucket.ring_lens[p.ring_lens.clone()];
                        if prefer_outlines
                            && pattern.is_none()
                            && const_shape == Some(RoofShape::Flat)
                            && p.bounds.iter().all(|v| (0.0..=EXTENT as f32).contains(v))
                            && p.boundary_lazy(
                                points,
                                ring_lens,
                                &mut outlines,
                                &mut triangles,
                                &mut earcut,
                                &mut holes,
                                &mut scratch,
                                &mut edges,
                                &mut rings,
                            )
                            .is_some()
                        {
                            continue;
                        }
                        p.ensure_triangles(points, ring_lens, &mut triangles, &mut earcut, &mut holes, &mut scratch);
                    }
                }
                out.all.push(Evaluated {
                    tile,
                    feature: index,
                    polygons: polygons.clone(),
                    height,
                    base,
                    opacity,
                    wall,
                    roof,
                    pattern,
                    shape: const_shape
                        .unwrap_or_else(|| RoofShape::parse(layout(Layout::FillExtrusionRoofShape).as_str())),
                    roof_height: const_roof_height.unwrap_or_else(|| {
                        has_roof_height
                            .then(|| paint(Paint::FillExtrusionRoofHeight))
                            .filter(|v| !matches!(v, Value::Null))
                            .map(|v| num(&v).max(0.))
                    }),
                    roof_direction: const_roof_direction.unwrap_or_else(|| {
                        has_roof_direction.then(|| layout(Layout::FillExtrusionRoofDirection).as_f64()).flatten()
                    }),
                });
            }
            drop((triangles, outlines));
            out.buckets.push(bucket);
        }
        out
    }

    /// A constant layer can still use the opaque or constant-alpha compositor.
    pub(in crate::render) fn uniform_opacity(&self) -> Option<f32> {
        let first = self.all.first().map_or(0., |b| b.opacity);
        self.all.iter().all(|b| b.opacity == first).then_some(first)
    }

    /// Visit each building with the index of its tile, in drawing order.
    pub(in crate::render) fn visit(&self, mut f: impl FnMut(usize, &Building)) {
        for group in self.all.chunk_by(|a, b| a.tile == b.tile) {
            let bucket = &*self.buckets[group[0].tile];
            let (triangles, outlines) = (bucket.triangles.borrow(), bucket.outline.borrow());
            for b in group {
                let building = Building {
                    feature: &bucket.features[b.feature],
                    height: b.height,
                    base: b.base,
                    opacity: b.opacity,
                    wall: b.wall,
                    roof: b.roof,
                    pattern: b.pattern.as_ref(),
                    shape: b.shape,
                    roof_height: b.roof_height,
                    roof_direction: b.roof_direction,
                    bucket,
                    polygons: &bucket.polygons[b.polygons.clone()],
                    triangles: &triangles,
                    outlines: &outlines,
                };
                f(b.tile, &building);
            }
        }
    }
}

/// Heights that both renderers must give the roofs of a footprint from -20 to 20 and from -40 to 40, from the
/// eaves at 0 to the ridge at 1.
#[cfg(test)]
pub(in crate::render) const ROOF_HEIGHTS: [(RoofShape, [f64; 2], f64); 12] = [
    (RoofShape::Gambrel, [0., 30.], 1.),
    (RoofShape::Gambrel, [13., 0.], 0.7),
    (RoofShape::Gambrel, [-16.5, 40.], 0.35),
    (RoofShape::Mansard, [0., 20.], 1.),
    (RoofShape::Mansard, [13., 0.], 0.7),
    (RoofShape::Mansard, [0., -33.], 0.7),
    (RoofShape::Mansard, [0., 40.], 0.),
    // The end walls reach halfway up.
    (RoofShape::HalfHipped, [0., 30.], 1.),
    (RoofShape::HalfHipped, [0., 40.], 0.5),
    (RoofShape::HalfHipped, [-20., 0.], 0.),
    (RoofShape::Hipped, [0., 40.], 0.),
    (RoofShape::Gabled, [10., 40.], 0.5),
];
