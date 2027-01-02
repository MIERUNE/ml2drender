//! Paint of each building of a tile, for exports that build their own geometry.
use super::building_paint::{self, BuildingPaint};
use super::buildings::RoofShape;
use super::*;
use crate::expression::style::{Layout, Paint};

pub(crate) struct StyledBuilding {
    pub(crate) feature: BucketFeature,
    pub(crate) height: f64,
    pub(crate) base: f64,
    pub(crate) opacity: f64,
    pub(crate) wall: [u8; 3],
    pub(crate) roof: [u8; 3],
    /// It has a shaped roof, a pattern or rounded corners, which an export may have to leave out.
    pub(crate) simplified: bool,
}

/// The polygons that `layer` draws in a tile.
pub(crate) fn styled_buildings(layer: &Layer, ctx: &Ctx, tf: &TileFeatures) -> Vec<StyledBuilding> {
    let Some(buildings) = BuildingPaint::<[u8; 3]>::new(layer, ctx) else { return Vec::new() };
    let patterned = layer.paint_properties().is_set(Paint::FillExtrusionPattern);
    let rounded = layer.layout_properties().is_set(Layout::FillExtrusionRoundedCornerDistance);
    let shaped = layer.layout_properties().is_set(Layout::FillExtrusionRoofShape);
    ctx.bucket_features(layer, tf, None)
        .into_iter()
        .filter(|f| f.ty == GeomType::Polygon)
        .filter_map(|feature| {
            let paint = |key| ctx.paint(layer, key, Some(&feature), &tf.tile);
            let opacity =
                buildings.opacity.unwrap_or_else(|| building_paint::opacity(&paint(Paint::FillExtrusionOpacity)));
            let height = buildings.height(paint).filter(|_| opacity > 0.)?;
            let (base, wall, roof) = buildings.surfaces(height, paint);
            let shape = || {
                let value = ctx.eval(
                    layer.layout(Layout::FillExtrusionRoofShape),
                    Some(&feature),
                    &tf.tile,
                    ctx.transform.zoom,
                );
                RoofShape::parse(value.as_str())
            };
            let simplified = patterned || rounded || (shaped && shape() != RoofShape::Flat);
            Some(StyledBuilding { feature, height, base, opacity, wall, roof, simplified })
        })
        .collect()
}
