//! Drawing symbol layers (`draw_symbol.ts` + the `symbol_sdf` / `symbol_icon` /
//! `symbol_text_and_icon` shaders): glyph and icon quads rasterized with the GL rules.

mod debug;
#[cfg(feature = "gpu-prototype")]
pub(crate) mod gpu;
mod icon;
mod sdf;

pub use debug::draw_collision_debug;
use sdf::{SdfParams, affine_glyph_quad, draw_sdf_glyph_direct, draw_textured_quad};

use super::crossfade::SymbolFades;
use super::layout::{IconPatch, PlacedSymbol, Quad, Resolved, SymbolBucket, int16};
use super::placement::InstancePlacement;
use super::projection::LineProjector;
use super::shaping::{self, ONE_EM, Tex, WritingMode};
use crate::expression::Value;
use crate::image::Filter;
use crate::render::raster::{Rgba, Target};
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

impl Item {
    /// Symbols in the same bucket and sort group share a halo pass followed by a fill pass.
    fn groups(items: &[Self], by_key: bool) -> impl Iterator<Item = &[Self]> {
        items.chunk_by(move |a, b| a.bucket == b.bucket && (!by_key || a.sort_key == b.sort_key))
    }

    #[inline]
    fn symbol_and_size<'a>(&self, bucket: &'a SymbolBucket, is_text: bool, zoom: f64) -> (&'a PlacedSymbol, f64) {
        let (symbols, sizes) =
            if is_text { (&bucket.text, &bucket.text_size) } else { (&bucket.icon, &bucket.icon_size) };
        let sym = &symbols[self.symbol];
        // Round to shader precision before applying perspective or converting to em units.
        (sym, sizes.shader_size(zoom, sym.size) as f32 as f64)
    }

    fn uniform_sincos(&self) -> Option<(f64, f64)> {
        match self.positions {
            Positions::Uniform(_, angle) => Some((angle + self.symbol_rotation).sin_cos()),
            _ => None,
        }
    }

    /// A line label may have positions for only part of the symbol. Patch indices always
    /// refer to the original quad, including when a stretchable icon has several parts.
    #[inline]
    fn quads<'a>(
        &'a self,
        bucket: &'a SymbolBucket,
        sym: &PlacedSymbol,
    ) -> impl Iterator<Item = PositionedQuad<'a>> + 'a {
        let patches = bucket.quads.patches(sym.quads);
        bucket.quads(sym).iter().enumerate().filter_map(move |(i, quad)| {
            let (pos, angle) = self.positions.get(i)?;
            let patch = patches.map(|p| &p[i]);
            Some(PositionedQuad { quad, patch, pos, angle })
        })
    }
}

struct PositionedQuad<'a> {
    quad: &'a Quad,
    patch: Option<&'a IconPatch>,
    pos: P,
    angle: f64,
}

impl PositionedQuad<'_> {
    #[inline]
    fn texture_patch(&self) -> IconPatch {
        self.patch.copied().unwrap_or_else(|| IconPatch::full(&self.quad.tex))
    }

    /// Scale the glyph or stretchable part first, then add the fixed icon offsets before rotation.
    #[inline]
    fn offsets(&self, font_scale: f64, (sin, cos): (f64, f64)) -> [P; 4] {
        let patch = self.texture_patch();
        let scale = patch.min_font_scale.map(|v| (f64::from(v) / 256.).max(font_scale));
        let (tl, br) = (patch.pixel_offset_tl, patch.pixel_offset_br);
        let pixels = [tl, [br[0], tl[1]], [tl[0], br[1]], br];
        std::array::from_fn(|i| {
            let [x, y] = self.quad.corners[i];
            let [dx, dy] = pixels[i];
            let x = f64::from(x) / 32. * scale[0] + f64::from(dx) / 16.;
            let y = f64::from(y) / 32. * scale[1] + f64::from(dy) / 16.;
            [x * cos - y * sin, x * sin + y * cos]
        })
    }

    #[inline]
    fn screen_corners(&self, font_scale: f64, (sin, cos): (f64, f64), screen_scale: P) -> [P; 4] {
        let screen = |[x, y]: P| [(self.pos[0] + x) * screen_scale[0], (self.pos[1] + y) * screen_scale[1]];
        if self.patch.is_some() {
            return self.offsets(font_scale, (sin, cos)).map(screen);
        }
        // Ordinary glyphs and icons need no stretch correction. Keep the flat path
        // in one pass over the four corners, which layout may have rotated already.
        let scale = font_scale.max(0.);
        let scaled = |[x, y]: [i16; 2]| [f64::from(x) / 32. * scale, f64::from(y) / 32. * scale];
        if (sin, cos) == (0., 1.) {
            return self.quad.corners.map(|corner| screen(scaled(corner)));
        }
        self.quad.corners.map(|corner| {
            let [x, y] = scaled(corner);
            screen([x * cos - y * sin, x * sin + y * cos])
        })
    }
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
    // Transform already gives the negative of the camera bearing.
    let (sin, cos) = transform.heading_rad().sin_cos();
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

/// Whether the icons or the text of a layer can show. A constant opacity of zero hides them.
fn pass_shows(layer: &Layer, ctx: &Ctx, tile: &RenderTile, is_text: bool) -> bool {
    use crate::expression::style::Paint as K;
    let name = if is_text { K::TextOpacity } else { K::IconOpacity };
    ctx.has_paint_transition(layer.index)
        || !layer.paint(name).is_feature_constant()
        || num(&ctx.paint(layer, name, None, tile)) != 0.0
}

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
    let which = include.map_or(Which::All, Which::If);
    for is_text in [false, true] {
        if buckets.iter().all(|b| (if is_text { &b.text } else { &b.icon }).is_empty()) {
            continue;
        }
        let (items, _) = collect_pass_items(layer, ctx, 0.0, &res, buckets, placements, &order, is_text, which);
        for item in &items {
            let bucket = &buckets[item.bucket];
            let (sym, size) = item.symbol_and_size(bucket, is_text, t.zoom);
            let font_scale = symbol_font_scale(size, is_text);
            let uniform = item.uniform_sincos();
            let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
            for q in item.quads(bucket, sym) {
                let rotation = uniform.unwrap_or_else(|| (q.angle + item.symbol_rotation).sin_cos());
                for [sx, sy] in q.screen_corners(font_scale, rotation, ss) {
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

#[allow(clippy::too_many_arguments)]
pub fn draw_symbol_layer(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    placement_margin: f64,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
    // On terrain split icons and text independently, even within one layer.
    upright: Option<bool>,
    #[cfg(feature = "scene-capture")] scene: Option<&mut crate::Scene>,
) {
    let Some(first) = buckets.first() else { return };
    let has_icon = buckets.iter().zip(placements).any(|(b, ps)| !b.icon.is_empty() && ps.iter().any(|p| p.icon));
    let has_text = buckets.iter().zip(placements).any(|(b, ps)| !b.text.is_empty() && ps.iter().any(|p| p.text));
    let (has_cells, has_fallback) = cfg_select! {
        feature = "scene-capture" => (
            ctx.cells.is_some()
                && scene.is_some()
                && buckets.iter().any(|b| !b.text.is_empty() && !b.instances.is_empty()),
            scene.is_some() && buckets.iter().any(|b| !b.fallback_labels.is_empty()),
        ),
        _ => (false, false),
    };
    if !has_icon && !has_text && !has_cells && !has_fallback {
        return;
    }
    let res = Resolved::for_view(layer, ctx, &first.tile);
    let draws = |alignment: &str| upright.is_none_or(|standing| standing == (alignment != "map"));
    let show_icon = has_icon && draws(res.icon_pitch_alignment) && pass_shows(layer, ctx, &first.tile, false);
    let show_text =
        (has_text || has_fallback) && draws(res.text_pitch_alignment) && pass_shows(layer, ctx, &first.tile, true);
    if !show_icon && !show_text && !has_cells {
        return;
    }
    let mut stack_order = [0usize; 8];
    let mut heap_order = Vec::new();
    let order: &mut [usize] = if buckets.len() <= stack_order.len() {
        for (i, slot) in stack_order[..buckets.len()].iter_mut().enumerate() {
            *slot = i;
        }
        &mut stack_order[..buckets.len()]
    } else {
        heap_order.extend(0..buckets.len());
        &mut heap_order
    };
    if order.len() > 1 {
        sort_bucket_indices(order, buckets, ctx.transform);
    }
    if show_icon {
        draw_pass(
            target,
            layer,
            ctx,
            placement_margin,
            &res,
            buckets,
            placements,
            order,
            false,
            #[cfg(feature = "scene-capture")]
            None,
        );
    }
    #[cfg(feature = "scene-capture")]
    if ctx.cells.is_some() {
        if let Some(scene) = scene
            && has_cells
        {
            capture_cells(layer, ctx, buckets, placements, order, scene);
        }
        return;
    }
    if show_text {
        draw_pass(
            target,
            layer,
            ctx,
            placement_margin,
            &res,
            buckets,
            placements,
            order,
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
                let anchor = p.variable.as_deref().map_or("center", |v| v.anchor);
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

/// Which instances to look at.
#[derive(Clone, Copy)]
enum Which<'a> {
    All,
    /// Those of a bucket for which this holds.
    If(&'a dyn Fn(usize, usize) -> bool),
    /// All that show anything, by bucket and in ascending order.
    #[cfg(feature = "gpu-prototype")]
    Listed(&'a [Vec<u32>]),
}

#[expect(clippy::too_many_arguments)]
fn collect_pass_items(
    layer: &Layer,
    ctx: &Ctx,
    placement_margin: f64,
    res: &Resolved,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
    order: &[usize],
    is_text: bool,
    which: Which,
) -> (Vec<Item>, bool) {
    let t = ctx.transform;
    let prefix = if is_text { "text" } else { "icon" };
    let rotation_alignment = if is_text { res.text_rotation_alignment } else { res.icon_rotation_alignment };
    let rotate_with_map = rotation_alignment == "map";
    let pitch_with_map = if is_text { res.text_pitch_alignment == "map" } else { res.icon_pitch_alignment == "map" };
    let along_line = rotation_alignment != "viewport" && res.placement != "point";
    let zoom_ctx = (!is_text || along_line).then(|| ctx.eval_context(t.zoom));
    let has_icon_text_fit = !is_text
        && layer
            .layout(crate::expression::style::Layout::IconTextFit)
            .evaluate(zoom_ctx.as_ref().expect("icon zoom context"))
            .as_str()
            .is_some_and(|s| s != "none");
    let has_variable = (is_text || has_icon_text_fit)
        && !res.text_along_line()
        && [
            crate::expression::style::Layout::TextVariableAnchor,
            crate::expression::style::Layout::TextVariableAnchorOffset,
        ]
        .iter()
        .any(|&k| layer.layout_properties().is_set(k));
    // Layer-level layout values are evaluated at the map zoom (bucket values at the tile zoom).
    let keep_upright = along_line && {
        use crate::expression::style::Layout as K;
        let key = if is_text { K::TextKeepUpright } else { K::IconKeepUpright };
        layer.layout(key).evaluate(zoom_ctx.as_ref().expect("line zoom context")).is_truthy()
    };
    let has_sort_key = !layer.layout(crate::expression::style::Layout::SymbolSortKey).is_constant();
    let globe_warp = t.warp().filter(|w| w.perspective_marks());
    let mut sort_by_key = false;
    // Screen angle of the tile x axis (`u_rotate_symbol` / rotate-with-map label planes).
    let map_angle = t.bearing_rad;
    let mut items: Vec<Item> = Vec::new();
    let mut owner: Vec<usize> = Vec::new();
    let mut line_positions: Vec<Option<Vec<(P, f64)>>> = Vec::new();
    let mut tr_self: Option<P> = None;
    let mut tr_text: Option<P> = None;
    for &bi in order {
        let bucket = &buckets[bi];
        let symbols = if is_text { &bucket.text } else { &bucket.icon };
        if symbols.is_empty() || !placements[bi].iter().any(|p| if is_text { p.text } else { p.icon }) {
            continue;
        }
        let tile = bucket.tile;
        let to_tile = EXTENT / ctx.tile_px(&tile);
        // GL JS copies the shifted text anchor to the fitted icon. Its quad still
        // uses the icon's own rotation alignment.
        let update_text_fit_icon = !is_text && has_variable && has_icon_text_fit && !bucket.text.is_empty();
        let tr = if update_text_fit_icon {
            *tr_text.get_or_insert_with(|| ctx.translate(layer, "text", &tile))
        } else {
            *tr_self.get_or_insert_with(|| ctx.translate(layer, prefix, &tile))
        };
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
        // Keep only visible owners. One-based indices leave zero for a hidden symbol.
        owner.clear();
        owner.resize(symbols.len(), 0);
        let mut any_visible = false;
        let (listed, all) = match which {
            #[cfg(feature = "gpu-prototype")]
            Which::Listed(shown) => (Some(shown[bi].iter().map(|&i| i as usize).collect::<Vec<_>>()), 0..0),
            _ => (None, 0..bucket.instances.len()),
        };
        for ii in listed.iter().flatten().copied().chain(all) {
            if let Which::If(include) = which
                && !include(bi, ii)
            {
                continue;
            }
            let (inst, p) = (&bucket.instances[ii], &placements[bi][ii]);
            let horizontal_hidden = p.orientation == Some(WritingMode::Vertical);
            let vertical_hidden = matches!(p.orientation, Some(WritingMode::Horizontal | WritingMode::HorizontalOnly));
            if is_text {
                // `markUsedJustification`: the shaping of the placed anchor's justification (or
                // the vertical one); without such a shaping every shaping stays in use.
                let used =
                    p.variable.as_deref().map(|v| match (p.orientation, shaping::anchor_justification(v.anchor)) {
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
                        any_visible = true;
                    }
                }
                if let Some(s) = inst.vertical_text {
                    if p.text && !vertical_hidden && in_use(s) {
                        owner[s] = ii + 1;
                        any_visible = true;
                    } else {
                        owner[s] = 0;
                    }
                }
            } else {
                let use_horizontal = !(has_icon_text_fit && inst.vertical_icon.is_some() && horizontal_hidden);
                if let Some(s) = inst.icon {
                    if p.icon && use_horizontal {
                        owner[s] = ii + 1;
                        any_visible = true;
                    } else {
                        owner[s] = 0;
                    }
                }
                if let Some(s) = inst.vertical_icon {
                    if p.icon && !use_horizontal {
                        owner[s] = ii + 1;
                        any_visible = true;
                    } else {
                        owner[s] = 0;
                    }
                }
            }
        }
        if !any_visible {
            continue;
        }
        let projector = LineProjector::new_with_pitch(ctx, bucket, translation, pitch_with_map && along_line);
        let size_data = if is_text { &bucket.text_size } else { &bucket.icon_size };
        let text_size = &bucket.text_size;
        // In the order of the symbols, those of the listed instances.
        let listed: Option<Vec<usize>> = listed.map(|instances: Vec<usize>| {
            let symbols = |ii: usize| {
                let inst = &bucket.instances[ii];
                let [a, b, c] = if is_text { inst.text } else { [inst.icon, None, None] };
                [a, b, c, if is_text { inst.vertical_text } else { inst.vertical_icon }].into_iter().flatten()
            };
            let mut listed: Vec<usize> = instances.into_iter().flat_map(symbols).collect();
            listed.sort_unstable();
            listed.dedup();
            listed
        });
        let all = if listed.is_some() { 0..0 } else { 0..symbols.len() };
        let in_order = || listed.iter().flatten().copied().chain(all.clone());
        if !along_line {
            items.reserve(in_order().filter(|&si| owner[si] != 0).count());
        }
        // `updateLineLabels`: in symbol order, a horizontal label too steep for its line hands
        // over to the vertical one that follows it.
        if along_line {
            line_positions.clear();
            line_positions.resize(symbols.len(), None);
            let mut use_vertical = false;
            let rotate_to_line = res.text_rotation_alignment == "map";
            // Cull anchors against the placement view, even when the framebuffer
            // omits its margin. A long label can still reach into the output.
            let buf = 256.0 / t.pixel_ratio + placement_margin;
            for si in in_order() {
                let sym = &symbols[si];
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
        let sorted =
            bucket.sort_features_by_y.then(|| super::placement::sorted_symbol_indexes(bucket, t.heading_rad()));
        let natural = sorted.is_none().then(in_order).into_iter().flatten();
        let ordered = sorted.iter().flat_map(|order| order.iter()).flat_map(|&ii| {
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
        for si in natural.chain(ordered) {
            let Some(ii) = owner[si].checked_sub(1) else { continue };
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
                let height_m = res.height_offset(bucket, sym.feature);
                let elevated = !bucket.screen_points && (height_m != 0.0 || res.height_anchor_absolute);
                let pitched = globe_warp.filter(|_| pitch_with_map && !elevated);
                let project_point = |anchor: P| -> (P, f64) {
                    if elevated {
                        let t_anchor = [anchor[0] + translation[0], anchor[1] + translation[1]];
                        let (s, dr, _, _) =
                            t.world_to_screen_elevated(to_world(t_anchor), height_m, res.height_anchor_absolute);
                        ([s[0] / t.pixel_ratio, s[1] / t.pixel_ratio], dr)
                    } else {
                        (projector.project(anchor), 1.0)
                    }
                };
                let base = if pitched.is_some() {
                    [sym.anchor[0] + translation[0], sym.anchor[1] + translation[1]]
                } else {
                    project_point(sym.anchor).0
                };
                let map_aligned_angle = if globe_warp.is_some() && !pitch_with_map {
                    let east = project_point([sym.anchor[0] + 1.0, sym.anchor[1]]).0;
                    (east[1] - base[1]).atan2(east[0] - base[0])
                } else {
                    map_angle
                };
                if rotate_with_map {
                    symbol_rotation = map_aligned_angle;
                }
                let shift_source = if is_text {
                    has_variable.then_some(placement.variable.as_deref())
                } else if update_text_fit_icon {
                    Some(placement.variable.as_deref())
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
                        let a_tile = if bucket.screen_points { sym.anchor } else { sym.anchor.map(int16) };
                        let t_anchor = [a_tile[0] + translation[0], a_tile[1] + translation[1]];
                        // GL JS leaves the translation out for labels that lie on the map.
                        let (base_pt, dr) = if elevated {
                            project_point(a_tile)
                        } else {
                            (
                                if pitched.is_some() { [0.0; 2] } else { projector.project(a_tile) },
                                globe_dist_ratio(if pitched.is_some() { a_tile } else { t_anchor }),
                            )
                        };
                        let persp =
                            if globe_warp.is_some() || elevated { (0.5 + 0.5 * dr).clamp(0.0, 4.0) } else { 1.0 };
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
                        let (h, vv) = shaping::anchor_alignment(v.anchor);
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
                                tshift = rotate(tshift, -t.heading_rad());
                            }
                            [t_anchor[0] + tshift[0], t_anchor[1] + tshift[1]]
                        } else {
                            let shift = if res.text_rotation_alignment == "map" {
                                rotate(shift, map_aligned_angle)
                            } else {
                                shift
                            };
                            [base_pt[0] + shift[0], base_pt[1] + shift[1]]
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
            let sort_key = bucket.features[sym.feature].sort_key().unwrap_or(0.0);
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
    if sort_by_key {
        sort_items(&mut items);
    }
    (items, sort_by_key)
}

#[cfg(feature = "scene-capture")]
#[expect(clippy::too_many_arguments)]
fn capture_scene_labels(
    target: &Target,
    layer: &Layer,
    ctx: &Ctx,
    res: &Resolved,
    buckets: &[Rc<SymbolBucket>],
    order: &[usize],
    items: &[Item],
    scene: &mut crate::Scene,
) {
    let t = ctx.transform;
    let has_variable = !res.text_along_line()
        && [
            crate::expression::style::Layout::TextVariableAnchor,
            crate::expression::style::Layout::TextVariableAnchorOffset,
        ]
        .iter()
        .any(|&k| layer.layout_properties().is_set(k));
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
    for item in items {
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
            let color_v = ctx.paint(layer, crate::expression::style::Paint::TextColor, Some(&feature.f), &bucket.tile);
            let opacity =
                num(&ctx.paint(layer, crate::expression::style::Paint::TextOpacity, Some(&feature.f), &bucket.tile));
            if opacity <= 0.01 {
                continue;
            }
            let fill = color(&color_v, opacity);
            let halo_w =
                num(&ctx.paint(layer, crate::expression::style::Paint::TextHaloWidth, Some(&feature.f), &bucket.tile));
            let halo = (halo_w > 0.0).then(|| {
                let hc =
                    ctx.paint(layer, crate::expression::style::Paint::TextHaloColor, Some(&feature.f), &bucket.tile);
                crate::scene::rgba8(color(&hc, opacity))
            });
            scene.push_label(
                layer.index,
                feature.text.to_string(),
                anchor,
                label_layout(bucket, fi),
                crate::scene::rgba8(fill),
                halo,
                feature.sort_key().unwrap_or(0.0),
            );
        }
    }
}

#[expect(clippy::too_many_arguments)]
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
    let rotation_alignment = if is_text { res.text_rotation_alignment } else { res.icon_rotation_alignment };
    let rotate_with_map = rotation_alignment == "map";
    let pitch_with_map = if is_text { res.text_pitch_alignment == "map" } else { res.icon_pitch_alignment == "map" };
    let is_offset = layer.layout_properties().is_set(crate::expression::style::Layout::IconOffset);
    let (items, sort_by_key) =
        collect_pass_items(layer, ctx, placement_margin, res, buckets, placements, order, is_text, Which::All);

    #[cfg(feature = "scene-capture")]
    if is_text && let Some(scene) = scene {
        capture_scene_labels(target, layer, ctx, res, buckets, order, &items, scene);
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
    let style = PassStyle::new(layer, &env.context(), is_text, pitch_with_map, pass.halo_const);

    // GL projects CSS coordinates into the integer drawing buffer. At
    // fractional DPR the effective x and y scales can differ. Keep the
    // requested DPR for shader parameters such as SDF smoothing.
    let screen_scale = screen_scale(t, target.w, target.h);

    // For animated symbols, find blocks touched by both directions
    // before shading. Most quads can still use the normal SIMD path.
    #[cfg(simd)]
    let k = crate::render::x4::K::new();
    loop {
        let survey = fades.as_ref().is_some_and(|f| f.survey);
        // Each tile is drawn (halo pass, then fill pass) before the next; with sort keys the
        // segments of all tiles interleave.
        for group in Item::groups(&items, sort_by_key) {
            let bucket = &buckets[group[0].bucket];
            for m in style.modes(bucket) {
                // The pass fixes paint, gamma and mode. Scale and fade opacity
                // can still vary between adjacent symbols.
                let mut fixed_params = None;
                for item in group {
                    if survey && (item.opacity <= 0. || item.opacity >= 1.) {
                        continue;
                    }
                    draw_symbol(
                        target,
                        fades.as_mut(),
                        &mut pass,
                        &mut fixed_params,
                        ctx,
                        res,
                        bucket,
                        item,
                        rotate_with_map,
                        pitch_with_map,
                        is_offset,
                        screen_scale,
                        &m,
                        #[cfg(simd)]
                        &k,
                    );
                }
            }
        }
        match &mut fades {
            Some(f) if f.survey => f.finish_survey(),
            _ => break,
        }
    }
}

/// What decides how the buckets of a pass are drawn.
struct PassStyle {
    is_text: bool,
    pitch_with_map: bool,
    tilted: bool,
    halo_const: Option<f64>,
    glyph_overlap: bool,
    icon_size_const: f64,
}

impl PassStyle {
    fn new(
        layer: &Layer,
        eval_ctx: &crate::expression::EvalContext,
        is_text: bool,
        pitch_with_map: bool,
        halo_const: Option<f64>,
    ) -> Self {
        use crate::expression::style::Layout as K;
        let constant = |n: K| {
            let value = layer.layout(n);
            if value.is_feature_constant() { num(&value.evaluate(eval_ctx)) } else { 0.0 }
        };
        let letter_spacing = if is_text { constant(K::TextLetterSpacing) } else { 0.0 };
        let glyph_overlap = letter_spacing * ONE_EM < 0.0 || halo_const.unwrap_or(f64::INFINITY) > 1.0;
        let tilted = eval_ctx.globals().pitch != 0.;
        let icon_size_const = if is_text { 0.0 } else { constant(K::IconSize) };
        Self { is_text, pitch_with_map, tilted, halo_const, glyph_overlap, icon_size_const }
    }

    fn modes(&self, bucket: &SymbolBucket) -> impl Iterator<Item = Mode> + use<> {
        let is_text = self.is_text;
        let is_sdf = is_text || bucket.sdf_icons;
        let halo = is_sdf && self.halo_const.unwrap_or(1.0) != 0.0;
        // Glyphs are always LINEAR; images inside text only when transformed or sized by zoom.
        let linear = self.pitch_with_map
            || self.tilted
            || if is_text {
                matches!(
                    bucket.text_size,
                    super::layout::SizeData::Camera { .. } | super::layout::SizeData::Composite { .. }
                )
            } else {
                is_sdf || self.icon_size_const != 1.0 || bucket.icons_need_linear
            };
        let filter = if linear { Filter::Linear } else { Filter::Nearest };
        Mode { halo, plain: true, is_text, filter }.passes(self.glyph_overlap || bucket.has_cursive_text)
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
#[expect(clippy::large_enum_variant)]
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
            let plan = slot.get_or_init(|| std::sync::Arc::new(layer.property_plan(keys)));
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

/// Default SDF edge gamma for icons (matching GL JS).
pub(super) const ICON_EDGE_GAMMA: f32 = 0.105;

/// Base SDF antialiasing width in device pixels for a text or icon pass. Symbols that lie on tilted ground
/// are foreshortened by the pitch, so that one pixel covers more of them (`u_gamma_scale`).
#[inline]
pub(super) fn sdf_gamma_base(ctx: &Ctx, is_text: bool, pitch_with_map: bool) -> f32 {
    let edge = if is_text { ctx.text_quality.edge_gamma() } else { ICON_EDGE_GAMMA };
    let edge = edge / ctx.transform.pixel_ratio as f32;
    if pitch_with_map && ctx.pitch != 0. { edge / ctx.pitch.to_radians().cos() as f32 } else { edge }
}

/// Convert `SizeData::shader_size` to the quad scale factor (glyphs are laid out at 24px).
#[inline]
pub(super) fn symbol_font_scale(size: f64, is_text: bool) -> f64 {
    if is_text { size / 24.0 } else { size }
}

/// How much the distance of a label's anchor on a globe (or elevated above the ground) changes its size.
fn globe_size(
    ctx: &Ctx,
    res: &Resolved,
    bucket: &SymbolBucket,
    sym: &PlacedSymbol,
    item: &Item,
    pitch_with_map: bool,
) -> f64 {
    let t = ctx.transform;
    let height_m = res.height_offset(bucket, sym.feature);
    let elevated = !bucket.screen_points && (height_m != 0.0 || res.height_anchor_absolute);
    if elevated {
        let world =
            ctx.tile_to_world(&bucket.tile)([sym.anchor[0] + item.translation[0], sym.anchor[1] + item.translation[1]]);
        let (_, dr, _, _) = t.world_to_screen_elevated(world, height_m, res.height_anchor_absolute);
        let distance_ratio = if pitch_with_map { 1.0 / dr.max(1e-6) } else { dr };
        return (0.5 + 0.5 * distance_ratio).clamp(0.0, 4.0);
    }
    let Some(warp) = t.warp().filter(|w| w.perspective_marks()) else { return 1. };
    let world =
        ctx.tile_to_world(&bucket.tile)([sym.anchor[0] + item.translation[0], sym.anchor[1] + item.translation[1]]);
    let dr = warp.globe_perspective_scale(world.map(|v| v / t.world_size));
    let distance_ratio = if pitch_with_map { 1.0 / dr.max(1e-6) } else { dr };
    (0.5 + 0.5 * distance_ratio).clamp(0.0, 4.0)
}

/// The tile coordinates and the angle of a quad that lies on the ground of a globe.
fn on_ground(ctx: &Ctx, bucket: &SymbolBucket, item: &Item, (at, angle): (P, f64), rotate_with_map: bool) -> (P, f64) {
    if let Positions::Tile(..) = item.positions {
        return (at, angle + if rotate_with_map { 0.0 } else { -ctx.transform.heading_rad() });
    }
    // Along a line, the anchor and angle are specific to each glyph.
    let to_tile = EXTENT / ctx.tile_px(&bucket.tile);
    (at.map(|x| x * to_tile), angle)
}

#[expect(clippy::too_many_arguments)]
fn draw_symbol(
    target: &mut Target,
    mut fades: Option<&mut SymbolFades>,
    pass: &mut PassPaint<'_, '_>,
    fixed_params: &mut Option<([u32; 2], SdfParams)>,
    ctx: &Ctx,
    res: &Resolved,
    bucket: &SymbolBucket,
    item: &Item,
    rotate_with_map: bool,
    pitch_with_map: bool,
    is_offset: bool,
    screen_scale: P,
    m: &Mode,
    #[cfg(simd)] k: &crate::render::x4::K,
) {
    let t = ctx.transform;
    let (sym, mut size) = item.symbol_and_size(bucket, m.is_text, t.zoom);
    let globe_warp = t.warp().filter(|w| w.perspective_marks());
    let to_world = ctx.tile_to_world(&bucket.tile);
    if !is_offset {
        size *= globe_size(ctx, res, bucket, sym, item, pitch_with_map);
    }
    let font_scale = symbol_font_scale(size, m.is_text);
    // The globe shader scales this width by each pixel's depth.
    let gamma_base = sdf_gamma_base(ctx, m.is_text, pitch_with_map);
    let fs = font_scale as f32;
    let globe_pitched = globe_warp.filter(|_| pitch_with_map);
    let uniform_sincos = item.uniform_sincos();
    let axes = (t.roll_deg != 0. && !rotate_with_map && matches!(item.positions, Positions::Tile(..)))
        .then(|| super::ground_axes(ctx));
    let pitched = |warp: &crate::reproject::Warp, at: (P, f64)| {
        // With axes of its own, the label turns only by the angle of its glyphs.
        let (anchor, angle) = if axes.is_some() { at } else { on_ground(ctx, bucket, item, at, rotate_with_map) };
        let world = to_world(anchor);
        let to_tile = EXTENT / ctx.tile_px(&bucket.tile);
        let scale = warp.globe_pitched_correction(world.map(|x| x / t.world_size)) * to_tile;
        (anchor, scale, angle.sin_cos())
    };
    // All the quads of a point label share a tile anchor and rotation.
    let uniform_pitched = match (globe_pitched, &item.positions) {
        (Some(warp), Positions::Tile(anchor, angle)) => Some(pitched(warp, (*anchor, *angle))),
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
    for placed in item.quads(bucket, sym) {
        let q = placed.quad;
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
        let mut inverse_depth = [1.0f32; 4];
        let pts = if let Some(warp) = globe_pitched {
            let (anchor_tile, proj_scale, rotation) =
                uniform_pitched.unwrap_or_else(|| pitched(warp, (placed.pos, placed.angle)));
            let offsets = placed.offsets(font_scale, rotation);
            let pts: [P; 4] = std::array::from_fn(|i| {
                let [x, y] = offsets[i];
                let r = axes.map_or([x, y], |[east, south]| [0, 1].map(|k| x * east[k] + y * south[k]));
                let world = to_world([anchor_tile[0] + r[0] * proj_scale, anchor_tile[1] + r[1] * proj_scale]);
                let (screen, scale) = warp.globe_symbol_vertex(world.map(|s| s / t.world_size));
                inverse_depth[i] = scale;
                screen
            });
            if pts.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                continue;
            }
            pts
        } else {
            let rotation = uniform_sincos.unwrap_or_else(|| (placed.angle + item.symbol_rotation).sin_cos());
            placed.screen_corners(font_scale, rotation, screen_scale)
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
        let rect = placed.texture_patch().rect;
        // Fast direct blit for axis-aligned non-SDF color icons (no triangle split, hoisted UV).
        if !crossfade
            && globe_pitched.is_none()
            && let Tex::Image(img) = &q.tex
            && !img.sdf
            && icon::draw_axis_aligned_icon(target, img, &pts, rect, m.filter, paint.opacity * item.opacity)
        {
            continue;
        }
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
                draw_sdf_glyph_direct(
                    target,
                    g,
                    &pts,
                    rect,
                    params,
                    m,
                    #[cfg(simd)]
                    k,
                );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph_quad() -> Quad {
        let glyph = super::super::glyphs::Glyph {
            bitmap: vec![],
            bw: 0,
            bh: 0,
            metrics: Default::default(),
            double: false,
            reserved: false,
        };
        Quad {
            corners: [[-32, -64], [32, -64], [-32, 64], [32, 64]],
            tex: Tex::Glyph(Rc::new(glyph)),
            glyph_offset_x: 0.,
            section: 0,
        }
    }

    #[test]
    fn ordinary_glyph_matches_a_full_patch_for_each_quantized_corner() {
        let mut quad = glyph_quad();
        quad.corners = [[-39, -52], [29, -67], [-30, 68], [37, 54]];
        let full = IconPatch::full(&quad.tex);
        let glyph = PositionedQuad { quad: &quad, patch: None, pos: [10., 20.], angle: 0. };
        let patched = PositionedQuad { patch: Some(&full), ..glyph };
        for rotation in [(0., 1.), 0.7_f64.sin_cos()] {
            assert_eq!(
                glyph.screen_corners(0.625, rotation, [1.5, 2.]),
                patched.screen_corners(0.625, rotation, [1.5, 2.])
            );
        }
    }

    #[test]
    fn rotated_patch_preserves_fixed_offsets_and_per_axis_minimum_scale() {
        let quad = glyph_quad();
        let patch = IconPatch {
            pixel_offset_tl: [-8, -16],
            pixel_offset_br: [24, 32],
            min_font_scale: [512, 128],
            ..IconPatch::full(&quad.tex)
        };
        let placed = PositionedQuad { quad: &quad, patch: Some(&patch), pos: [10., 20.], angle: 0. };
        // At scale 1 the horizontal minimum doubles the width. Then rotate 90 degrees
        // and account for the two different pixel scales of a fractional-DPR buffer.
        assert_eq!(placed.screen_corners(1., (1., 0.), [1.5, 2.]), [[19.5, 35.], [19.5, 47.], [9., 35.], [9., 47.]]);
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
