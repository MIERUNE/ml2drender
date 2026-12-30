//! Prototype: solid fills of one tile as triangles for a GPU, in tile units.
//!
//! The mesh is copied out of the CPU bucket. Every conversion here marks a place where the
//! bucket does not yet suit a second consumer.
use super::*;
use crate::{Error, render::Rgba};
use std::ops::Range;

/// One feature's part of a [`TileMesh`]. The slots follow paint order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Slot {
    pub(crate) vertices: Range<usize>,
    pub(crate) indices: Range<usize>,
}

#[derive(Default)]
pub(crate) struct TileMesh {
    /// Tile units. The slot index selects the color, so that a paint change keeps the vertices.
    pub(crate) vertices: Vec<([f32; 2], u32)>,
    pub(crate) indices: Vec<u32>,
    /// Premultiplied, one for each slot.
    pub(crate) colors: Vec<Rgba>,
    pub(crate) slots: Vec<Slot>,
}

pub(crate) struct TileFill {
    pub(crate) tile: RenderTile,
    /// Output pixels: [left, top, right, bottom].
    pub(crate) clip: [usize; 4],
    /// Tile units to output pixels: `p * xy + zw`.
    pub(crate) to_screen: [f64; 4],
    pub(crate) mesh: TileMesh,
}

/// The solid fills of `layer`, or why the prototype cannot reproduce them.
pub(crate) fn gpu_fills(
    layer: &Layer,
    ctx: &Ctx,
    tiles: &[TileFeatures],
    clip: [usize; 4],
) -> Result<Vec<TileFill>, Error> {
    use ex::style::Paint;
    let unsupported = |what: &str| Err(Error::Unsupported(format!("GPU prototype: {what} in {}", layer.id())));
    let Some(lp) = FillLayerPaint::new(layer, ctx, tiles, Pass::All) else { return Ok(Vec::new()) };
    if lp.has_pattern {
        return unsupported("fill-pattern");
    }
    if lp.antialias {
        return unsupported("fill-antialias");
    }
    if lp.rounding.is_some() {
        return unsupported("rounded corners");
    }
    if lp.transitioning {
        return unsupported("a paint transition");
    }
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut scan = (!lp.shared_paint).then(|| {
        let plan = layer.fill_plan.get_or_init(|| Rc::new(layer.property_plan([Paint::FillOpacity, Paint::FillColor])));
        PaintScan::new(ctx, layer, plan, &env)
    });
    let (mut earcut, mut holes, mut scratch) = (None, Vec::new(), Vec::new());
    let mut out = Vec::new();
    for tf in tiles {
        let Some(clip) = tf.mask.rectangle_clip(clip) else { return unsupported("a rotated tile") };
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            continue;
        }
        let bucket = fill_bucket_for_tile(layer, ctx, tf, None);
        let mut mesh = TileMesh::default();
        for (feature, polygons) in &bucket.groups {
            let fill = lp.feature(layer, ctx, tf, &bucket.features[*feature], &mut scan, Pass::All);
            let color = match fill {
                Some(FeatureFill { paint: FillPaint::Color(c), draws_interior: true, .. }) => c,
                // Keep the slot. An opacity change must not move the other features.
                _ => [0.; 4],
            };
            let slot = mesh.slots.len() as u32;
            let (vertices, indices) = (mesh.vertices.len(), mesh.indices.len());
            for polygon in &bucket.polygons[polygons.clone()] {
                let base = mesh.vertices.len() as u32;
                let points = &bucket.points[polygon.points.clone()];
                mesh.vertices.extend(points.iter().map(|p| (p.map(|v| v as f32), slot)));
                let rings = &bucket.ring_lens[polygon.ring_lens.clone()];
                let mut storage = bucket.triangles.borrow_mut();
                let triangles =
                    polygon.ensure_triangles(points, rings, &mut storage, &mut earcut, &mut holes, &mut scratch);
                mesh.indices.extend(triangles.iter().map(|&i| base + i as u32));
            }
            mesh.colors.push(color);
            mesh.slots.push(Slot { vertices: vertices..mesh.vertices.len(), indices: indices..mesh.indices.len() });
        }
        if mesh.indices.is_empty() {
            continue;
        }
        let tr = ctx.translate(layer, "fill", &tf.tile);
        let world = ctx.tile_to_world(&tf.tile);
        let screen = |p: [f64; 2]| {
            let w = world(p);
            ctx.transform.world_to_screen([w[0] + tr[0], w[1] + tr[1]])
        };
        // North-up Mercator scales and shifts each axis on its own.
        let (a, b) = (screen([0., 0.]), screen([EXTENT, EXTENT]));
        let to_screen = [(b[0] - a[0]) / EXTENT, (b[1] - a[1]) / EXTENT, a[0], a[1]];
        out.push(TileFill { tile: tf.tile, clip, to_screen, mesh });
    }
    Ok(out)
}
