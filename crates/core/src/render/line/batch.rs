//! Direct CPU rasterization and picking of untiled projected line batches.
//!
//! Tessellates lines directly in screen space from exact `f64` CRS coordinates via [`Placement`]
//! and reuses the SIMD [`SolidStrip`] rasterizer without internal tiling or allocating a spatial
//! [`Grid`] when queries are off.
use super::solid::SolidStrip;
use super::strip::{Stroke, edge_alpha};
use super::style::LineStyle;
use super::tessellate::{Builder, P};
use super::*;
use crate::batch::{Batch, Parts, Placement, Row, place_in_chunk};
use crate::expression::analysis::Dependencies as D;
use crate::expression::style::{Layout, Paint};
use crate::mvt::GeomType;
use crate::query::batch::{BatchHits, Reach};
use crate::render::{dummy_tile, raster};
use crate::tile::RenderTile;
use std::sync::Arc;

const LINE_LAYOUT: [Layout; 4] = [Layout::LineJoin, Layout::LineCap, Layout::LineMiterLimit, Layout::LineRoundLimit];

pub(crate) fn validate_batch(layer: &Layer, ctx: &Ctx, queries: bool) -> Result<(), crate::Error> {
    let unsupported = |what: &str| Err(crate::Error::Unsupported(format!("untiled features: {what}")));
    let reads = LINE_LAYOUT
        .iter()
        .map(|&k| layer.layout(k).dependencies())
        .chain(layer.filter().map(|f| f.dependencies()))
        .fold(D::default(), |a, b| a | b);
    let known = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::ZOOM | D::GLOBAL_STATE;
    if !known.contains(reads) {
        return unsupported("unsupported filter or layout");
    }
    let p = layer.paint_properties();
    if p.is_set(Paint::LinePattern) || p.is_set(Paint::LineGradient) || p.is_set(Paint::LineDasharray) {
        return unsupported("patterns, gradients and dashes");
    }
    if layer.layout_properties().is_set(Layout::LineSortKey) {
        return unsupported("line-sort-key");
    }
    if ctx.translate(layer, "line", &dummy_tile()) != [0.; 2] {
        return unsupported("line-translate");
    }
    if queries && layer.paint(Paint::LineOffset).input_independent_value().is_none_or(|v| num(&v) != 0.) {
        return unsupported("line-offset with queries");
    }
    Ok(())
}

fn view_crs_bounds(clip: [usize; 4], place: &Placement, pad_px: f64) -> [f64; 4] {
    let [l, t, r, b] = clip.map(|v| v as f64);
    let corners = [[l, t], [r, t], [r, b], [l, b]].map(|p| place.locate(p));
    let pad = pad_px / place.to_screen[0].min(place.to_screen[1]);
    let range = |k: usize, sign: f64, origin: f64| {
        let values = corners.map(|c| c[k] * sign);
        let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        [origin + lo - pad, origin + hi + pad]
    };
    let [west, east] = range(0, 1., place.origin[0]);
    let [south, north] = range(1, -1., place.origin[1]);
    [west, south, east, north]
}

fn collect_visible_slots(batch: &Batch, bounds: Option<[f64; 4]>) -> Vec<usize> {
    let rows = batch.rows();
    if let Some(bounds) = bounds {
        let [west, south, east, north] = bounds;
        if let Some(grid) = batch.grid_if_built()
            && let Some(mut near) = grid.candidates(bounds)
        {
            near.reverse();
            near.retain(|&slot| {
                let row = rows.get(slot as usize);
                let b = row.bounds();
                row.is_live() && b[0] <= east && b[2] >= west && b[1] <= north && b[3] >= south
            });
            return near.into_iter().map(|s| s as usize).collect();
        }
        let mut out = Vec::new();
        for (slot, row) in rows.iter().enumerate() {
            let b = row.bounds();
            if row.is_live() && b[0] <= east && b[2] >= west && b[1] <= north && b[3] >= south {
                out.push(slot);
            }
        }
        return out;
    }
    rows.iter().enumerate().filter_map(|(slot, row)| row.is_live().then_some(slot)).collect()
}

/// Device-pixel hit reach from a line's centerline, matching WebGPU's `BatchMesh::follow`.
fn stroke_reach_px(layer: &Layer, ctx: &Ctx, f: Option<&BucketFeature>, tile: &RenderTile, dpr: f64) -> f32 {
    let width = num(&ctx.paint(layer, Paint::LineWidth, f, tile));
    let gap = num(&ctx.paint(layer, Paint::LineGapWidth, f, tile));
    let stroke = Stroke::new([width, gap, 0.0, 0.0], dpr);
    if stroke.outset > 0.0 { (stroke.outset * dpr) as f32 - 0.5 } else { 0.0 }
}

pub(crate) fn draw_batch(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    batch: &Batch,
    place: Placement,
    queries: Option<&mut crate::FeatureIndex>,
) {
    let clip = target.clip;
    let dpr = ctx.transform.pixel_ratio;
    let style = LineStyle::new(layer, ctx, target.counting_fragments());
    let tile = RenderTile { overscaled_z: ctx.transform.zoom.floor().max(0.) as u8, ..dummy_tile() };
    let shared_paint = if style.shared_paint { style.paint(None, &tile) } else { None };
    let shared_dims = style.shared_dims;
    let joints_shared = Joints::shared(layer, ctx, &tile);

    // When stroke dimensions are feature-constant, bound the viewport in CRS units up front so
    // offscreen features are skipped without evaluating paint or tessellating.
    let const_reach = shared_dims.map(|d| {
        let stroke = Stroke::new(d.stroke(), dpr);
        let miter = num(&ctx.layout(layer, Layout::LineMiterLimit, None, &tile)).max(2.0);
        (stroke.outset.abs() * miter + stroke.offset.abs() + stroke.blur.abs() + 2.0) * dpr
    });
    let view_bounds = const_reach.map(|pad_px| view_crs_bounds(clip, &place, pad_px));
    let bare_bounds = view_crs_bounds(clip, &place, 0.0);
    let min_scale = place.to_screen[0].min(place.to_screen[1]);

    let rows = batch.rows();
    let candidates = collect_visible_slots(batch, view_bounds);

    let filter = layer.filter();
    let filter_env = filter.map(|_| ctx.eval_environment(ctx.transform.zoom.floor()));
    let mut shown = (queries.is_some() && filter.is_some()).then(|| Parts::new(vec![false; rows.len()]));

    let num_chunks = batch.logs().len().max(1);
    let shared_hit_reach =
        (queries.is_some() && shared_dims.is_some()).then(|| stroke_reach_px(layer, ctx, None, &tile, dpr));
    let mut reach_chunks: Option<Vec<Reach>> = queries.as_ref().map(|_| match shared_hit_reach {
        Some(r) => vec![Reach::Same(r); num_chunks],
        None => vec![Reach::Each { of: Arc::new(Vec::new()), most: 0.0 }; num_chunks],
    });

    let mut path_pts: Vec<P> = Vec::new();
    let mut screen: Vec<P> = Vec::new();

    for &slot in &candidates {
        let row: &Row = rows.get(slot);
        if let (Some(f), Some(env)) = (filter, &filter_env) {
            if !f.evaluate(&env.context().with_feature(&row.feature().feature)).is_truthy() {
                continue;
            }
            if let Some(shown) = shown.as_mut() {
                *shown.edit(slot) = true;
            }
        }

        // Record hit reach for feature-varying widths even if line-opacity is 0.
        if let Some(chunks) = reach_chunks.as_mut()
            && shared_hit_reach.is_none()
        {
            let r = stroke_reach_px(layer, ctx, Some(row.feature()), &tile, dpr);
            let (chunk, local) = place_in_chunk(slot);
            if let Reach::Each { of, most } = &mut chunks[chunk] {
                let of = Arc::make_mut(of);
                if of.len() <= local {
                    of.resize(local + 1, 0.0);
                }
                of[local] = r;
                *most = most.max(r);
            }
        }

        let Some(lp) = (if style.shared_paint { shared_paint } else { style.paint(Some(row.feature()), &tile) }) else {
            continue;
        };
        let stroke = Stroke::new(lp.stroke(), dpr);
        if !stroke.fits_f32() || stroke.outset <= 0.0 {
            continue;
        }
        if view_bounds.is_none() {
            let pad = ((stroke.outset * 4.0 + stroke.offset.abs() + stroke.blur + 2.0) * dpr) / min_scale;
            let b = row.bounds();
            if b[0] > bare_bounds[2] + pad
                || b[2] < bare_bounds[0] - pad
                || b[1] > bare_bounds[3] + pad
                || b[3] < bare_bounds[1] - pad
            {
                continue;
            }
        }

        let own_joints = joints_shared.is_none().then(|| Joints::new(layer, ctx, Some(row.feature()), &tile));
        let joints = own_joints.as_ref().or(joints_shared.as_ref()).expect("shared or per-feature joints");
        let is_polygon = row.geom_type() == GeomType::Polygon;

        let mut builder = Builder::default();
        for path in row.paths() {
            path_pts.clear();
            path_pts.extend(path.iter().map(|&p| place.place_crs(p)));
            joints.add_line(&mut builder, &path_pts, is_polygon, f64::INFINITY);
        }
        let slice = builder.as_slice();
        if slice.vertices.is_empty() {
            continue;
        }
        screen.clear();
        screen.reserve(slice.vertices.len());
        for v in slice.vertices {
            let [ox, oy] = stroke.extrude(v);
            screen.push([v.pos[0] + ox * dpr, v.pos[1] + oy * dpr]);
        }

        let (outset, inset, blur) = (stroke.outset as f32, stroke.inset as f32, stroke.blur as f32);
        let mut solid = SolidStrip::new(None, lp.c, &stroke);
        for t in slice.triangles() {
            let tri = t.map(|i| screen[i]);
            let sides = t.map(|i| {
                let v = &slice.vertices[i];
                [if v.round() { 1.0 } else { 0.0 }, if v.up() { 1.0 } else { -1.0 }]
            });
            if let Some(solid) = &mut solid {
                solid.push(target, t, (tri, sides), &screen);
            } else {
                raster::triangle(target, None, tri, sides, &mut |&[round, up]| {
                    let alpha = edge_alpha(round, up, outset, inset, blur);
                    (alpha > 0.0).then(|| lp.c.map(|v| v * alpha))
                });
            }
        }
        if let Some(solid) = &mut solid {
            solid.flush(target);
        }
    }

    if let Some(index) = queries {
        index.batch_layer(
            layer,
            clip,
            BatchHits {
                rows: rows.clone(),
                shown,
                grid: Arc::clone(batch.grid()),
                place,
                reach: reach_chunks,
                zoom: ctx.transform.zoom,
            },
        );
    }
}
