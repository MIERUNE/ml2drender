//! Direct CPU rasterization and picking of untiled projected fill batches.
//!
//! Draws from exact `f64` CRS coordinates via [`Placement`] without internal tiling or
//! longitude/latitude round-trips, and without allocating a spatial [`Grid`] when queries are off.
use super::*;
use crate::batch::{Batch, Parts, Placement, Row};
use crate::expression::analysis::Dependencies as D;
use crate::expression::style::Paint;
use crate::query::batch::BatchHits;
#[cfg(simd)]
use crate::render::x4;
use crate::render::{MIN_OPACITY, color};
use std::sync::Arc;

pub(crate) fn validate_batch(layer: &Layer, ctx: &Ctx) -> Result<(), crate::Error> {
    let unsupported = |what: &str| Err(crate::Error::Unsupported(format!("untiled features: {what}")));
    let reads = layer.filter().map_or(D::default(), |f| f.dependencies());
    let known = D::FEATURE_PROPERTIES | D::FEATURE_ID | D::GEOMETRY_TYPE | D::ZOOM | D::GLOBAL_STATE;
    if !known.contains(reads) {
        return unsupported("unsupported filter");
    }
    if layer.paint_properties().is_set(Paint::FillPattern) {
        return unsupported("fill-pattern");
    }
    if rounding(layer).is_some() {
        return unsupported("rounded corners");
    }
    if layer.layout_properties().is_set(ex::style::Layout::FillSortKey) {
        return unsupported("fill-sort-key");
    }
    if ctx.translate(layer, "fill", &dummy_tile()) != [0.; 2] {
        return unsupported("fill-translate");
    }
    Ok(())
}

fn view_crs_bounds(clip: [usize; 4], place: &Placement) -> [f64; 4] {
    let [l, t, r, b] = clip.map(|v| v as f64);
    let corners = [[l, t], [r, t], [r, b], [l, b]].map(|p| place.locate(p));
    let range = |k: usize, sign: f64, origin: f64| {
        let values = corners.map(|c| c[k] * sign);
        let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        [origin + lo, origin + hi]
    };
    let [west, east] = range(0, 1., place.origin[0]);
    let [south, north] = range(1, -1., place.origin[1]);
    [west, south, east, north]
}

fn collect_visible_slots(batch: &Batch, bounds: [f64; 4]) -> Vec<usize> {
    let [west, south, east, north] = bounds;
    let rows = batch.rows();
    // Reuse the spatial grid only if already built; never force its construction on a
    // query-free render.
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
    out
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
    let dummy = dummy_tile();
    let transitioning = ctx.has_paint_transition(layer.index);
    let has_outline_color = !ctx.is_paint_transition_unset(layer.index, Paint::FillOutlineColor)
        && (layer.paint_properties().is_set(Paint::FillOutlineColor)
            || ctx.has_paint_transition_key(layer.index, Paint::FillOutlineColor));
    let constant_opaque = layer.paint(Paint::FillColor).is_constant()
        && layer.paint(Paint::FillOpacity).is_constant()
        && matches!(ctx.paint(layer, Paint::FillColor, None, &dummy), ex::Value::Color(c) if c.premultiplied_rgba()[3] == 1.0)
        && num(&ctx.paint(layer, Paint::FillOpacity, None, &dummy)) == 1.0;
    let antialias = ctx.paint(layer, Paint::FillAntialias, None, &dummy).is_truthy();
    let outline_hidden = constant_opaque && antialias && !has_outline_color;
    let shared_paint = !transitioning
        && layer.paint(Paint::FillColor).is_feature_constant()
        && layer.paint(Paint::FillOpacity).is_feature_constant()
        && (!has_outline_color || layer.paint(Paint::FillOutlineColor).is_feature_constant());
    let shared_values = shared_paint.then(|| {
        let opacity = num(&ctx.paint(layer, Paint::FillOpacity, None, &dummy));
        let fill_color = color(&ctx.paint(layer, Paint::FillColor, None, &dummy), opacity);
        let outline_color =
            has_outline_color.then(|| color(&ctx.paint(layer, Paint::FillOutlineColor, None, &dummy), opacity));
        (opacity, fill_color, outline_color)
    });

    let rows = batch.rows();
    let bounds = view_crs_bounds(clip, &place);
    let candidates = collect_visible_slots(batch, bounds);

    let filter = layer.filter();
    let filter_env = filter.map(|_| ctx.eval_environment(ctx.transform.zoom.floor()));
    let mut shown = (queries.is_some() && filter.is_some()).then(|| Parts::new(vec![false; rows.len()]));

    let mut covered =
        if outline_hidden { raster::BitSet::zeroed(target.w * target.h) } else { raster::BitSet::zeroed(0) };
    let mut outlines: Vec<(usize, raster::Rgba)> = Vec::new();
    let mut points: Vec<[f64; 2]> = Vec::new();
    let mut rings: Vec<usize> = Vec::new();
    let mut earcut = None;
    let mut holes = Vec::new();
    let mut indices = Vec::new();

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
        let (opacity, fill_color, outline_color) = if let Some(values) = shared_values {
            values
        } else {
            let f = row.feature();
            let opacity = num(&ctx.paint(layer, Paint::FillOpacity, Some(f), &dummy));
            let fill_color = color(&ctx.paint(layer, Paint::FillColor, Some(f), &dummy), opacity);
            let outline_color =
                has_outline_color.then(|| color(&ctx.paint(layer, Paint::FillOutlineColor, Some(f), &dummy), opacity));
            (opacity, fill_color, outline_color)
        };
        if opacity <= MIN_OPACITY {
            continue;
        }
        let draws_interior = fill_color[3] > 0.0;
        let outline_rgba = if antialias { outline_color.unwrap_or(fill_color) } else { [0.0; 4] };
        if antialias && outline_rgba[3] > 0.0 {
            outlines.push((slot, outline_rgba));
        }
        if !draws_interior {
            continue;
        }
        let opaque = raster::opaque_pixel(fill_color);
        for area in row.areas() {
            points.clear();
            rings.clear();
            for ring in area.iter().filter(|r| !r.is_empty()) {
                let start = points.len();
                points.extend(ring.iter().map(|&p| place.place_crs(p)));
                rings.push(points.len() - start);
            }
            if points.is_empty() {
                continue;
            }
            let triangles = FillPolygon::triangulate(&points, &rings, &mut earcut, &mut holes, &mut indices);
            for &tri in triangles.as_chunks::<3>().0 {
                let p = [points[tri[0] as usize], points[tri[1] as usize], points[tri[2] as usize]];
                if let Some(px) = opaque {
                    if let Some(setup) = raster::Setup::new(clip, p) {
                        setup.runs(|y, x0, x1| {
                            let row_base = y * target.w;
                            target.cover_run(row_base + x0..row_base + x1, px);
                            if outline_hidden {
                                covered.set_range(row_base + x0..row_base + x1);
                            }
                        });
                    }
                } else {
                    let mut solid = |_: &[f32; 0]| Some(fill_color);
                    cfg_select! {
                        simd => {
                            let c4 = x4::Constant::new(fill_color);
                            x4::triangle(target, None, p, [[]; 3], &mut solid, &mut |_, _| c4.shade());
                        }
                        _ => raster::triangle(target, None, p, [[]; 3], &mut solid),
                    }
                }
            }
        }
    }

    // Separate outline pass after all interiors, matching MapLibre GL JS and `fill::cpu`.
    let mut ring_buf: Vec<[f64; 2]> = Vec::new();
    for (slot, outline_rgba) in outlines {
        let row = rows.get(slot);
        let blender = line_segment::Blender::new(outline_rgba);
        for area in row.areas() {
            for ring in area.iter().filter(|r| r.len() >= 2) {
                ring_buf.clear();
                ring_buf.extend(ring.iter().map(|&p| place.place_crs(p)));
                let open = ring.first() != ring.last();
                if outline_hidden {
                    raster::solid_ring(target, clip, &ring_buf, open, [0; 2], &blender, |_, i, _, _| !covered.get(i));
                } else {
                    raster::solid_ring(target, clip, &ring_buf, open, [0; 2], &blender, |_, _, _, _| true);
                }
            }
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
                reach: None,
                zoom: ctx.transform.zoom,
            },
        );
    }
}
