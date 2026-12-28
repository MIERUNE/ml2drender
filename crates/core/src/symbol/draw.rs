//! Drawing symbol layers (`draw_symbol.ts` + the `symbol_sdf` / `symbol_icon` /
//! `symbol_text_and_icon` shaders): glyph and icon quads rasterized with the GL rules.

use super::crossfade::SymbolFades;
use super::layout::{IconPatch, PlacedSymbol, Resolved, SymbolBucket, int16};
use super::placement::InstancePlacement;
use super::projection::LineProjector;
use super::shaping::{self, ONE_EM, Tex, WritingMode};
use crate::expression::Value;
use crate::image::Filter;
use crate::render::raster::{self, Rgba, Target};
use crate::render::{Ctx, EXTENT, color, num};
use crate::style::Layer;
use crate::tile::{RenderTile, Transform};
use std::rc::Rc;

type P = [f64; 2];

/// Per-quad label-plane placements: one anchor+angle for point labels, or per-quad for line labels.
enum Positions {
    Uniform(P, f64),
    /// A point label on the globe with map pitch alignment. Its translated,
    /// shifted anchor stays in tile coordinates until its corners are projected.
    Tile(P, f64),
    PerQuad(Vec<(P, f64)>),
}

impl Positions {
    #[inline]
    fn get(&self, qi: usize) -> Option<(P, f64)> {
        match self {
            Self::Uniform(p, a) | Self::Tile(p, a) => Some((*p, *a)),
            Self::PerQuad(v) => v.get(qi).copied(),
        }
    }
}

/// One placed symbol to draw: bucket, symbol and where its quads go.
struct Item {
    outgoing: bool,
    opacity: f32,
    bucket: usize,
    symbol: usize,
    sort_key: f64,
    /// Per-quad label-plane point and angle (line labels); otherwise the anchor for all quads.
    positions: Positions,
    /// Tile-space translation (for globe perspective ratio evaluation).
    translation: P,
    /// Per-symbol screen rotation for `rotation-alignment: map` on a globe (varies by longitude/latitude).
    symbol_rotation: f64,
}

/// Fragment paint of a symbol (per feature/section).
#[derive(Clone, Copy)]
struct Paint {
    fill: Rgba,
    halo: Rgba,
    opacity: f32,
    halo_width: f32,
    halo_blur: f32,
}

pub(crate) fn screen_scale(t: &Transform, width: usize, height: usize) -> P {
    if t.warp().is_none() { [width as f64 / t.width, height as f64 / t.height] } else { [t.pixel_ratio; 2] }
}

/// Draw higher zooms first, then top to bottom and left to right on screen.
fn tile_draw_order(transform: &Transform) -> impl Fn(&RenderTile, &RenderTile) -> std::cmp::Ordering {
    // Transform already stores the negative of the camera bearing.
    let (sin, cos) = transform.bearing_rad.sin_cos();
    let rotated = move |tile: &RenderTile| {
        let (x, y) = (tile.canonical.x as f64, tile.canonical.y as f64);
        (cos * x - sin * y, sin * x + cos * y)
    };
    move |a, b| {
        let (ra, rb) = (rotated(a), rotated(b));
        b.overscaled_z.cmp(&a.overscaled_z).then(ra.1.total_cmp(&rb.1)).then(ra.0.total_cmp(&rb.0))
    }
}

/// Drawing and picking sort different subsets of the same buckets. Preserve the input order on ties.
pub(crate) fn sort_bucket_indices(order: &mut [usize], buckets: &[Rc<SymbolBucket>], transform: &Transform) {
    let compare = tile_draw_order(transform);
    crate::sort_usize_by(order, |a, b| compare(&buckets[a].tile, &buckets[b].tile));
}

#[test]
fn adjacent_tiles_follow_screen_order_at_both_bearings() {
    use crate::tile::TileId;
    let tile = |x| RenderTile { overscaled_z: 2, wrap: 0, canonical: TileId { z: 2, x, y: 1 } };
    for bearing in [-45., 0., 45.] {
        let transform = Transform::new([0., 0.], 2., bearing, 512., 512., 1.);
        let compare = tile_draw_order(&transform);
        let screen = |x: f64| transform.world_to_screen([x * 512., 512.]);
        let [x1, y1] = screen(1.);
        let [x2, y2] = screen(2.);
        assert_eq!(compare(&tile(1), &tile(2)), y1.total_cmp(&y2).then(x1.total_cmp(&x2)));
        assert!(compare(&RenderTile { overscaled_z: 3, ..tile(1) }, &tile(2)).is_lt());
    }
}

#[allow(clippy::too_many_arguments)]
/// Collect physical-pixel screen bounding boxes `[x0, y0, x1, y1]` for placed symbol instances
/// in `buckets` matching `include(bucket_idx, instance_idx)`. Uses the exact quad projection of
/// `draw_pass` / `draw_symbol` on a flat Mercator view, padded by 2 px for AA/rounding.
/// Returns `false` if any projected quad coordinate is non-finite.
pub(crate) fn collect_dirty_rects(
    layer: &Layer,
    ctx: &Ctx,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
    (w, h): (usize, usize),
    include: Option<&dyn Fn(usize, usize) -> bool>,
    rects: &mut Vec<[usize; 4]>,
) -> bool {
    let Some(first) = buckets.first() else { return true };
    let res = Resolved::for_view(layer, ctx, &first.tile);
    let order: Vec<usize> = (0..buckets.len()).collect();
    let t = ctx.transform;
    let ss = screen_scale(t, w, h);
    for is_text in [false, true] {
        if buckets.iter().all(|b| (if is_text { &b.text } else { &b.icon }).is_empty()) {
            continue;
        }
        let (items, _) =
            collect_pass_items(layer, ctx, 0.0, &res, buckets, placements, &order, is_text, include, false);
        for item in &items {
            let bucket = &buckets[item.bucket];
            let symbols = if is_text { &bucket.text } else { &bucket.icon };
            let sym = &symbols[item.symbol];
            let size_data = if is_text { &bucket.text_size } else { &bucket.icon_size };
            let size = size_data.shader_size(t.zoom, sym.size) as f32 as f64;
            let font_scale = if is_text { size / 24.0 } else { size };
            let uniform_sincos = match item.positions {
                Positions::Uniform(_, ga) => Some((ga + item.symbol_rotation).sin_cos()),
                _ => None,
            };
            let patches = bucket.quads.patches(sym.quads);
            let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for (qi, q) in bucket.quads(sym).iter().enumerate() {
                let Some((pos, glyph_angle)) = item.positions.get(qi) else { continue };
                let patch = patches.map_or_else(|| IconPatch::full(&q.tex), |p| p[qi]);
                let mfs =
                    [patch.min_font_scale[0] as f64 * (1.0 / 256.0), patch.min_font_scale[1] as f64 * (1.0 / 256.0)];
                let scale = [mfs[0].max(font_scale), mfs[1].max(font_scale)];
                let (tl, br) = (patch.pixel_offset_tl, patch.pixel_offset_br);
                let (sin, cos) = uniform_sincos.unwrap_or_else(|| (glyph_angle + item.symbol_rotation).sin_cos());
                for (ci, px) in [(0, tl), (1, [br[0], tl[1]]), (2, [tl[0], br[1]]), (3, br)] {
                    let o = q.corners[ci];
                    let off = [o[0] as f64 * (1.0 / 32.0), o[1] as f64 * (1.0 / 32.0)];
                    let v = [
                        off[0] * scale[0] + px[0] as f64 * (1.0 / 16.0),
                        off[1] * scale[1] + px[1] as f64 * (1.0 / 16.0),
                    ];
                    let r = [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos];
                    let sx = (pos[0] + r[0]) * ss[0];
                    let sy = (pos[1] + r[1]) * ss[1];
                    if !(sx.is_finite() && sy.is_finite()) {
                        return false;
                    }
                    x0 = x0.min(sx);
                    y0 = y0.min(sy);
                    x1 = x1.max(sx);
                    y1 = y1.max(sy);
                }
            }
            if x0 <= x1 && y0 <= y1 {
                let rx0 = (x0 - 2.0).floor().clamp(0.0, w as f64) as usize;
                let ry0 = (y0 - 2.0).floor().clamp(0.0, h as f64) as usize;
                let rx1 = (x1 + 2.0).ceil().clamp(0.0, w as f64) as usize;
                let ry1 = (y1 + 2.0).ceil().clamp(0.0, h as f64) as usize;
                if rx0 < rx1 && ry0 < ry1 {
                    rects.push([rx0, ry0, rx1, ry1]);
                }
            }
        }
    }
    true
}

pub fn draw_symbol_layer(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    placement_margin: f64,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
    #[cfg(feature = "scene-capture")] scene: Option<&mut crate::Scene>,
) {
    let Some(first) = buckets.first() else { return };
    let res = Resolved::for_view(layer, ctx, &first.tile);
    let constant_or = |name: crate::expression::style::Paint, default: f64| {
        let p = layer.paint(name);
        if !ctx.has_paint_transition(layer.index) && p.is_feature_constant() {
            num(&ctx.paint(layer, name, None, &first.tile))
        } else {
            default
        }
    };
    let mut order: Vec<usize> = (0..buckets.len()).collect();
    sort_bucket_indices(&mut order, buckets, ctx.transform);
    if constant_or(crate::expression::style::Paint::IconOpacity, 1.0) != 0.0 {
        draw_pass(
            target,
            layer,
            ctx,
            placement_margin,
            &res,
            buckets,
            placements,
            &order,
            false,
            #[cfg(feature = "scene-capture")]
            None,
        );
    }
    #[cfg(feature = "scene-capture")]
    if ctx.cells.is_some() {
        if let Some(scene) = scene {
            capture_cells(layer, ctx, buckets, placements, &order, scene);
        }
        return;
    }
    if constant_or(crate::expression::style::Paint::TextOpacity, 1.0) != 0.0 {
        draw_pass(
            target,
            layer,
            ctx,
            placement_margin,
            &res,
            buckets,
            placements,
            &order,
            true,
            #[cfg(feature = "scene-capture")]
            scene,
        );
    }
}

/// Hands over the labels placed in character cells.
#[cfg(feature = "scene-capture")]
fn capture_cells(
    layer: &Layer,
    ctx: &Ctx,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
    order: &[usize],
    scene: &mut crate::Scene,
) {
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(ctx.transform.zoom).with_image_lookup(&lookup);
    let mut pass = PassPaint::new(layer, true, ctx, &buckets[0], &env);
    for &bi in order {
        let bucket = &buckets[bi];
        for (inst, p) in bucket.instances.iter().zip(&placements[bi]) {
            let (Some(text), Some(cell), false) = (&inst.cells, p.cell, p.outgoing[0]) else { continue };
            let Some(&symbol) = inst.text.iter().flatten().next() else { continue };
            let paint = paint_for(&mut pass, ctx, bucket, &bucket.text[symbol], 0, true);
            let alpha = paint.opacity.clamp(0.0, 1.0);
            let color = crate::scene::rgba8(paint.fill.map(|v| v * alpha));
            if color[3] == 0 {
                continue;
            }
            let halo = (paint.halo_width > 0.0 && paint.halo[3] > 0.0)
                .then(|| crate::scene::rgba8(paint.halo.map(|v| v * alpha)));
            let justify = text.justify.unwrap_or_else(|| {
                let anchor = p.variable.as_ref().map_or("center", |v| v.anchor.as_str());
                shaping::justification(shaping::anchor_justification(anchor))
            });
            let (layer_id, text) = (layer.index, text.clone());
            scene.items.push(crate::SceneItem::CellLabel { layer_id, cell, text, justify, color, halo });
        }
    }
}

// Keep the stable sort independent of the caller's inclusion predicate. Otherwise each
// instantiation of collect_pass_items brings its own sort into the Wasm binary.
fn sort_items(items: &mut [Item]) {
    items.sort_by(|a, b| a.sort_key.partial_cmp(&b.sort_key).unwrap_or(std::cmp::Ordering::Equal));
}

#[allow(clippy::too_many_arguments)]
fn collect_pass_items(
    layer: &Layer,
    ctx: &Ctx,
    placement_margin: f64,
    res: &Resolved,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
    order: &[usize],
    is_text: bool,
    include: Option<&dyn Fn(usize, usize) -> bool>,
    ordered: bool,
) -> (Vec<Item>, bool) {
    let t = ctx.transform;
    let prefix = if is_text { "text" } else { "icon" };
    let rotation_alignment = if is_text { &res.text_rotation_alignment } else { &res.icon_rotation_alignment };
    let rotate_with_map = rotation_alignment == "map";
    let pitch_with_map = if is_text { res.text_pitch_alignment == "map" } else { res.icon_pitch_alignment == "map" };
    let along_line = rotation_alignment != "viewport" && res.placement != "point";
    let has_variable = !res.text_along_line()
        && ["text-variable-anchor", "text-variable-anchor-offset"].iter().any(|k| layer.layout_properties().is_set(*k));
    // Layer-level layout values are evaluated at the map zoom (bucket values at the tile zoom).
    let lay_now = |n: crate::expression::style::Layout| layer.layout(n).evaluate(&ctx.eval_context(t.zoom));
    let has_icon_text_fit =
        lay_now(crate::expression::style::Layout::IconTextFit).as_str().is_some_and(|s| s != "none");
    let keep_upright = {
        use crate::expression::style::Layout as K;
        let key = if is_text { K::TextKeepUpright } else { K::IconKeepUpright };
        layer.layout(key).evaluate(&ctx.eval_context(t.zoom)).is_truthy()
    };
    let has_sort_key = !layer.layout(crate::expression::style::Layout::SymbolSortKey).is_constant();
    let globe_warp = t.warp().filter(|w| w.is_globe());
    let mut sort_by_key = false;
    // Screen angle of the tile x axis (`u_rotate_symbol` / rotate-with-map label planes).
    let map_angle = t.bearing_rad;
    let mut items: Vec<Item> = Vec::new();
    let mut selected: Vec<(usize, usize)> = Vec::new();
    for &bi in order {
        let bucket = &buckets[bi];
        let symbols = if is_text { &bucket.text } else { &bucket.icon };
        if symbols.is_empty() {
            continue;
        }
        // When filtering to a subset (e.g. dirty-rect collection for a few moved pins),
        // skip untouched buckets entirely and avoid allocating a full-bucket `owner` table
        // on point layers.
        selected.clear();
        let mut owner: Vec<usize> = Vec::new();
        let sparse = include.is_some() && !along_line;
        if let Some(include) = include {
            let mut any = false;
            for (ii, inst) in bucket.instances.iter().enumerate() {
                if !include(bi, ii) {
                    continue;
                }
                any = true;
                let p = &placements[bi][ii];
                let horizontal_hidden = p.orientation == Some(WritingMode::Vertical);
                let vertical_hidden =
                    matches!(p.orientation, Some(WritingMode::Horizontal | WritingMode::HorizontalOnly));
                if sparse {
                    if is_text {
                        let used = p.variable.as_ref().map(|v| {
                            match (p.orientation, shaping::anchor_justification(&v.anchor)) {
                                (Some(WritingMode::Vertical), _) => inst.vertical_text,
                                (_, "right") => inst.text[0],
                                (_, "center") => inst.text[1],
                                _ => inst.text[2],
                            }
                        });
                        let in_use = |s: usize| !has_variable || matches!(used, Some(None)) || used == Some(Some(s));
                        let [a, b, c] = inst.text;
                        for s in [a, b.filter(|_| b != a), c.filter(|_| c != a && c != b)].into_iter().flatten() {
                            if p.text && !horizontal_hidden && in_use(s) {
                                selected.push((s, ii));
                            }
                        }
                        if let Some(s) = inst.vertical_text
                            && p.text
                            && !vertical_hidden
                            && in_use(s)
                        {
                            selected.push((s, ii));
                        }
                    } else {
                        let use_horizontal = !(has_icon_text_fit && inst.vertical_icon.is_some() && horizontal_hidden);
                        if let Some(s) = inst.icon
                            && p.icon
                            && use_horizontal
                        {
                            selected.push((s, ii));
                        }
                        if let Some(s) = inst.vertical_icon
                            && p.icon
                            && !use_horizontal
                        {
                            selected.push((s, ii));
                        }
                    }
                } else {
                    if owner.is_empty() {
                        owner.resize(symbols.len(), 0);
                    }
                    if is_text {
                        let used = p.variable.as_ref().map(|v| {
                            match (p.orientation, shaping::anchor_justification(&v.anchor)) {
                                (Some(WritingMode::Vertical), _) => inst.vertical_text,
                                (_, "right") => inst.text[0],
                                (_, "center") => inst.text[1],
                                _ => inst.text[2],
                            }
                        });
                        let in_use = |s: usize| !has_variable || matches!(used, Some(None)) || used == Some(Some(s));
                        for s in inst.text.iter().flatten() {
                            let visible = p.text && !horizontal_hidden && in_use(*s);
                            if visible || owner[*s] != 0 {
                                owner[*s] = ii + 1;
                            }
                        }
                        if let Some(s) = inst.vertical_text {
                            owner[s] = if p.text && !vertical_hidden && in_use(s) { ii + 1 } else { 0 };
                        }
                    } else {
                        let use_horizontal = !(has_icon_text_fit && inst.vertical_icon.is_some() && horizontal_hidden);
                        if let Some(s) = inst.icon {
                            owner[s] = if p.icon && use_horizontal { ii + 1 } else { 0 };
                        }
                        if let Some(s) = inst.vertical_icon {
                            owner[s] = if p.icon && !use_horizontal { ii + 1 } else { 0 };
                        }
                    }
                }
            }
            if !any || (sparse && selected.is_empty()) {
                continue;
            }
        }
        let tile = bucket.tile;
        let to_tile = EXTENT / ctx.tile_px(&tile);
        // GL JS copies the shifted text anchor to the fitted icon. Its quad still
        // uses the icon's own rotation alignment.
        let update_text_fit_icon = !is_text && has_variable && has_icon_text_fit && !bucket.text.is_empty();
        let anchor_prefix = if update_text_fit_icon { "text" } else { prefix };
        let tr = ctx.translate(layer, anchor_prefix, &tile);
        let translation = [tr[0] * to_tile, tr[1] * to_tile];
        let to_world = ctx.tile_to_world(&tile);
        let globe_dist_ratio = |tile_pt: P| -> f64 {
            match globe_warp {
                Some(w) => {
                    let wp = to_world(tile_pt);
                    w.globe_perspective_scale([wp[0] / t.world_size, wp[1] / t.world_size])
                }
                None => 1.0,
            }
        };
        let projector = LineProjector::new_with_pitch(ctx, bucket, translation, pitch_with_map && along_line);
        let size_data = if is_text { &bucket.text_size } else { &bucket.icon_size };
        let text_size = &bucket.text_size;
        if include.is_none() {
            // Keep only visible owners. One-based indices leave zero for a hidden symbol.
            owner.resize(symbols.len(), 0);
            for (ii, inst) in bucket.instances.iter().enumerate() {
                let p = &placements[bi][ii];
                let horizontal_hidden = p.orientation == Some(WritingMode::Vertical);
                let vertical_hidden =
                    matches!(p.orientation, Some(WritingMode::Horizontal | WritingMode::HorizontalOnly));
                if is_text {
                    // `markUsedJustification`: the shaping of the placed anchor's justification (or
                    // the vertical one); without such a shaping every shaping stays in use.
                    let used =
                        p.variable.as_ref().map(|v| match (p.orientation, shaping::anchor_justification(&v.anchor)) {
                            (Some(WritingMode::Vertical), _) => inst.vertical_text,
                            (_, "right") => inst.text[0],
                            (_, "center") => inst.text[1],
                            _ => inst.text[2],
                        });
                    let in_use = |s: usize| !has_variable || matches!(used, Some(None)) || used == Some(Some(s));
                    for s in inst.text.iter().flatten() {
                        let visible = p.text && !horizontal_hidden && in_use(*s);
                        if visible || owner[*s] != 0 {
                            owner[*s] = ii + 1;
                        }
                    }
                    if let Some(s) = inst.vertical_text {
                        owner[s] = if p.text && !vertical_hidden && in_use(s) { ii + 1 } else { 0 };
                    }
                } else {
                    let use_horizontal = !(has_icon_text_fit && inst.vertical_icon.is_some() && horizontal_hidden);
                    if let Some(s) = inst.icon {
                        owner[s] = if p.icon && use_horizontal { ii + 1 } else { 0 };
                    }
                    if let Some(s) = inst.vertical_icon {
                        owner[s] = if p.icon && !use_horizontal { ii + 1 } else { 0 };
                    }
                }
            }
        }
        // `updateLineLabels`: in symbol order, a horizontal label too steep for its line hands
        // over to the vertical one that follows it.
        let mut line_positions: Vec<Option<Vec<(P, f64)>>> = vec![None; if along_line { symbols.len() } else { 0 }];
        if along_line {
            let mut use_vertical = false;
            let rotate_to_line = res.text_rotation_alignment == "map";
            // Cull anchors against the placement view, even when the framebuffer
            // omits its margin. A long label can still reach into the output.
            let buf = 256.0 / t.pixel_ratio + placement_margin;
            for (si, sym) in symbols.iter().enumerate() {
                let visible = owner[si] != 0;
                if !visible || (sym.writing_mode == WritingMode::Vertical && !use_vertical) {
                    continue;
                }
                use_vertical = false;
                let a = projector.screen_of(projector.project([int16(sym.anchor[0]), int16(sym.anchor[1])]));
                if !a[0].is_finite() || a[0] < -buf || a[0] > t.width + buf || a[1] < -buf || a[1] > t.height + buf {
                    continue;
                }
                let persp = if let Some(w) = globe_warp {
                    let wp = to_world([int16(sym.anchor[0]) + translation[0], int16(sym.anchor[1]) + translation[1]]);
                    let (dr, _, corr) = w.globe_perspective_info([wp[0] / t.world_size, wp[1] / t.world_size]);
                    let pr = (0.5 + 0.5 * dr).clamp(0.0, 4.0);
                    if pitch_with_map { corr / pr } else { pr }
                } else {
                    1.0
                };
                let size = size_data.for_feature(t.zoom, sym.size) * persp;
                match projector.place_symbol(sym, size, keep_upright, rotate_to_line) {
                    super::projection::LinePlacement::Placed(p) => line_positions[si] = Some(p),
                    super::projection::LinePlacement::UseVertical => use_vertical = true,
                    super::projection::LinePlacement::Hidden => {}
                }
            }
        }
        let sorted = (ordered && !sparse && bucket.sort_features_by_y)
            .then(|| super::placement::sorted_symbol_indexes(bucket, map_angle));
        let natural = if sparse || sorted.is_some() { 0..0 } else { 0..symbols.len() };
        let ordered_iter = sorted.iter().flat_map(|order| order.iter()).flat_map(|&ii| {
            let inst = &bucket.instances[ii];
            let indices = if is_text {
                // Several justifications may point to the same horizontal symbol.
                let [a, b, c] = inst.text;
                [a, b.filter(|_| b != a), c.filter(|_| c != a && c != b), inst.vertical_text]
            } else {
                [inst.icon, inst.vertical_icon, None, None]
            };
            indices.into_iter().flatten()
        });
        let dense_iter = natural.chain(ordered_iter).filter_map(|si| owner[si].checked_sub(1).map(|ii| (si, ii)));
        for (si, ii) in selected.iter().copied().chain(dense_iter) {
            let sym = &symbols[si];
            let inst = &bucket.instances[ii];
            let placement = &placements[bi][ii];
            let mut symbol_rotation = if rotate_with_map && !along_line { map_angle } else { 0.0 };
            let positions = if along_line {
                match line_positions[si].take() {
                    Some(p) => Positions::PerQuad(p),
                    None => continue,
                }
            } else {
                let pitched = globe_warp.filter(|_| pitch_with_map);
                let base = if pitched.is_some() {
                    [sym.anchor[0] + translation[0], sym.anchor[1] + translation[1]]
                } else {
                    projector.project(sym.anchor)
                };
                let map_aligned_angle = if globe_warp.is_some() && !pitch_with_map {
                    let east = projector.project([sym.anchor[0] + 1.0, sym.anchor[1]]);
                    (east[1] - base[1]).atan2(east[0] - base[0])
                } else {
                    map_angle
                };
                if rotate_with_map {
                    symbol_rotation = map_aligned_angle;
                }
                let shift_source = if is_text {
                    has_variable.then_some(placement.variable.as_ref())
                } else if update_text_fit_icon {
                    Some(placement.variable.as_ref())
                } else {
                    None
                };
                // Vertical point labels are turned a quarter (`addDynamicAttributes`).
                let vertical_angle = |vertical: bool| {
                    if bucket.allow_vertical_placement && vertical { std::f64::consts::FRAC_PI_2 } else { 0.0 }
                };
                let (point, glyph_angle) = match shift_source {
                    Some(None) => continue,
                    Some(Some(v)) => {
                        let a_tile = [int16(sym.anchor[0]), int16(sym.anchor[1])];
                        let t_anchor = [a_tile[0] + translation[0], a_tile[1] + translation[1]];
                        let dr = globe_dist_ratio(t_anchor);
                        let persp = if globe_warp.is_some() { (0.5 + 0.5 * dr).clamp(0.0, 4.0) } else { 1.0 };
                        let render_size = text_size.for_feature(
                            t.zoom,
                            inst.text
                                .iter()
                                .flatten()
                                .next()
                                .or(inst.vertical_text.as_ref())
                                .map_or(sym.size, |&s| bucket.text[s].size),
                        ) * persp
                            / ONE_EM;
                        let (h, vv) = shaping::anchor_alignment(&v.anchor);
                        let shift = [
                            (-(h - 0.5) * v.width / v.text_box_scale + v.text_offset[0]) * render_size,
                            (-(vv - 0.5) * v.height / v.text_box_scale + v.text_offset[1]) * render_size,
                        ];
                        let point = if let Some(warp) = pitched {
                            let wp = to_world(t_anchor);
                            let corr = warp.globe_pitched_correction([wp[0] / t.world_size, wp[1] / t.world_size]);
                            let px_to_tile = EXTENT / (512.0 * 2f64.powf(t.zoom - tile.overscaled_z as f64));
                            let mut tshift = [shift[0] * px_to_tile * corr, shift[1] * px_to_tile * corr];
                            if res.text_rotation_alignment != "map" {
                                tshift = rotate(tshift, -t.bearing_rad);
                            }
                            [t_anchor[0] + tshift[0], t_anchor[1] + tshift[1]]
                        } else {
                            let shift = if res.text_rotation_alignment == "map" {
                                rotate(shift, map_aligned_angle)
                            } else {
                                shift
                            };
                            let base = projector.project(a_tile);
                            [base[0] + shift[0], base[1] + shift[1]]
                        };
                        (point, vertical_angle(placement.orientation == Some(WritingMode::Vertical)))
                    }
                    None => (base, vertical_angle(sym.writing_mode == WritingMode::Vertical)),
                };
                if pitched.is_some() {
                    Positions::Tile(point, glyph_angle)
                } else {
                    Positions::Uniform(point, glyph_angle)
                }
            };
            let sort_key = bucket.features[sym.feature].sort_key.unwrap_or(0.0);
            if has_sort_key && bucket.can_overlap {
                sort_by_key = true;
            }
            let opacity = placement.fade.map_or(1., |a| a[usize::from(!is_text)]);
            items.push(Item {
                outgoing: placement.outgoing[usize::from(!is_text)],
                opacity,
                bucket: bi,
                symbol: si,
                sort_key,
                positions,
                translation,
                symbol_rotation,
            });
        }
    }
    if ordered && sort_by_key {
        sort_items(&mut items);
    }
    (items, sort_by_key)
}

#[allow(clippy::too_many_arguments)]
fn draw_pass(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    placement_margin: f64,
    res: &Resolved,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
    order: &[usize],
    is_text: bool,
    #[cfg(feature = "scene-capture")] scene: Option<&mut crate::Scene>,
) {
    let t = ctx.transform;
    let rotation_alignment = if is_text { &res.text_rotation_alignment } else { &res.icon_rotation_alignment };
    let rotate_with_map = rotation_alignment == "map";
    let pitch_with_map = if is_text { res.text_pitch_alignment == "map" } else { res.icon_pitch_alignment == "map" };
    #[cfg(feature = "scene-capture")]
    let has_variable = !res.text_along_line()
        && ["text-variable-anchor", "text-variable-anchor-offset"].iter().any(|k| layer.layout_properties().is_set(*k));
    let lay_now = |n: crate::expression::style::Layout| layer.layout(n).evaluate(&ctx.eval_context(t.zoom));
    let is_offset = layer.layout_properties().is_set(crate::expression::style::Layout::IconOffset);
    let (items, sort_by_key) =
        collect_pass_items(layer, ctx, placement_margin, res, buckets, placements, order, is_text, None, true);

    #[cfg(feature = "scene-capture")]
    if is_text && let Some(scene) = scene {
        let label_layout = |bucket: &SymbolBucket, fi: usize| {
            use crate::expression::style::Layout;
            // Placement already shifted variable anchors and positioned line glyphs.
            if has_variable || res.text_along_line() {
                return crate::scene::LabelLayout::default();
            }
            let get = |key: Layout| ctx.layout(layer, key, Some(&bucket.features[fi].f), &bucket.tile);
            let anchor = get(Layout::TextAnchor);
            let (h, v) = shaping::anchor_alignment(anchor.as_str().unwrap_or("center"));
            crate::scene::LabelLayout { align: [h, v], offset_em: crate::render::num2(&get(Layout::TextOffset)) }
        };
        let names = ctx.images.names();
        let lookup = |name: &str| names.contains(name);
        let env = ctx.eval_environment(t.zoom).with_image_lookup(&lookup);
        let mut pass = PassPaint::new(layer, true, ctx, &buckets[0], &env);
        let ss = screen_scale(t, target.w, target.h);
        for item in &items {
            if item.outgoing || item.opacity <= 0.01 {
                continue;
            }
            let bucket = &buckets[item.bucket];
            let sym = &bucket.text[item.symbol];
            let text = &bucket.features[sym.feature].text;
            if text.is_empty() {
                continue;
            }
            let anchor = match &item.positions {
                Positions::Uniform(pt, _) => [pt[0] * ss[0], pt[1] * ss[1]],
                Positions::Tile(pt, _) => {
                    let w = ctx.tile_to_world(&bucket.tile)(*pt);
                    t.world_to_screen(w)
                }
                Positions::PerQuad(pts) => {
                    let Some(&(pt, _)) = pts.get(pts.len() / 2) else { continue };
                    [pt[0] * ss[0], pt[1] * ss[1]]
                }
            };
            let paint = paint_for(&mut pass, ctx, bucket, sym, 0, true);
            let alpha = (paint.opacity * item.opacity).clamp(0.0, 1.0);
            if alpha <= 0.01 {
                continue;
            }
            let fill = [paint.fill[0] * alpha, paint.fill[1] * alpha, paint.fill[2] * alpha, paint.fill[3] * alpha];
            let halo = (paint.halo_width > 0.0 && paint.halo[3] > 0.0).then(|| {
                crate::scene::rgba8([
                    paint.halo[0] * alpha,
                    paint.halo[1] * alpha,
                    paint.halo[2] * alpha,
                    paint.halo[3] * alpha,
                ])
            });
            scene.push_label(
                layer.index,
                text.to_string(),
                anchor,
                label_layout(bucket, sym.feature),
                crate::scene::rgba8(fill),
                halo,
                item.sort_key,
            );
        }
        // Emit labels that had no PBF/local glyphs (e.g. emoji expressions in terminal styles).
        for &bi in order {
            let bucket = &buckets[bi];
            if bucket.fallback_labels.is_empty() {
                continue;
            }
            let to_world = ctx.tile_to_world(&bucket.tile);
            let tr = ctx.translate(layer, "text", &bucket.tile);
            for &(tile_pt, fi) in &bucket.fallback_labels {
                let feature = &bucket.features[fi];
                if feature.text.is_empty() {
                    continue;
                }
                let w = to_world(tile_pt);
                let Some(anchor) = t.on_map([w[0] + tr[0], w[1] + tr[1]]) else { continue };
                let color_v =
                    ctx.paint(layer, crate::expression::style::Paint::TextColor, Some(&feature.f), &bucket.tile);
                let opacity = num(&ctx.paint(
                    layer,
                    crate::expression::style::Paint::TextOpacity,
                    Some(&feature.f),
                    &bucket.tile,
                ));
                if opacity <= 0.01 {
                    continue;
                }
                let fill = color(&color_v, opacity);
                let halo_w = num(&ctx.paint(
                    layer,
                    crate::expression::style::Paint::TextHaloWidth,
                    Some(&feature.f),
                    &bucket.tile,
                ));
                let halo = (halo_w > 0.0).then(|| {
                    let hc = ctx.paint(
                        layer,
                        crate::expression::style::Paint::TextHaloColor,
                        Some(&feature.f),
                        &bucket.tile,
                    );
                    crate::scene::rgba8(color(&hc, opacity))
                });
                scene.push_label(
                    layer.index,
                    feature.text.to_string(),
                    anchor,
                    label_layout(bucket, fi),
                    crate::scene::rgba8(fill),
                    halo,
                    feature.sort_key.unwrap_or(0.0),
                );
            }
        }
        // The consumer draws the captured text. Glyphs in the frame would show through around it.
        return;
    }

    if items.is_empty() {
        return;
    }
    let mut fades = (!buckets.iter().any(|b| b.can_overlap)
        && [true, false]
            .into_iter()
            .all(|out| items.iter().any(|i| i.outgoing == out && i.opacity > 0. && i.opacity < 1.)))
    .then(|| SymbolFades::new(target.w, target.h, is_text || buckets.iter().any(|b| b.sdf_icons)));
    let names = ctx.images.names();
    let lookup = |name: &str| names.contains(name);
    let env = ctx.eval_environment(t.zoom).with_image_lookup(&lookup);
    let mut pass = PassPaint::new(layer, is_text, ctx, &buckets[0], &env);
    let halo_const = pass.halo_const;
    let letter_spacing =
        if is_text && layer.layout(crate::expression::style::Layout::TextLetterSpacing).is_feature_constant() {
            num(&lay_now(crate::expression::style::Layout::TextLetterSpacing))
        } else {
            0.0
        };
    let glyph_overlap = letter_spacing * ONE_EM < 0.0 || halo_const.unwrap_or(f64::INFINITY) > 1.0;
    let icon_size_const = if layer.layout(crate::expression::style::Layout::IconSize).is_feature_constant() {
        num(&lay_now(crate::expression::style::Layout::IconSize))
    } else {
        0.0
    };

    // GL projects CSS coordinates into the integer drawing buffer. At
    // fractional DPR the effective x and y scales can differ. Keep the
    // requested DPR for shader parameters such as SDF smoothing.
    let screen_scale = screen_scale(t, target.w, target.h);

    // For animated symbols, find blocks touched by both directions
    // before shading. Most quads can still use the normal SIMD path.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let k = crate::render::x4::K::new();
    loop {
        let survey = fades.as_ref().is_some_and(|f| f.survey);
        // Each tile is drawn (halo pass, then fill pass) before the next; with sort keys the
        // segments of all tiles interleave.
        let mut i = 0;
        while i < items.len() {
            let mut j = i + 1;
            while j < items.len() && items[j].bucket == items[i].bucket && !sort_by_key {
                j += 1;
            }
            if sort_by_key {
                while j < items.len() && items[j].bucket == items[i].bucket && items[j].sort_key == items[i].sort_key {
                    j += 1;
                }
            }
            let bucket = &buckets[items[i].bucket];
            let is_sdf = is_text || bucket.sdf_icons;
            let has_halo = is_sdf && halo_const.unwrap_or(1.0) != 0.0;
            let icon_linear = is_sdf || icon_size_const != 1.0 || bucket.icons_need_linear || pitch_with_map;
            let size_data = if is_text { &bucket.text_size } else { &bucket.icon_size };
            // Glyphs are always LINEAR; images inside text only when transformed or sized by zoom.
            let zoom_sized =
                matches!(size_data, super::layout::SizeData::Camera { .. } | super::layout::SizeData::Composite { .. });
            let filter = if is_text {
                if pitch_with_map || zoom_sized { Filter::Linear } else { Filter::Nearest }
            } else if icon_linear {
                Filter::Linear
            } else {
                Filter::Nearest
            };

            let mode = Mode { halo: has_halo, plain: true, is_text, filter };
            for m in mode.passes(glyph_overlap || bucket.has_cursive_text) {
                // The pass fixes paint, gamma and mode. Scale and fade opacity
                // can still vary between adjacent symbols.
                let mut fixed_params = None;
                for item in &items[i..j] {
                    if survey && (item.opacity <= 0. || item.opacity >= 1.) {
                        continue;
                    }
                    let symbols = if is_text { &bucket.text } else { &bucket.icon };
                    let sym = &symbols[item.symbol];
                    draw_symbol(
                        target,
                        fades.as_mut(),
                        &mut pass,
                        &mut fixed_params,
                        ctx,
                        bucket,
                        sym,
                        item,
                        size_data,
                        rotate_with_map,
                        pitch_with_map,
                        is_offset,
                        screen_scale,
                        &m,
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        &k,
                    );
                }
            }
            i = j;
        }
        match &mut fades {
            Some(f) if f.survey => f.finish_survey(),
            _ => break,
        }
    }
}

struct Mode {
    halo: bool,
    plain: bool,
    is_text: bool,
    filter: Filter,
}

impl Mode {
    /// Overlapping glyphs need all halos behind all fills. SDF icons always
    /// composite their own halo and fill together, in symbol order.
    fn passes(self, overlap: bool) -> impl Iterator<Item = Self> {
        let split = self.is_text && self.halo && overlap;
        let halo = split.then_some(Self { plain: false, ..self });
        halo.into_iter().chain(std::iter::once(Self { halo: self.halo && !split, ..self }))
    }
}

fn rotate(v: P, a: f64) -> P {
    let (s, c) = a.sin_cos();
    [v[0] * c - v[1] * s, v[0] * s + v[1] * c]
}

/// Color, halo color, opacity, halo width and halo blur for one icon or text pass.
/// All buckets use the same display zoom. Keep feature-dependent values local
/// to each symbol and apply formatted text overrides per section.
#[allow(clippy::large_enum_variant)]
enum PassPaintKind<'a, 'env> {
    Fixed(Paint),
    Direct { layer: &'a Layer, keys: [crate::expression::style::Paint; 5] },
    Scan(crate::render::PaintScan<'env>),
}

struct PassPaint<'a, 'env> {
    halo_const: Option<f64>,
    kind: PassPaintKind<'a, 'env>,
}

impl<'a: 'env, 'env> PassPaint<'a, 'env> {
    fn new(
        layer: &'a Layer,
        is_text: bool,
        ctx: &Ctx<'env>,
        bucket: &SymbolBucket,
        env: &crate::expression::Environment<'env>,
    ) -> Self {
        use crate::expression::style::Paint as PaintKey;
        let (slot, keys) = if is_text {
            (
                &layer.text_paint_plan,
                [
                    PaintKey::TextColor,
                    PaintKey::TextHaloColor,
                    PaintKey::TextOpacity,
                    PaintKey::TextHaloWidth,
                    PaintKey::TextHaloBlur,
                ],
            )
        } else {
            (
                &layer.icon_paint_plan,
                [
                    PaintKey::IconColor,
                    PaintKey::IconHaloColor,
                    PaintKey::IconOpacity,
                    PaintKey::IconHaloWidth,
                    PaintKey::IconHaloBlur,
                ],
            )
        };
        let props = keys.map(|k| layer.paint(k));
        if ctx.has_paint_transition(layer.index) {
            Self { halo_const: None, kind: PassPaintKind::Direct { layer, keys } }
        } else if props.iter().all(|p| p.is_feature_constant()) {
            let fixed = props.map(|p| ctx.eval(p, None, &bucket.tile, ctx.transform.zoom));
            let halo_const = Some(num(&fixed[3]));
            Self { halo_const, kind: PassPaintKind::Fixed(Paint::from_row(&fixed)) }
        } else {
            let halo_const = props[3]
                .is_feature_constant()
                .then(|| num(&ctx.eval(props[3], None, &bucket.tile, ctx.transform.zoom)));
            let plan = slot.get_or_init(|| Rc::new(layer.property_plan(keys)));
            Self { halo_const, kind: PassPaintKind::Scan(crate::render::PaintScan::new(ctx, layer, plan, env)) }
        }
    }
}

fn paint_for(
    pass: &mut PassPaint<'_, '_>,
    ctx: &Ctx,
    bucket: &SymbolBucket,
    sym: &PlacedSymbol,
    section: usize,
    is_text: bool,
) -> Paint {
    let feature = &bucket.features[sym.feature];
    let mut paint = match &mut pass.kind {
        PassPaintKind::Fixed(fixed) => *fixed,
        PassPaintKind::Direct { layer, keys } => {
            Paint::from_row(&keys.map(|k| ctx.paint(layer, k, Some(&feature.f), &bucket.tile)))
        }
        PassPaintKind::Scan(scan) => Paint::from_row(scan.evaluate(&feature.f)),
    };
    if is_text && let Some(Some(c)) = feature.text_colors.get(section) {
        paint.fill = crate::render::rgba_from_color(c, 1.0);
    }
    paint
}

impl Paint {
    fn from_row(row: &[Value]) -> Self {
        Self {
            fill: color(&row[0], 1.0),
            halo: color(&row[1], 1.0),
            opacity: num(&row[2]) as f32,
            halo_width: num(&row[3]) as f32,
            halo_blur: num(&row[4]) as f32,
        }
    }
}

/// Bilinear SDF sample. The quad includes one transparent texel around the glyph.
/// A second transparent texel in storage lets us read both neighbors at either edge.
fn sample_glyph(g: &super::glyphs::Glyph, tx: f32, ty: f32) -> f32 {
    if g.bitmap.is_empty() {
        return 0.0;
    }
    let (x, y) = (tx - 0.5, ty - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let stride = g.bw + 4;
    let i = ((y0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize * stride
        + ((x0 as i32).clamp(-1, g.bw as i32 + 1) + 1) as usize;
    let texel = |j: usize| g.bitmap[j] as f32 / 255.0;
    let (a, b, c, d) = (texel(i), texel(i + 1), texel(i + stride), texel(i + stride + 1));
    (a * (1.0 - fx) + b * fx) * (1.0 - fy) + (c * (1.0 - fx) + d * fx) * fy
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn sample_glyph4(g: &super::glyphs::Glyph, v: &[core::arch::wasm32::v128; 2]) -> core::arch::wasm32::v128 {
    use core::arch::wasm32::*;
    if g.bitmap.is_empty() {
        return f32x4_splat(0.);
    }
    let coord = |t, size: usize| {
        let x = f32x4_sub(t, f32x4_splat(0.5));
        let x0 = f32x4_floor(x);
        let i = f32x4_add(x0, f32x4_splat(1.));
        (u32x4_min(u32x4_trunc_sat_f32x4(i), u32x4_splat(size as u32 + 2)), f32x4_sub(x, x0))
    };
    let (x, fx) = coord(v[0], g.bw);
    let (y, fy) = coord(v[1], g.bh);
    let stride = g.bw + 4;
    let indices = i32x4_add(x, i32x4_mul(y, i32x4_splat(stride as i32)));
    let read = |i: u32| {
        let i = i as usize;
        let top = &g.bitmap[i..i + 2];
        let bottom = &g.bitmap[i + stride..i + stride + 2];
        u32::from_le_bytes([top[0], top[1], bottom[0], bottom[1]])
    };
    // Pack each 2x2 footprint into one lane, then interpolate the four lanes together.
    let pixels = u32x4(
        read(u32x4_extract_lane::<0>(indices)),
        read(u32x4_extract_lane::<1>(indices)),
        read(u32x4_extract_lane::<2>(indices)),
        read(u32x4_extract_lane::<3>(indices)),
    );
    // Masking to a byte makes signed conversion exact.
    let byte = |n| f32x4_div(f32x4_convert_i32x4(v128_and(u32x4_shr(pixels, n), u32x4_splat(255))), f32x4_splat(255.));
    let lerp = |a, b, t| f32x4_add(f32x4_mul(a, f32x4_sub(f32x4_splat(1.), t)), f32x4_mul(b, t));
    lerp(lerp(byte(0), byte(8), fx), lerp(byte(16), byte(24), fx), fy)
}

/// Sample a quad's texture at texel coordinates of the padded rect: (sdf alpha, rgba).
fn sample(tex: &Tex, tx: f32, ty: f32, filter: Filter) -> Rgba {
    match tex {
        Tex::Glyph(g) => [0.0, 0.0, 0.0, sample_glyph(g, tx, ty)],
        Tex::Image(img) if img.sdf => {
            let (w, h) = img.icon().size();
            img.icon().sample(tx / w as f32, ty / h as f32, Filter::Linear, Filter::Linear, 0.0)
        }
        Tex::Image(img) => {
            let (w, h) = img.icon().size();
            img.icon().sample(tx / w as f32, ty / h as f32, filter, filter, 0.0)
        }
    }
}

const SDF_PLAIN: u8 = 1;
const SDF_HALO: u8 = 2;
const SDF_BOTH: u8 = 3;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
struct SdfSimd {
    cutoff255: core::arch::wasm32::v128,
    text_e0: core::arch::wasm32::v128,
    text_inv_d: core::arch::wasm32::v128,
    text_hi255: core::arch::wasm32::v128,
    sh_e0: core::arch::wasm32::v128,
    se_e0: core::arch::wasm32::v128,
    halo_inv_d: core::arch::wasm32::v128,
    two: core::arch::wasm32::v128,
    three: core::arch::wasm32::v128,
    fill: [core::arch::wasm32::v128; 4],
    halo: [core::arch::wasm32::v128; 4],
}

/// Precomputed per-section SDF shader parameters in the 0..255 texel domain.
struct SdfParams {
    total_opacity: f32,
    gamma: f32,
    gamma_halo: f32,
    edge: f32,
    cutoff: f32,
    fast: bool,
    cutoff255: f32,
    text_e0_255: f32,
    text_inv_d_255: f32,
    sh_e0_255: f32,
    se_e0_255: f32,
    halo_inv_d_255: f32,
    fill: Rgba,
    halo: Rgba,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    opaque_fill: Option<[u8; 4]>,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    simd: Option<SdfSimd>,
}

impl SdfParams {
    fn new(paint: &Paint, item_opacity: f32, gamma_base: f32, fs: f32, m: &Mode) -> Self {
        let total_opacity = paint.opacity * item_opacity;
        let gamma = gamma_base / fs;
        let gamma_halo = (paint.halo_blur * 1.19 / 8.0 + gamma_base) / fs;
        let inner = 0.75 + gamma_halo;
        let edge = (6.0 - paint.halo_width / fs) / 8.0;
        let fast = gamma > 0.0
            && gamma.is_finite()
            && (!m.halo || (gamma_halo > 0.0 && gamma_halo.is_finite() && edge.is_finite()));
        let cutoff = if !fast {
            f32::NEG_INFINITY
        } else if m.halo {
            (edge - gamma_halo).min(0.75 - gamma)
        } else {
            0.75 - gamma
        };
        let fill = paint.fill.map(|c| c * total_opacity);
        let halo = paint.halo.map(|c| c * total_opacity);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let opaque_fill = m.plain.then(|| raster::opaque_pixel(fill)).flatten();
        let cutoff255 = cutoff * 255.0;
        let text_e0_255 = (0.75 - gamma) * 255.0;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let text_hi255 = (0.75 + gamma) * 255.0;
        let text_inv_d_255 = if fast { 1.0 / (2.0 * gamma * 255.0) } else { 0.0 };
        let sh_e0_255 = (inner - gamma_halo) * 255.0;
        let se_e0_255 = (edge - gamma_halo) * 255.0;
        let halo_inv_d_255 = if fast && m.halo { 1.0 / (2.0 * gamma_halo * 255.0) } else { 0.0 };
        let fast = fast && text_inv_d_255.is_finite() && (!m.halo || halo_inv_d_255.is_finite());
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let simd = fast.then(|| {
            use core::arch::wasm32::*;
            let f = |x: f32| f32x4_splat(std::hint::black_box(x));
            SdfSimd {
                cutoff255: f(cutoff255),
                text_e0: f(text_e0_255),
                text_inv_d: f(text_inv_d_255),
                text_hi255: f(text_hi255),
                sh_e0: f(sh_e0_255),
                se_e0: f(se_e0_255),
                halo_inv_d: f(halo_inv_d_255),
                two: f(2.0),
                three: f(3.0),
                fill: fill.map(f),
                halo: halo.map(f),
            }
        });
        Self {
            total_opacity,
            gamma,
            gamma_halo,
            edge,
            cutoff,
            fast,
            cutoff255,
            text_e0_255,
            text_inv_d_255,
            sh_e0_255,
            se_e0_255,
            halo_inv_d_255,
            fill,
            halo,
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            opaque_fill,
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            simd,
        }
    }

    #[inline(always)]
    fn shade_scalar<const MODE: u8>(&self, dist255: f32) -> Option<Rgba> {
        if dist255 < self.cutoff255 {
            return None;
        }
        let ss = |e0: f32, inv_d: f32| {
            let t = ((dist255 - e0) * inv_d).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        match MODE {
            SDF_PLAIN => {
                let alpha = ss(self.text_e0_255, self.text_inv_d_255);
                Some(self.fill.map(|c| c * alpha))
            }
            SDF_HALO => {
                let a = ss(self.se_e0_255, self.halo_inv_d_255).min(1.0 - ss(self.sh_e0_255, self.halo_inv_d_255));
                Some(self.halo.map(|c| c * a))
            }
            _ => {
                let alpha = ss(self.text_e0_255, self.text_inv_d_255);
                let a_halo = ss(self.se_e0_255, self.halo_inv_d_255).min(1.0 - ss(self.sh_e0_255, self.halo_inv_d_255));
                let hw = (1.0 - self.fill[3] * alpha) * a_halo;
                Some(std::array::from_fn(|k| self.fill[k] * alpha + self.halo[k] * hw))
            }
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn eval_ss4(
    dist255: core::arch::wasm32::v128,
    e0: core::arch::wasm32::v128,
    inv_d: core::arch::wasm32::v128,
    two: core::arch::wasm32::v128,
    three: core::arch::wasm32::v128,
    k: &crate::render::x4::K,
) -> core::arch::wasm32::v128 {
    use core::arch::wasm32::*;
    let t = crate::render::x4::clamp01(f32x4_mul(f32x4_sub(dist255, e0), inv_d), k);
    f32x4_mul(f32x4_mul(t, t), f32x4_sub(three, f32x4_mul(two, t)))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn shade_and_blend_sdf4<const MODE: u8>(
    target: &mut Target,
    i: usize,
    dist255: core::arch::wasm32::v128,
    keep: core::arch::wasm32::v128,
    params: &SdfParams,
    s: &SdfSimd,
    k: &crate::render::x4::K,
) {
    use core::arch::wasm32::*;
    let active = v128_not(f32x4_lt(dist255, s.cutoff255));
    let draw = v128_and(keep, active);
    if !v128_any_true(draw) {
        return;
    }
    if MODE != SDF_HALO
        && let Some(px) = params.opaque_fill
        && u32x4_all_true(v128_and(keep, f32x4_ge(dist255, s.text_hi255)))
    {
        target.px[i..i + 4].fill(px);
        return;
    }
    let c = match MODE {
        SDF_PLAIN => {
            let alpha = eval_ss4(dist255, s.text_e0, s.text_inv_d, s.two, s.three, k);
            s.fill.map(|c| f32x4_mul(c, alpha))
        }
        SDF_HALO => {
            let se = eval_ss4(dist255, s.se_e0, s.halo_inv_d, s.two, s.three, k);
            let sh = eval_ss4(dist255, s.sh_e0, s.halo_inv_d, s.two, s.three, k);
            let a = crate::render::x4::min(se, f32x4_sub(k.one, sh));
            s.halo.map(|c| f32x4_mul(c, a))
        }
        _ => {
            let alpha = eval_ss4(dist255, s.text_e0, s.text_inv_d, s.two, s.three, k);
            let se = eval_ss4(dist255, s.se_e0, s.halo_inv_d, s.two, s.three, k);
            let sh = eval_ss4(dist255, s.sh_e0, s.halo_inv_d, s.two, s.three, k);
            let a_halo = crate::render::x4::min(se, f32x4_sub(k.one, sh));
            let text_a = f32x4_mul(s.fill[3], alpha);
            let hw = f32x4_mul(f32x4_sub(k.one, text_a), a_halo);
            std::array::from_fn(|j| f32x4_add(f32x4_mul(s.fill[j], alpha), f32x4_mul(s.halo[j], hw)))
        }
    };
    crate::render::x4::blend(target, i, c, draw);
}

#[inline(always)]
fn sample_glyph_255_row(row0: &[u8], row1: &[u8], bw: usize, tx_m05: f32, fy: f32) -> f32 {
    let x0 = tx_m05.floor();
    let fx = tx_m05 - x0;
    let ix = ((x0 as i32).clamp(-1, bw as i32 + 1) + 1) as usize;
    let (a, b) = (row0[ix] as f32, row0[ix + 1] as f32);
    let (c, d) = (row1[ix] as f32, row1[ix + 1] as f32);
    let top = a + (b - a) * fx;
    let bot = c + (d - c) * fx;
    top + (bot - top) * fy
}

#[inline(always)]
fn sample_glyph_255(g: &super::glyphs::Glyph, tx_m05: f32, ty_m05: f32) -> f32 {
    let (x0, y0) = (tx_m05.floor(), ty_m05.floor());
    let (fx, fy) = (tx_m05 - x0, ty_m05 - y0);
    let stride = g.bw + 4;
    let i = ((y0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize * stride
        + ((x0 as i32).clamp(-1, g.bw as i32 + 1) + 1) as usize;
    let (a, b) = (g.bitmap[i] as f32, g.bitmap[i + 1] as f32);
    let (c, d) = (g.bitmap[i + stride] as f32, g.bitmap[i + stride + 1] as f32);
    let top = a + (b - a) * fx;
    let bot = c + (d - c) * fx;
    top + (bot - top) * fy
}

// Produce the same four rounded coordinates as four iterations of the scalar loop.
// Adding four times the step in one operation can change an 8-bit SDF edge.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sdf_advance4(cursor: &mut f32, step: f32) -> core::arch::wasm32::v128 {
    let a = *cursor;
    let b = a + step;
    let c = b + step;
    let d = c + step;
    *cursor = d + step;
    core::arch::wasm32::f32x4(a, b, c, d)
}

/// Direct axis-aligned SDF glyph quad rasterizer: no triangle split, constant `ty` per row,
/// linear `tx` stepping, zero divisions in sampling or smoothstep.
fn draw_sdf_glyph_aa<const MODE: u8>(
    target: &mut Target,
    g: &super::glyphs::Glyph,
    pts: &[P; 4],
    [rx, ry, rw, rh]: [f32; 4],
    params: &SdfParams,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))] k: &crate::render::x4::K,
) {
    let [left, top] = pts[0];
    let [right, bottom] = pts[3];
    let clip = target.clip;
    let x0 = (left - 0.5).ceil().max(clip[0] as f64).min(clip[2] as f64) as usize;
    let x1 = (right - 0.5).ceil().max(clip[0] as f64).min(clip[2] as f64) as usize;
    let y0 = ((top - 0.5).floor() + 1.0).max(clip[1] as f64).min(clip[3] as f64) as usize;
    let y1 = ((bottom - 0.5).floor() + 1.0).max(clip[1] as f64).min(clip[3] as f64) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let du = rw as f64 / (right - left);
    let dv = rh as f64 / (bottom - top);
    let stride = g.bw + 4;
    let w = target.w;
    let u_start = rx as f64 + (x0 as f64 + 0.5 - left) * du - 0.5;
    let cutoff_positive = params.cutoff255 > 0.0;

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::*;
        let s = params.simd.as_ref().unwrap();
        let max_x = u32x4_splat(g.bw as u32 + 2);
        let du_f = du as f32;
        let step = f32x4_splat(du_f);
        let mut start = u_start as f32;
        let first = sdf_advance4(&mut start, du_f);
        let all_ones = u32x4_splat(u32::MAX);
        let layer_v = u32x4_splat(target.layer as u32);
        for y in y0..y1 {
            let ty = (ry as f64 + (y as f64 + 0.5 - top) * dv) as f32 - 0.5;
            let ty0 = ty.floor();
            let fy_s = ty - ty0;
            let fy = f32x4_splat(fy_s);
            let yi = ((ty0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize;
            let row0 = &g.bitmap[yi * stride..(yi + 1) * stride];
            let row1 = &g.bitmap[(yi + 1) * stride..(yi + 2) * stride];
            let row_base = y * w;
            let mut u = first;
            let mut x = x0;
            while x < x1 && row_base + x + 4 <= target.px.len() {
                let i = row_base + x;
                let n = (x1 - x).min(4) as u32;
                let mut keep = if n == 4 { all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                if target.cull {
                    let occ = crate::render::x4::occlusion4(target, i);
                    keep = v128_and(keep, u32x4_le(occ, layer_v));
                }
                if v128_any_true(keep) {
                    let x0_f = f32x4_floor(u);
                    let fx = f32x4_sub(u, x0_f);
                    let xi = u32x4_min(u32x4_trunc_sat_f32x4(f32x4_add(x0_f, k.one)), max_x);
                    let read = |ix: u32| {
                        let ix = ix as usize;
                        u32::from_le_bytes([row0[ix], row0[ix + 1], row1[ix], row1[ix + 1]])
                    };
                    let pixels = u32x4(
                        read(u32x4_extract_lane::<0>(xi)),
                        read(u32x4_extract_lane::<1>(xi)),
                        read(u32x4_extract_lane::<2>(xi)),
                        read(u32x4_extract_lane::<3>(xi)),
                    );
                    if !cutoff_positive || v128_any_true(pixels) {
                        let b0 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[0]));
                        let b1 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[1]));
                        let b2 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[2]));
                        let b3 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[3]));
                        let top_v = f32x4_add(b0, f32x4_mul(f32x4_sub(b1, b0), fx));
                        let bot_v = f32x4_add(b2, f32x4_mul(f32x4_sub(b3, b2), fx));
                        let dist255 = f32x4_add(top_v, f32x4_mul(f32x4_sub(bot_v, top_v), fy));
                        shade_and_blend_sdf4::<MODE>(target, i, dist255, keep, params, s, k);
                    }
                }
                // Advance each lane like the scalar loop. Four rounded additions
                // preserve the sample positions without repacking lanes per block.
                u = f32x4_add(f32x4_add(f32x4_add(f32x4_add(u, step), step), step), step);
                x += 4;
            }
            let mut tx = f32x4_extract_lane::<0>(u);
            for x in x..x1 {
                let position = tx;
                tx += du_f;
                let i = row_base + x;
                if !target.visible(i) {
                    continue;
                }
                let dist255 = sample_glyph_255_row(row0, row1, g.bw, position, fy_s);
                if let Some(c) = params.shade_scalar::<MODE>(dist255) {
                    target.blend(i, c);
                }
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = (u_start, cutoff_positive);
        for y in y0..y1 {
            let ty = (ry as f64 + (y as f64 + 0.5 - top) * dv) as f32 - 0.5;
            let ty0 = ty.floor();
            let fy = ty - ty0;
            let yi = ((ty0 as i32).clamp(-1, g.bh as i32 + 1) + 1) as usize;
            let row0 = &g.bitmap[yi * stride..(yi + 1) * stride];
            let row1 = &g.bitmap[(yi + 1) * stride..(yi + 2) * stride];
            let row_base = y * w;
            let mut tx = u_start as f32;
            let du_f = du as f32;
            for x in x0..x1 {
                let i = row_base + x;
                if target.visible(i) {
                    let dist255 = sample_glyph_255_row(row0, row1, g.bw, tx, fy);
                    if let Some(c) = params.shade_scalar::<MODE>(dist255) {
                        target.blend(i, c);
                    }
                }
                tx += du_f;
            }
        }
    }
}

// Independent 1/32 rounding of rotated glyph corners can break the affine UV map.
// Allow floating-point noise from the final screen transform only.
fn affine_glyph_quad([a, b, c, d]: &[P; 4]) -> bool {
    (0..2).all(|i| {
        let scale = a[i].abs() + b[i].abs() + c[i].abs() + d[i].abs();
        ((a[i] + d[i]) - (b[i] + c[i])).abs() <= 8.0 * f64::EPSILON * scale.max(1.0)
    })
}

/// Direct rotated parallelogram SDF glyph quad rasterizer: single contiguous scanline span per
/// row (no diagonal triangle split) and affine `f32x4` UV stepping.
fn draw_sdf_glyph_rot<const MODE: u8>(
    target: &mut Target,
    g: &super::glyphs::Glyph,
    pts: &[P; 4],
    [rx, ry, rw, rh]: [f32; 4],
    params: &SdfParams,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))] k: &crate::render::x4::K,
) {
    let [p0, p1, p2, p3] = *pts;
    let e1 = [p1[0] - p0[0], p1[1] - p0[1]];
    let e2 = [p2[0] - p0[0], p2[1] - p0[1]];
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    if det == 0.0 || !det.is_finite() {
        return;
    }
    let lo = |a: f64, b: f64| if b < a { b } else { a };
    let hi = |a: f64, b: f64| if b > a { b } else { a };
    let min_x = lo(lo(p0[0], p1[0]), lo(p2[0], p3[0]));
    let max_x = hi(hi(p0[0], p1[0]), hi(p2[0], p3[0]));
    let min_y = lo(lo(p0[1], p1[1]), lo(p2[1], p3[1]));
    let max_y = hi(hi(p0[1], p1[1]), hi(p2[1], p3[1]));
    let clip = target.clip;
    let bx0 = hi((min_x - 0.5).ceil(), clip[0] as f64) as i64;
    let bx1 = ((max_x - 0.5).floor() as i64).min(clip[2] as i64 - 1);
    let by0 = hi((min_y - 0.5).ceil(), clip[1] as f64) as i64;
    let by1 = ((max_y - 0.5).floor() as i64).min(clip[3] as i64 - 1);
    if bx0 > bx1 || by0 > by1 {
        return;
    }
    let perim = if det > 0.0 { [p0, p1, p3, p2] } else { [p0, p2, p3, p1] };
    let edge = |i: usize| {
        let a = perim[i];
        let b = perim[(i + 1) % 4];
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let include = dy < 0.0 || (dy == 0.0 && dx < 0.0);
        let flip = (b[0], b[1]) < (a[0], a[1]);
        let (base, ddx, ddy) = if flip { (b, -dx, -dy) } else { (a, dx, dy) };
        (base, ddx, ddy, if flip { -1.0 } else { 1.0 }, include)
    };
    let edges = [edge(0), edge(1), edge(2), edge(3)];
    let gx_u = (rw as f64 * e2[1]) / det;
    let gy_u = (-rw as f64 * e2[0]) / det;
    let gx_v = (-rh as f64 * e1[1]) / det;
    let gy_v = (rh as f64 * e1[0]) / det;
    let stride = g.bw + 4;
    let w = target.w;
    let cutoff_positive = params.cutoff255 > 0.0;

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (max_x_v, max_y_v, stride_v, all_ones, layer_v) = {
        use core::arch::wasm32::*;
        (
            u32x4_splat(g.bw as u32 + 2),
            u32x4_splat(g.bh as u32 + 2),
            i32x4_splat(stride as i32),
            u32x4_splat(u32::MAX),
            u32x4_splat(target.layer as u32),
        )
    };

    'rows: for y in by0..=by1 {
        let cy = y as f64 + 0.5;
        let (mut row_x0, mut row_x1) = (bx0, bx1 + 1);
        for &(a, dx, dy, sign, include) in &edges {
            let y_term = dx * (cy - a[1]);
            if dy == 0.0 {
                let e = sign * y_term;
                if e < 0.0 || (e == 0.0 && !include) {
                    continue 'rows;
                }
                continue;
            }
            let cut = raster::edge_cut(row_x0, row_x1, a[0], dy, y_term);
            if include {
                row_x0 = cut;
            } else {
                row_x1 = cut;
            }
            if row_x0 >= row_x1 {
                continue 'rows;
            }
        }
        let (y, x0, x1) = (y as usize, row_x0 as usize, row_x1 as usize);
        let dx0 = x0 as f64 + 0.5 - p0[0];
        let dy0 = cy - p0[1];
        let u0 = rx as f64 + gx_u * dx0 + gy_u * dy0 - 0.5;
        let v0 = ry as f64 + gx_v * dx0 + gy_v * dy0 - 0.5;
        let row_base = y * w;

        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::*;
            let s = params.simd.as_ref().unwrap();
            let (mut tx, mut ty) = (u0 as f32, v0 as f32);
            let (du_f, dv_f) = (gx_u as f32, gx_v as f32);
            let mut x = x0;
            while x < x1 && row_base + x + 4 <= target.px.len() {
                let u = sdf_advance4(&mut tx, du_f);
                let v = sdf_advance4(&mut ty, dv_f);
                let i = row_base + x;
                let n = (x1 - x).min(4) as u32;
                let mut keep = if n == 4 { all_ones } else { u32x4_lt(k.lanes, u32x4_splat(n)) };
                if target.cull {
                    let occ = crate::render::x4::occlusion4(target, i);
                    keep = v128_and(keep, u32x4_le(occ, layer_v));
                }
                if v128_any_true(keep) {
                    let x0_f = f32x4_floor(u);
                    let y0_f = f32x4_floor(v);
                    let fx = f32x4_sub(u, x0_f);
                    let fy = f32x4_sub(v, y0_f);
                    let xi = u32x4_min(u32x4_trunc_sat_f32x4(f32x4_add(x0_f, k.one)), max_x_v);
                    let yi = u32x4_min(u32x4_trunc_sat_f32x4(f32x4_add(y0_f, k.one)), max_y_v);
                    let indices = i32x4_add(xi, i32x4_mul(yi, stride_v));
                    let read = |idx: u32| {
                        let idx = idx as usize;
                        u32::from_le_bytes([
                            g.bitmap[idx],
                            g.bitmap[idx + 1],
                            g.bitmap[idx + stride],
                            g.bitmap[idx + stride + 1],
                        ])
                    };
                    let pixels = u32x4(
                        read(u32x4_extract_lane::<0>(indices)),
                        read(u32x4_extract_lane::<1>(indices)),
                        read(u32x4_extract_lane::<2>(indices)),
                        read(u32x4_extract_lane::<3>(indices)),
                    );
                    if !cutoff_positive || v128_any_true(pixels) {
                        let b0 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[0]));
                        let b1 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[1]));
                        let b2 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[2]));
                        let b3 = f32x4_convert_u32x4(u8x16_swizzle(pixels, k.channel[3]));
                        let top_v = f32x4_add(b0, f32x4_mul(f32x4_sub(b1, b0), fx));
                        let bot_v = f32x4_add(b2, f32x4_mul(f32x4_sub(b3, b2), fx));
                        let dist255 = f32x4_add(top_v, f32x4_mul(f32x4_sub(bot_v, top_v), fy));
                        shade_and_blend_sdf4::<MODE>(target, i, dist255, keep, params, s, k);
                    }
                }
                x += 4;
            }
            for x in x..x1 {
                let (u, v) = (tx, ty);
                tx += du_f;
                ty += dv_f;
                let i = row_base + x;
                if !target.visible(i) {
                    continue;
                }
                let dist255 = sample_glyph_255(g, u, v);
                if let Some(c) = params.shade_scalar::<MODE>(dist255) {
                    target.blend(i, c);
                }
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let _ = (stride, cutoff_positive);
            let (mut tx, mut ty) = (u0 as f32, v0 as f32);
            let (du_f, dv_f) = (gx_u as f32, gx_v as f32);
            for x in x0..x1 {
                let i = row_base + x;
                if target.visible(i) {
                    let dist255 = sample_glyph_255(g, tx, ty);
                    if let Some(c) = params.shade_scalar::<MODE>(dist255) {
                        target.blend(i, c);
                    }
                }
                tx += du_f;
                ty += dv_f;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_symbol(
    target: &mut Target,
    mut fades: Option<&mut SymbolFades>,
    pass: &mut PassPaint<'_, '_>,
    fixed_params: &mut Option<([u32; 2], SdfParams)>,
    ctx: &Ctx,
    bucket: &SymbolBucket,
    sym: &PlacedSymbol,
    item: &Item,
    size_data: &super::layout::SizeData,
    rotate_with_map: bool,
    pitch_with_map: bool,
    is_offset: bool,
    screen_scale: P,
    m: &Mode,
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))] k: &crate::render::x4::K,
) {
    let t = ctx.transform;
    let dpr = t.pixel_ratio;
    let mut size = size_data.shader_size(t.zoom, sym.size) as f32 as f64;
    let globe_warp = t.warp().filter(|w| w.is_globe());
    let to_world = ctx.tile_to_world(&bucket.tile);
    if !is_offset && let Some(warp) = globe_warp {
        let wp = to_world([sym.anchor[0] + item.translation[0], sym.anchor[1] + item.translation[1]]);
        let dr = warp.globe_perspective_scale([wp[0] / t.world_size, wp[1] / t.world_size]);
        let distance_ratio = if pitch_with_map { 1.0 / dr.max(1e-6) } else { dr };
        size *= (0.5 + 0.5 * distance_ratio).clamp(0.0, 4.0);
    }
    let font_scale = if m.is_text { size / 24.0 } else { size };
    let edge = if m.is_text { ctx.text_quality.edge_gamma() } else { 0.105 };
    // The globe shader scales this width by each pixel's depth.
    let gamma_base = edge / dpr as f32;
    let fs = font_scale as f32;
    let globe_pitched = globe_warp.filter(|_| pitch_with_map);
    let uniform_sincos = match item.positions {
        Positions::Uniform(_, ga) => Some((ga + item.symbol_rotation).sin_cos()),
        _ => None,
    };
    // All the quads of a point label share a tile anchor and rotation.
    // Along a line, the anchor and angle are specific to each glyph.
    let pitched = |warp: &crate::reproject::Warp, anchor: P, angle: f64, to_tile: f64| {
        let world = to_world(anchor);
        let scale = warp.globe_pitched_correction(world.map(|x| x / t.world_size)) * to_tile;
        (anchor, scale, angle.sin_cos())
    };
    let uniform_pitched = match (globe_pitched, &item.positions) {
        (Some(warp), Positions::Tile(anchor, angle)) => {
            let angle = angle + if rotate_with_map { 0.0 } else { -t.bearing_rad };
            Some(pitched(warp, *anchor, angle, EXTENT / ctx.tile_px(&bucket.tile)))
        }
        _ => None,
    };
    let shared = if let PassPaintKind::Fixed(paint) = &pass.kind
        && (!m.is_text || bucket.features[sym.feature].text_colors.is_empty())
    {
        let key = [fs.to_bits(), item.opacity.to_bits()];
        if fixed_params.as_ref().is_none_or(|(k, _)| *k != key) {
            *fixed_params = Some((key, SdfParams::new(paint, item.opacity, gamma_base, fs, m)));
        }
        Some((*paint, &fixed_params.as_ref().unwrap().1))
    } else {
        None
    };
    let mut paint_cache: Option<(usize, Paint, SdfParams)> = None;
    let patches = bucket.quads.patches(sym.quads);
    for (qi, q) in bucket.quads(sym).iter().enumerate() {
        let Some((pos, glyph_angle)) = item.positions.get(qi) else { continue };
        let (paint, params) = if let Some((paint, params)) = &shared {
            (paint, *params)
        } else {
            let section = q.section as usize;
            if paint_cache.as_ref().is_none_or(|c| c.0 != section) {
                let paint = paint_for(pass, ctx, bucket, sym, section, m.is_text);
                let sdf_params = SdfParams::new(&paint, item.opacity, gamma_base, fs, m);
                paint_cache = Some((section, paint, sdf_params));
            }
            let (_, paint, params) = paint_cache.as_ref().unwrap();
            (paint, params)
        };
        // Keep the style cutoff, but even a small placement weight matters
        // when its counterpart is already fading out over the same pixels.
        if paint.opacity < 0.1 || item.opacity == 0. {
            continue;
        }
        let patch = patches.map_or_else(|| IconPatch::full(&q.tex), |p| p[qi]);
        let mfs = [patch.min_font_scale[0] as f64 * (1.0 / 256.0), patch.min_font_scale[1] as f64 * (1.0 / 256.0)];
        let scale = [mfs[0].max(font_scale), mfs[1].max(font_scale)];
        let (tl, br) = (patch.pixel_offset_tl, patch.pixel_offset_br);
        let mut inverse_depth = [1.0f32; 4];
        let pts = if let Some(warp) = globe_pitched {
            let (anchor_tile, proj_scale, (sin, cos)) = uniform_pitched.unwrap_or_else(|| {
                let to_tile = EXTENT / ctx.tile_px(&bucket.tile);
                pitched(warp, pos.map(|x| x * to_tile), glyph_angle, to_tile)
            });
            let mut corner = |i: usize, px: [i16; 2]| {
                let o = q.corners[i];
                let off = [o[0] as f64 * (1.0 / 32.0), o[1] as f64 * (1.0 / 32.0)];
                let v =
                    [off[0] * scale[0] + px[0] as f64 * (1.0 / 16.0), off[1] * scale[1] + px[1] as f64 * (1.0 / 16.0)];
                let r = [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos];
                let world = to_world([anchor_tile[0] + r[0] * proj_scale, anchor_tile[1] + r[1] * proj_scale]);
                let (screen, scale) = warp.globe_symbol_vertex(world.map(|s| s / t.world_size));
                inverse_depth[i] = scale;
                screen
            };
            let pts = [corner(0, tl), corner(1, [br[0], tl[1]]), corner(2, [tl[0], br[1]]), corner(3, br)];
            if pts.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                continue;
            }
            pts
        } else {
            let (sin, cos) = uniform_sincos.unwrap_or_else(|| (glyph_angle + item.symbol_rotation).sin_cos());
            let corner = |i: usize, px: [i16; 2]| {
                let o = q.corners[i];
                let off = [o[0] as f64 * (1.0 / 32.0), o[1] as f64 * (1.0 / 32.0)];
                let v =
                    [off[0] * scale[0] + px[0] as f64 * (1.0 / 16.0), off[1] * scale[1] + px[1] as f64 * (1.0 / 16.0)];
                let r = [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos];
                [(pos[0] + r[0]) * screen_scale[0], (pos[1] + r[1]) * screen_scale[1]]
            };
            [corner(0, tl), corner(1, [br[0], tl[1]]), corner(2, [tl[0], br[1]]), corner(3, br)]
        };
        let crossfade = if let Some(f) = fades.as_deref_mut() {
            let overlap = item.opacity < 1. && f.visit(pts, target.clip, item.outgoing);
            if f.survey {
                continue;
            }
            overlap
        } else {
            false
        };
        let rect = patch.rect;
        // Fast direct quad path for non-globe-pitched SDF glyphs (no triangle split, 0..255 domain).
        // Quads overlapping a counter-fading symbol fall through to the layered crossfade path below.
        if !crossfade
            && globe_pitched.is_none()
            && params.fast
            && let Tex::Glyph(g) = &q.tex
            && pts.iter().all(|p| p[0].abs() < 1e9 && p[1].abs() < 1e9)
            && affine_glyph_quad(&pts)
        {
            if g.bitmap.len() < (g.bw + 4) * (g.bh + 4) {
                if params.cutoff > 0.0 {
                    continue;
                }
            } else {
                let axis_aligned = pts[0][1] == pts[1][1]
                    && pts[2][1] == pts[3][1]
                    && pts[0][0] == pts[2][0]
                    && pts[1][0] == pts[3][0]
                    && pts[1][0] > pts[0][0]
                    && pts[2][1] > pts[0][1];
                match (axis_aligned, m.plain, m.halo) {
                    (true, true, false) => draw_sdf_glyph_aa::<SDF_PLAIN>(
                        target,
                        g,
                        &pts,
                        rect,
                        params,
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        k,
                    ),
                    (true, false, true) => draw_sdf_glyph_aa::<SDF_HALO>(
                        target,
                        g,
                        &pts,
                        rect,
                        params,
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        k,
                    ),
                    (true, true, true) => draw_sdf_glyph_aa::<SDF_BOTH>(
                        target,
                        g,
                        &pts,
                        rect,
                        params,
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        k,
                    ),
                    (false, true, false) => draw_sdf_glyph_rot::<SDF_PLAIN>(
                        target,
                        g,
                        &pts,
                        rect,
                        params,
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        k,
                    ),
                    (false, false, true) => draw_sdf_glyph_rot::<SDF_HALO>(
                        target,
                        g,
                        &pts,
                        rect,
                        params,
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        k,
                    ),
                    (false, true, true) => draw_sdf_glyph_rot::<SDF_BOTH>(
                        target,
                        g,
                        &pts,
                        rect,
                        params,
                        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                        k,
                    ),
                    _ => {}
                }
                continue;
            }
        }
        let [rx, ry, rw, rh] = rect;
        let uv = [[rx, ry], [rx + rw, ry], [rx, ry + rh], [rx + rw, ry + rh]];
        let blend = if crossfade { fades.as_deref_mut().map(|f| (f, item)) } else { None };
        if globe_pitched.is_some() {
            // Interpolate (u/w, v/w, 1/w). The same perspective divide gives
            // the SDF smoothing scale from GL JS's symbol_sdf shader.
            let attr = std::array::from_fn(|i| {
                let s = inverse_depth[i];
                [uv[i][0] * s, uv[i][1] * s, s]
            });
            draw_textured_quad(target, blend, m, &q.tex, paint, params, pts, attr);
        } else {
            draw_textured_quad(target, blend, m, &q.tex, paint, params, pts, uv);
        }
    }
}

/// Two varyings for affine quads, three for map-aligned quads on the globe.
/// Keep the perspective divide out of the affine pixel loop.
#[allow(clippy::too_many_arguments)]
fn draw_textured_quad<const N: usize>(
    target: &mut Target,
    fades: Option<(&mut SymbolFades, &Item)>,
    m: &Mode,
    tex: &Tex,
    paint: &Paint,
    params: &SdfParams,
    pts: [P; 4],
    uv: [[f32; N]; 4],
) {
    let sdf = match tex {
        Tex::Glyph(_) => true,
        Tex::Image(image) => image.sdf,
    };
    let (gamma, gamma_halo, edge, cutoff) = (params.gamma, params.gamma_halo, params.edge, params.cutoff);
    // In shared blocks compose the halo and fill at their original paint
    // opacity. The placement fade applies to the resulting image once.
    let total_opacity =
        if fades.as_ref().is_some_and(|(f, _)| f.layered()) { paint.opacity } else { params.total_opacity };
    let (a, b) = ([0, 2, 1], [1, 2, 3]);
    let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv[i]));
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    // Select the plain glyph shader once per quad so the scalar inner loop
    // can skip texture dispatch and halo checks. Fades use their own blend.
    if N == 3
        && m.plain
        && !m.halo
        && params.fast
        && fades.is_none()
        && let Tex::Glyph(g) = tex
    {
        let fill = params.fill;
        let mut shade = |v: &[f32; N]| {
            let depth = v[2].recip();
            let radius = gamma * depth;
            let dist = sample_glyph(g, v[0] * depth, v[1] * depth);
            if dist < 0.75 - radius {
                return None;
            }
            let alpha = raster::smoothstep(0.75 - radius, 0.75 + radius, dist);
            Some(fill.map(|c| c * alpha))
        };
        for t in [a, b] {
            let (p, v) = tri(t);
            raster::triangle(target, None, p, v, &mut shade);
        }
        return;
    }
    let mut shade = |v: &[f32; N]| -> Option<Rgba> {
        let depth = v.get(2).map_or(1.0, |w| w.recip());
        let s = sample(tex, v[0] * depth, v[1] * depth, m.filter);
        if !sdf {
            return Some(s.map(|c| c * total_opacity));
        }
        let dist = s[3];
        let gamma = gamma * depth;
        let gamma_halo = gamma_halo * depth;
        // The far edge can contribute even below the cached, unit-depth cutoff.
        let cutoff = if N == 2 || !params.fast {
            cutoff
        } else if m.halo {
            (edge - gamma_halo).min(0.75 - gamma)
        } else {
            0.75 - gamma
        };
        if dist < cutoff {
            return None;
        }
        let mut text = [0.0f32; 4];
        let mut halo = [0.0f32; 4];
        if m.plain {
            let alpha = raster::smoothstep(0.75 - gamma, 0.75 + gamma, dist);
            text = paint.fill.map(|c| c * total_opacity * alpha);
        }
        if m.halo {
            let inner = 0.75 + gamma_halo;
            let alpha_halo = raster::smoothstep(inner - gamma_halo, inner + gamma_halo, dist);
            let a = raster::smoothstep(edge - gamma_halo, edge + gamma_halo, dist).min(1.0 - alpha_halo);
            halo = paint.halo.map(|c| c * total_opacity * a);
        }
        let out: Rgba = if m.plain && m.halo {
            std::array::from_fn(|k| text[k] + (1.0 - text[3]) * halo[k])
        } else if m.halo {
            halo
        } else {
            text
        };
        Some(out)
    };
    if let Some((fades, item)) = fades {
        let mut blend = |t: &mut Target, i, c| fades.blend(t, i, c, item.opacity, item.outgoing);
        for t in [a, b] {
            let (p, v) = tri(t);
            raster::triangle_with_blend(target, None, p, v, &mut shade, &mut blend);
        }
        return;
    }
    // Sample the texture and shade four adjacent pixels at a time.
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use crate::render::x4;
        use core::arch::wasm32::*;
        let f = |x: f32| f32x4_splat(std::hint::black_box(x));
        let to = total_opacity;
        let (fill, halo, one, tov) = (paint.fill.map(|c| f(c * to)), paint.halo.map(|c| f(c * to)), f(1.0), f(to));
        let (base, edge, gamma, gamma_halo) = (f(0.75), f(edge), f(gamma), f(gamma_halo));
        let steps = |depth| {
            let radius = f32x4_mul(gamma, depth);
            let halo_radius = f32x4_mul(gamma_halo, depth);
            let text = m.plain.then(|| x4::Smoothstep::varying(base, radius));
            let halo = m.halo.then(|| {
                (
                    x4::Smoothstep::varying(f32x4_add(base, halo_radius), halo_radius),
                    x4::Smoothstep::varying(edge, halo_radius),
                )
            });
            let cutoff = if N == 2 || !params.fast {
                f32x4_splat(cutoff)
            } else if m.halo {
                x4::min(f32x4_sub(edge, halo_radius), f32x4_sub(base, radius))
            } else {
                f32x4_sub(base, radius)
            };
            (text, halo, cutoff)
        };
        let affine = steps(one);
        let mut shade4 = |v: &[v128; N], k: &x4::K| {
            let depth = v.get(2).map_or(one, |w| f32x4_div(one, *w));
            let v = [f32x4_mul(v[0], depth), f32x4_mul(v[1], depth)];
            let draw = u32x4_splat(u32::MAX);
            let dist = match tex {
                Tex::Image(img) => {
                    let filter = if sdf { Filter::Linear } else { m.filter };
                    let level = img.icon().level(filter, filter, 0.0);
                    let c = x4::sample_icon(
                        level,
                        f32x4_div(v[0], f32x4_splat(level.0.w as f32)),
                        f32x4_div(v[1], f32x4_splat(level.0.h as f32)),
                        k,
                    );
                    if !sdf {
                        return x4::Shaded { draw, c: c.map(|x| f32x4_mul(x, tov)), uniform: None };
                    }
                    c[3]
                }
                Tex::Glyph(g) => sample_glyph4(g, &v),
            };
            if N == 3 && sdf && m.plain && !m.halo && params.fast {
                let radius = f32x4_mul(gamma, depth);
                if u32x4_all_true(f32x4_lt(dist, f32x4_sub(base, radius))) {
                    return x4::Shaded { draw: u32x4_splat(0), c: [f32x4_splat(0.0); 4], uniform: None };
                }
                let alpha = x4::Smoothstep::varying(base, radius).eval(dist, k);
                return x4::Shaded { draw, c: fill.map(|x| f32x4_mul(x, alpha)), uniform: None };
            }
            let (text_ss, halo_ss, cutoff) = if N == 2 { &affine } else { &steps(depth) };
            if u32x4_all_true(f32x4_lt(dist, *cutoff)) {
                return x4::Shaded { draw: u32x4_splat(0), c: [f32x4_splat(0.0); 4], uniform: None };
            }
            let text = match text_ss {
                Some(ss) => {
                    let alpha = ss.eval(dist, k);
                    fill.map(|c| f32x4_mul(c, alpha))
                }
                None => [f32x4_splat(0.0); 4],
            };
            let halo = match halo_ss {
                Some((sh, se)) => {
                    let a = x4::min(se.eval(dist, k), f32x4_sub(one, sh.eval(dist, k)));
                    halo.map(|c| f32x4_mul(c, a))
                }
                None => [f32x4_splat(0.0); 4],
            };
            let c = if m.plain && m.halo {
                std::array::from_fn(|c| f32x4_add(text[c], f32x4_mul(f32x4_sub(one, text[3]), halo[c])))
            } else if m.halo {
                halo
            } else {
                text
            };
            x4::Shaded { draw, c, uniform: None }
        };
        if let Some(q) = raster::convex_quad(a, b, &pts) {
            x4::quad(target, None, q, tri(a), tri(b), &mut shade, &mut shade4);
        } else {
            for t in [a, b] {
                let (p, v) = tri(t);
                x4::triangle(target, None, p, v, &mut shade, &mut shade4);
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    for t in [a, b] {
        let (p, v) = tri(t);
        raster::triangle(target, None, p, v, &mut shade);
    }
}

#[cfg(test)]
fn js_round32(v: f64) -> f64 {
    crate::expression::js::round(v)
}

/// GL JS's collision debug overlay (`drawCollisionDebug`) for one symbol layer: text boxes, then
/// line label circles, then icon boxes. Boxes are 1 px `gl.LINES`; circles are smoothstep rings.
pub fn draw_collision_debug(target: &mut Target, ctx: &Ctx, debug: &[Vec<Option<super::placement::CollisionDebug>>]) {
    let t = ctx.transform;
    let scale = [target.w as f64 / t.width, target.h as f64 / t.height];
    let all = || debug.iter().flatten().flatten();
    // `collision_box.fragment.glsl`: red, or half-transparent blue when placed, at half alpha.
    let box_color = |placed: bool, unused: bool| -> Rgba {
        let c = if placed { [0.0, 0.0, 0.5, 0.25] } else { [0.5, 0.0, 0.0, 0.5] };
        if unused { c.map(|v| v * 0.1) } else { c }
    };
    for d in all() {
        if let Some((b, unused)) = d.text {
            debug_box(target, b, scale, box_color(d.text_placed, unused));
        }
    }
    for d in all() {
        for c in &d.circles {
            debug_circle(target, *c, scale, d.collided);
        }
    }
    for d in all() {
        if let Some((b, unused)) = d.icon {
            debug_box(target, b, scale, box_color(d.icon_placed, unused));
        }
    }
}

/// The outline of `b` as four `gl.LINES` with the diamond-exit rule: vertices sit at `b + 0.5`
/// CSS px, and every pixel of the closed loop is drawn once.
fn debug_box(target: &mut Target, b: [f64; 4], scale: [f64; 2], c: Rgba) {
    if !b.iter().all(|v| v.is_finite()) {
        return;
    }
    // A vertex on a pixel border belongs to the pixel before it (the diamond's left/bottom corner).
    // `a_box_real` is an Int16 attribute: the box is truncated to whole CSS px.
    let px = |v: f64, s: f64| (((v.trunc() + 0.5) * s).ceil() as i64).saturating_sub(1);
    let (x0, y0, x1, y1) = (px(b[0], scale[0]), px(b[1], scale[1]), px(b[2], scale[0]), px(b[3], scale[1]));
    let (w, h) = (target.w as i64, target.h as i64);
    if x0 > x1 || y0 > y1 || x1 < 0 || y1 < 0 || x0 >= w || y0 >= h || (x0 == x1 && y0 == y1) {
        return;
    }
    let mut plot = |x: i64, y: i64| target.blend((y * w + x) as usize, c);
    if x0 == x1 {
        for y in y0.max(0)..=y1.min(h - 1) {
            plot(x0, y);
        }
        return;
    }
    if y0 == y1 {
        for x in x0.max(0)..=x1.min(w - 1) {
            plot(x, y0);
        }
        return;
    }
    if (0..h).contains(&y0) {
        for x in x0.max(0)..x1.min(w) {
            plot(x, y0);
        }
    }
    if (0..w).contains(&x1) {
        for y in y0.max(0)..y1.min(h) {
            plot(x1, y);
        }
    }
    if (0..h).contains(&y1) {
        for x in x0.saturating_add(1).max(0)..=x1.min(w - 1) {
            plot(x, y1);
        }
    }
    if (0..w).contains(&x0) {
        for y in y0.saturating_add(1).max(0)..=y1.min(h - 1) {
            plot(x0, y);
        }
    }
}

/// `collision_circle.*.glsl`: a ring of 0.9 CSS px smoothstep falloff on a quad 1.2 radii wide.
fn debug_circle(target: &mut Target, c: [f64; 3], scale: [f64; 2], collided: bool) {
    let [cx, cy, r] = c;
    if !(r > 0.0) || !cx.is_finite() || !cy.is_finite() {
        return;
    }
    let ext = r * 1.2;
    let (w, h) = (target.w as i64, target.h as i64);
    let xs = (((cx - ext) * scale[0]).floor() as i64).max(0)..(((cx + ext) * scale[0]).ceil() as i64).min(w);
    let ys = (((cy - ext) * scale[1]).floor() as i64).max(0)..(((cy + ext) * scale[1]).ceil() as i64).min(h);
    let base: [f32; 4] = if collided { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 0.5] };
    for y in ys {
        let dy = (y as f64 + 0.5) / scale[1] - cy;
        if dy.abs() >= ext {
            continue;
        }
        for x in xs.clone() {
            let dx = (x as f64 + 0.5) / scale[0] - cx;
            if dx.abs() >= ext {
                continue;
            }
            let edge = ((dx * dx + dy * dy).sqrt() - r).abs() as f32;
            let s = ((0.9 - edge) / 0.9).clamp(0.0, 1.0);
            let opacity = s * s * (3.0 - 2.0 * s);
            if opacity <= 0.0 {
                continue;
            }
            target.blend((y * w + x) as usize, base.map(|v| v * 0.5 * opacity));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collision_debug_box_truncates_and_draws_each_outline_pixel_once() {
        let mut t = Target::new(8, 8);
        // Int16 truncation: 1.9 -> 1 and 5.99 -> 5, so the loop spans pixels 1..=5 and 2..=4.
        debug_box(&mut t, [1.9, 2.2, 5.99, 4.7], [1.0, 1.0], [0.0, 0.0, 0.5, 0.25]);
        let once = raster::blend_pixel([0; 4], [0.0, 0.0, 0.5, 0.25]);
        for y in 0..8 {
            for x in 0..8 {
                let edge = (1..=5).contains(&x) && (2..=4).contains(&y) && (x == 1 || x == 5 || y == 2 || y == 4);
                assert_eq!(t.px[y * 8 + x], if edge { once } else { [0; 4] }, "({x}, {y})");
            }
        }
    }

    #[test]
    fn collision_debug_box_clamps_huge_boxes_and_avoids_degenerate_double_blend() {
        let c = [0.0, 0.0, 0.5, 0.25];
        let once = raster::blend_pixel([0; 4], c);

        // Huge finite coordinates must clamp to viewport bounds without overflowing or spinning.
        let mut t = Target::new(8, 8);
        debug_box(&mut t, [-1e30, -1e30, 1e30, 1e30], [1.0, 1.0], c);
        assert!(t.px.iter().all(|&p| p == [0; 4]));

        debug_box(&mut t, [-1e30, 2.0, 1e30, 5.0], [1.0, 1.0], c);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(t.px[y * 8 + x], if y == 2 || y == 5 { once } else { [0; 4] }, "({x}, {y})");
            }
        }

        // Degenerate 1-px vertical and horizontal boxes must draw each pixel once.
        let mut v = Target::new(8, 8);
        debug_box(&mut v, [3.0, 1.0, 3.0, 6.0], [1.0, 1.0], c);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(v.px[y * 8 + x], if x == 3 && (1..=6).contains(&y) { once } else { [0; 4] }, "v({x}, {y})");
            }
        }

        let mut h = Target::new(8, 8);
        debug_box(&mut h, [1.0, 4.0, 6.0, 4.0], [1.0, 1.0], c);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(h.px[y * 8 + x], if y == 4 && (1..=6).contains(&x) { once } else { [0; 4] }, "h({x}, {y})");
            }
        }
    }

    #[test]
    fn collision_debug_circle_is_a_ring() {
        let mut t = Target::new(32, 32);
        debug_circle(&mut t, [16.0, 16.0, 10.0], [1.0, 1.0], true);
        let at = |x: usize, y: usize| t.px[y * 32 + x];
        assert_eq!(at(16, 16), [0; 4]);
        assert!(at(26, 16)[0] > 0 && at(26, 16)[2] == 0);
        assert_eq!(at(31, 16), [0; 4]);
    }

    #[test]
    fn globe_glyph_uses_pixel_depth_for_texels_and_smoothing() {
        let m = Mode { plain: true, halo: false, is_text: true, filter: Filter::Linear };
        let paint = Paint { fill: [1.; 4], halo: [0.; 4], opacity: 1., halo_width: 0., halo_blur: 0. };
        let params = SdfParams::new(&paint, 1., 0.105, 1., &m);
        let pts = [[0., 0.], [8., 0.], [0., 1.], [8., 1.]];
        // The right edge is twice as far away. Interpolate between the centers
        // of two texels, once on a ramp and once below the near edge's cutoff.
        let left = [1.5, 1.5, 1.];
        let right = [2.5 * 0.5, 1.5 * 0.5, 0.5];
        for [a, b] in [[173, 218], [157, 157]] {
            let mut bitmap = vec![0; 6 * 5];
            bitmap[14..16].copy_from_slice(&[a, b]);
            let tex = Tex::Glyph(Rc::new(super::super::glyphs::Glyph {
                bitmap,
                bw: 2,
                bh: 1,
                metrics: Default::default(),
                double: false,
            }));
            let mut t = Target::new(8, 1);
            draw_textured_quad(&mut t, None, &m, &tex, &paint, &params, pts, [left, right, left, right]);

            // A transparent halo takes the general SDF path but must not
            // change the fill, including the partially covered far edge.
            let halo = Mode { halo: true, ..m };
            let halo_params = SdfParams::new(&paint, 1., 0.105, 1., &halo);
            let mut reference = Target::new(8, 1);
            draw_textured_quad(
                &mut reference,
                None,
                &halo,
                &tex,
                &paint,
                &halo_params,
                pts,
                [left, right, left, right],
            );
            assert_eq!(t.px, reference.px);
            for x in 0..8 {
                let u = (x as f32 + 0.5) / 8.;
                let w = 1. / (1. - 0.5 * u);
                let texel = (a as f32 + (b as f32 - a as f32) * (0.5 * u * w)) / 255.;
                let alpha = raster::smoothstep(0.75 - 0.105 * w, 0.75 + 0.105 * w, texel);
                assert_eq!(t.px[x], raster::blend_pixel([0; 4], [alpha; 4]), "x={x}, texels={a},{b}");
            }
        }
    }

    #[test]
    fn quantized_rotation_can_require_two_uv_maps() {
        let (s, c) = 17_f64.to_radians().sin_cos();
        let pts = [[-10., -16.], [6., -16.], [-10., 14.], [6., 14.]].map(|[x, y]| [x * c - y * s, x * s + y * c]);
        assert!(affine_glyph_quad(&pts));
        let rounded = pts.map(|p| p.map(|v| js_round32(v * 32.) / 32.));
        assert!(!affine_glyph_quad(&rounded));
        assert!(!affine_glyph_quad(&rounded.map(|[x, y]| [y, x])));
    }

    #[test]
    fn only_overlapping_text_splits_the_halo_pass() {
        let passes = |is_text, halo, overlap| {
            Mode { is_text, halo, plain: true, filter: Filter::Linear }
                .passes(overlap)
                .map(|m| (m.halo, m.plain))
                .collect::<Vec<_>>()
        };
        assert_eq!(passes(false, true, true), [(true, true)]);
        assert_eq!(passes(true, true, true), [(true, false), (false, true)]);
        assert_eq!(passes(true, true, false), [(true, true)]);
        assert_eq!(passes(true, false, true), [(false, true)]);
    }
}
