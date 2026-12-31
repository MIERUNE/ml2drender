//! The buildings of a `fill-extrusion` layer before the camera and the light apply: footprints in
//! tile units, heights in metres and unlit colors.
use super::*;
use crate::expression::Value;
use crate::expression::style::{Layout, Paint};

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

/// The color without its alpha, as only the opacity of the layer applies.
pub(in crate::render) fn opaque_rgb(v: &Value) -> Option<[f32; 3]> {
    v.as_color()?;
    let [r, g, b, a] = crate::render::color(v, 1.);
    let a = if a > 0. { a } else { 1. };
    Some([r, g, b].map(|c| (c / a).clamp(0., 1.)))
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
        let roof_color = paint_set(Paint::FillExtrusionRoofColor);
        let roof_height = paint_set(Paint::FillExtrusionRoofHeight);
        let roof_shape = layout_set(Layout::FillExtrusionRoofShape);
        let roof_direction = layout_set(Layout::FillExtrusionRoofDirection);
        let rounding = layout_set(Layout::FillExtrusionRoundedCornerDistance)
            .then(|| layer.layout(Layout::FillExtrusionRoundedCornerDistance));
        let (mut earcut, mut holes, mut scratch) = (None, Vec::new(), Vec::new());
        let mut out = Self { buckets: Vec::with_capacity(tiles.len()), all: Vec::new() };
        for (tile, tf) in tiles.iter().enumerate() {
            let bucket = fill_bucket_for_tile(layer, ctx, tf, rounding);
            let mut triangles = bucket.triangles.borrow_mut();
            for &(index, ref polygons) in &bucket.groups {
                let feature = &bucket.features[index];
                let paint = |key| ctx.paint(layer, key, Some(feature), &tf.tile);
                let layout = |key| ctx.eval(layer.layout(key), Some(feature), &tf.tile, ctx.transform.zoom);
                let rgb = |v: &Value| opaque_rgb(v).map(|c| c.map(|c| (c * 255.).round() as u8));
                let height = num(&paint(Paint::FillExtrusionHeight)).max(0.);
                if !height.is_finite() {
                    continue;
                }
                let base = num(&paint(Paint::FillExtrusionBase)).max(0.).min(height);
                let wall = rgb(&paint(Paint::FillExtrusionColor)).unwrap_or_default();
                let roof = roof_color.then(|| rgb(&paint(Paint::FillExtrusionRoofColor))).flatten().unwrap_or(wall);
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
                    shape: if roof_shape {
                        RoofShape::parse(layout(Layout::FillExtrusionRoofShape).as_str())
                    } else {
                        RoofShape::Flat
                    },
                    roof_height: roof_height
                        .then(|| paint(Paint::FillExtrusionRoofHeight))
                        .filter(|v| !matches!(v, Value::Null))
                        .map(|v| num(&v).max(0.)),
                    roof_direction: roof_direction
                        .then(|| layout(Layout::FillExtrusionRoofDirection).as_f64())
                        .flatten(),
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
