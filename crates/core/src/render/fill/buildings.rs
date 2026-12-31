//! The buildings of a `fill-extrusion` layer before the camera and the light apply: footprints in
//! tile units, heights in metres and unlit colors.
use super::*;
use crate::expression::Value;
use crate::expression::style::{Layout, Paint};
use crate::render::opaque_rgb;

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
    pub(in crate::render) wall: [u8; 3],
    pub(in crate::render) roof: [u8; 3],
    pub(in crate::render) shape: RoofShape,
    pub(in crate::render) roof_height: Option<f64>,
    /// Degrees clockwise from north.
    pub(in crate::render) roof_direction: Option<f64>,
    bucket: &'a FillBucket,
    polygons: &'a [FillPolygon],
    triangles: &'a [u32],
}

/// One polygon, its outer ring first. Not clipped to the tile.
pub(in crate::render) struct Footprint<'a> {
    pub(in crate::render) points: &'a [[f64; 2]],
    pub(in crate::render) ring_lens: &'a [usize],
    /// Indices into `points`.
    pub(in crate::render) triangles: &'a [u32],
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
    wall: [u8; 3],
    roof: [u8; 3],
    shape: RoofShape,
    roof_height: Option<f64>,
    roof_direction: Option<f64>,
}

impl Buildings {
    pub(in crate::render) fn new(layer: &Layer, ctx: &Ctx, tiles: &[TileFeatures]) -> Self {
        let paint_set = |key| layer.paint_properties().is_set(key);
        let layout_set = |key| layer.layout_properties().is_set(key);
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
        let mut out = Self { buckets: Vec::with_capacity(tiles.len()), all: Vec::new() };
        for (tile, tf) in tiles.iter().enumerate() {
            let bucket = fill_bucket_for_tile(layer, ctx, tf, rounding);
            let mut triangles = bucket.triangles.borrow_mut();
            for &(index, ref polygons) in &bucket.groups {
                let feature = &bucket.features[index];
                let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
                let layout = |key| ctx.eval(layer.layout(key), Some(feature), &tf.tile, ctx.transform.zoom);
                let height = const_height.unwrap_or_else(|| num(&paint(Paint::FillExtrusionHeight)).max(0.));
                if !height.is_finite() {
                    continue;
                }
                let base = const_base.unwrap_or_else(|| num(&paint(Paint::FillExtrusionBase)).max(0.)).min(height);
                let wall = const_wall.unwrap_or_else(|| rgb(&paint(Paint::FillExtrusionColor)).unwrap_or_default());
                let roof = const_roof.unwrap_or_else(|| {
                    has_roof_color.then(|| rgb(&paint(Paint::FillExtrusionRoofColor))).flatten().unwrap_or(wall)
                });
                if feature.ty == GeomType::Polygon {
                    for p in &bucket.polygons[polygons.clone()] {
                        let points = &bucket.points[p.points.clone()];
                        let rings = &bucket.ring_lens[p.ring_lens.clone()];
                        p.ensure_triangles(points, rings, &mut triangles, &mut earcut, &mut holes, &mut scratch);
                    }
                }
                out.all.push(Evaluated {
                    tile,
                    feature: index,
                    polygons: polygons.clone(),
                    height,
                    base,
                    wall,
                    roof,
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
            drop(triangles);
            out.buckets.push(bucket);
        }
        out
    }

    /// Visit each building with the index of its tile, in drawing order.
    pub(in crate::render) fn visit(&self, mut f: impl FnMut(usize, &Building)) {
        for group in self.all.chunk_by(|a, b| a.tile == b.tile) {
            let bucket = &*self.buckets[group[0].tile];
            let triangles = bucket.triangles.borrow();
            for b in group {
                let building = Building {
                    feature: &bucket.features[b.feature],
                    height: b.height,
                    base: b.base,
                    wall: b.wall,
                    roof: b.roof,
                    shape: b.shape,
                    roof_height: b.roof_height,
                    roof_direction: b.roof_direction,
                    bucket,
                    polygons: &bucket.polygons[b.polygons.clone()],
                    triangles: &triangles,
                };
                f(b.tile, &building);
            }
        }
    }
}
