//! Drawing symbol layers (`draw_symbol.ts` + the `symbol_sdf` / `symbol_icon` /
//! `symbol_text_and_icon` shaders): glyph and icon quads rasterized with the GL rules.

use super::icon_fade::IconFades;
use super::layout::{PlacedSymbol, Resolved, SymbolBucket, int16};
use super::placement::InstancePlacement;
use super::projection::LineProjector;
use super::shaping::{self, ONE_EM, Tex, WritingMode};
use crate::expression::Value;
use crate::image::Filter;
use crate::render::raster::{self, Rgba, Target};
use crate::render::{Ctx, EXTENT, color, num};
use crate::style::{Layer, PropValue};
use crate::tile::{RenderTile, Transform};
use std::borrow::Cow;
use std::rc::Rc;

type P = [f64; 2];

/// One placed symbol to draw: bucket, symbol and where its quads go.
struct Item {
    outgoing_icon: bool,
    opacity: f32,
    bucket: usize,
    symbol: usize,
    sort_key: f64,
    /// Per-quad label-plane point and angle (line labels); otherwise the anchor for all quads.
    positions: Vec<(P, f64)>,
    /// Tile-space translation (for globe perspective ratio evaluation).
    translation: P,
    /// For globe `pitch-alignment: map`, the tile-space anchor (with translation & variable shift).
    pitched_tile_anchor: Option<P>,
    /// Per-symbol screen rotation for `rotation-alignment: map` on a globe (varies by longitude/latitude).
    symbol_rotation: f64,
}

/// Fragment paint of a symbol (per feature/section).
struct Paint {
    fill: Rgba,
    halo: Rgba,
    opacity: f32,
    halo_width: f32,
    halo_blur: f32,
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

pub fn draw_symbol_layer(
    target: &mut Target,
    layer: &Layer,
    ctx: &Ctx,
    placement_margin: f64,
    buckets: &[Rc<SymbolBucket>],
    placements: &[Vec<InstancePlacement>],
) {
    let Some(first) = buckets.first() else { return };
    let res = Resolved::for_view(layer, ctx, &first.tile);
    let constant_or = |name: &str, default: f64| {
        let p = layer.paint(name);
        if p.is_feature_constant() { num(&ctx.paint(layer, name, None, &first.tile)) } else { default }
    };
    let compare = tile_draw_order(ctx.transform);
    let mut order: Vec<usize> = (0..buckets.len()).collect();
    order.sort_by(|&a, &b| compare(&buckets[a].tile, &buckets[b].tile));
    if constant_or("icon-opacity", 1.0) != 0.0 {
        draw_pass(target, layer, ctx, placement_margin, &res, buckets, placements, &order, false);
    }
    if constant_or("text-opacity", 1.0) != 0.0 {
        draw_pass(target, layer, ctx, placement_margin, &res, buckets, placements, &order, true);
    }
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
) {
    let t = ctx.transform;
    let prefix = if is_text { "text" } else { "icon" };
    let rotation_alignment = if is_text { &res.text_rotation_alignment } else { &res.icon_rotation_alignment };
    let rotate_with_map = rotation_alignment == "map";
    let pitch_with_map = if is_text { res.text_pitch_alignment == "map" } else { res.icon_pitch_alignment == "map" };
    let along_line = rotation_alignment != "viewport" && res.placement != "point";
    let has_variable =
        ["text-variable-anchor", "text-variable-anchor-offset"].iter().any(|k| layer.layout_properties().is_set(*k));
    // Layer-level layout values are evaluated at the map zoom (bucket values at the tile zoom).
    let lay_now = |n: &str| layer.layout(n).evaluate(&ctx.eval_context(t.zoom));
    let has_icon_text_fit = lay_now("icon-text-fit").as_str().is_some_and(|s| s != "none");
    let keep_upright = {
        use crate::expression::style::Layout as K;
        let key = if is_text { K::TextKeepUpright } else { K::IconKeepUpright };
        layer.layout(key).evaluate(&ctx.eval_context(t.zoom)).is_truthy()
    };
    let has_sort_key = !layer.layout("symbol-sort-key").is_constant();
    let is_offset = layer.layout_properties().is_set("icon-offset");
    let globe_warp = t.warp().filter(|w| w.is_globe());
    let mut sort_by_key = false;
    // Screen angle of the tile x axis (`u_rotate_symbol` / rotate-with-map label planes).
    let map_angle = t.bearing_rad;
    let mut items: Vec<Item> = Vec::new();
    for &bi in order {
        let bucket = &buckets[bi];
        let symbols = if is_text { &bucket.text } else { &bucket.icon };
        if symbols.is_empty() {
            continue;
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
        // Symbol index → (instance, whether this symbol is the one drawn for it).
        let mut owner: Vec<Option<(usize, bool)>> = vec![None; symbols.len()];
        for (ii, inst) in bucket.instances.iter().enumerate() {
            let p = &placements[bi][ii];
            let horizontal_hidden = p.orientation == Some(WritingMode::Vertical);
            let vertical_hidden = matches!(p.orientation, Some(WritingMode::Horizontal | WritingMode::HorizontalOnly));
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
                    owner[*s] = Some((ii, visible || owner[*s].is_some_and(|o| o.1)));
                }
                if let Some(s) = inst.vertical_text {
                    owner[s] = Some((ii, p.text && !vertical_hidden && in_use(s)));
                }
            } else {
                let use_horizontal = !(has_icon_text_fit && inst.vertical_icon.is_some() && horizontal_hidden);
                if let Some(s) = inst.icon {
                    owner[s] = Some((ii, p.icon && use_horizontal));
                }
                if let Some(s) = inst.vertical_icon {
                    owner[s] = Some((ii, p.icon && !use_horizontal));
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
                let visible = owner[si].is_some_and(|o| o.1);
                if !visible || (sym.writing_mode == WritingMode::Vertical && !use_vertical) {
                    continue;
                }
                use_vertical = false;
                let a = projector.screen_of(projector.project([int16(sym.anchor[0]), int16(sym.anchor[1])]));
                if !a[0].is_finite() || a[0] < -buf || a[0] > t.width + buf || a[1] < -buf || a[1] > t.height + buf {
                    continue;
                }
                let persp = if let Some(w) = globe_warp {
                    let t_pt = [int16(sym.anchor[0]) + translation[0], int16(sym.anchor[1]) + translation[1]];
                    let dr = globe_dist_ratio(t_pt);
                    if pitch_with_map {
                        let wp = to_world(t_pt);
                        let corr = w.globe_pitched_correction([wp[0] / t.world_size, wp[1] / t.world_size]);
                        (0.5 + 0.5 / dr.max(1e-6)).clamp(0.0, 4.0) * corr
                    } else {
                        (0.5 + 0.5 * dr).clamp(0.0, 4.0)
                    }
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
        let symbol_order: Vec<usize> = if bucket.sort_features_by_y {
            let mut v = Vec::new();
            for ii in super::placement::sorted_symbol_indexes(bucket, map_angle) {
                let inst = &bucket.instances[ii];
                if is_text {
                    for (k, s) in inst.text.iter().enumerate() {
                        if let Some(s) = s
                            && !inst.text[..k].contains(&Some(*s))
                        {
                            v.push(*s);
                        }
                    }
                    v.extend(inst.vertical_text);
                } else {
                    v.extend(inst.icon);
                    v.extend(inst.vertical_icon);
                }
            }
            v
        } else {
            (0..symbols.len()).collect()
        };
        for si in symbol_order {
            let Some((ii, true)) = owner[si] else { continue };
            let sym = &symbols[si];
            let inst = &bucket.instances[ii];
            let placement = &placements[bi][ii];
            let mut pitched_tile_anchor = None;
            let mut symbol_rotation = if rotate_with_map && !along_line { map_angle } else { 0.0 };
            let positions = if along_line {
                match line_positions[si].take() {
                    Some(p) => p,
                    None => continue,
                }
            } else {
                let base = projector.project(sym.anchor);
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
                        if let Some(warp) = globe_warp
                            && pitch_with_map
                        {
                            let wp = to_world(t_anchor);
                            let corr = warp.globe_pitched_correction([wp[0] / t.world_size, wp[1] / t.world_size]);
                            let px_to_tile = EXTENT / (512.0 * 2f64.powf(t.zoom - tile.overscaled_z as f64));
                            let mut tshift = [shift[0] * px_to_tile * corr, shift[1] * px_to_tile * corr];
                            if res.text_rotation_alignment != "map" {
                                tshift = rotate(tshift, -t.bearing_rad);
                            }
                            pitched_tile_anchor = Some([t_anchor[0] + tshift[0], t_anchor[1] + tshift[1]]);
                        }
                        let shift =
                            if res.text_rotation_alignment == "map" { rotate(shift, map_aligned_angle) } else { shift };
                        let base = projector.project(a_tile);
                        (
                            [base[0] + shift[0], base[1] + shift[1]],
                            vertical_angle(placement.orientation == Some(WritingMode::Vertical)),
                        )
                    }
                    None => {
                        if globe_warp.is_some() && pitch_with_map {
                            pitched_tile_anchor =
                                Some([sym.anchor[0] + translation[0], sym.anchor[1] + translation[1]]);
                        }
                        (base, vertical_angle(sym.writing_mode == WritingMode::Vertical))
                    }
                };
                vec![(point, glyph_angle); sym.quads.len()]
            };
            let sort_key = bucket.features[sym.feature].sort_key.unwrap_or(0.0);
            if has_sort_key && bucket.can_overlap {
                sort_by_key = true;
            }
            let opacity = placement.fade.map_or(1., |a| a[usize::from(!is_text)]);
            items.push(Item {
                outgoing_icon: placement.outgoing_icon,
                opacity,
                bucket: bi,
                symbol: si,
                sort_key,
                positions,
                translation,
                pitched_tile_anchor,
                symbol_rotation,
            });
        }
    }
    if sort_by_key {
        items.sort_by(|a, b| a.sort_key.partial_cmp(&b.sort_key).unwrap_or(std::cmp::Ordering::Equal));
    }

    if items.is_empty() {
        return;
    }
    let mut fades = (!is_text
        && !buckets.iter().any(|b| b.can_overlap || b.sdf_icons)
        && [true, false]
            .into_iter()
            .all(|out| items.iter().any(|i| i.outgoing_icon == out && i.opacity > 0. && i.opacity < 1.)))
    .then(|| IconFades::new(target.w, target.h));
    let lookup = |name: &str| ctx.images.contains_key(name);
    let env = ctx.eval_environment(t.zoom).with_image_lookup(&lookup);
    let mut pass = PassPaint::new(layer, is_text, ctx, &buckets[0], &env);
    let halo_const = pass.fixed[3].as_ref().map(num);
    let letter_spacing = if is_text && layer.layout("text-letter-spacing").is_feature_constant() {
        num(&lay_now("text-letter-spacing"))
    } else {
        0.0
    };
    let glyph_overlap = letter_spacing * ONE_EM < 0.0 || halo_const.unwrap_or(f64::INFINITY) > 1.0;
    let icon_size_const =
        if layer.layout("icon-size").is_feature_constant() { num(&lay_now("icon-size")) } else { 0.0 };

    // GL projects CSS coordinates into the integer drawing buffer. At
    // fractional DPR the effective x and y scales can differ. Keep the
    // requested DPR for shader parameters such as SDF smoothing.
    let screen_scale =
        if t.warp().is_none() { [target.w as f64 / t.width, target.h as f64 / t.height] } else { [t.pixel_ratio; 2] };

    // For animated bitmap icons, find blocks touched by both directions
    // before shading. Most quads can still use the normal SIMD path.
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
            pass.set_tile(Ctx::canonical(&bucket.tile));
            let mode = Mode { halo: has_halo, plain: true, is_text, filter };
            for m in mode.passes(glyph_overlap || bucket.has_cursive_text) {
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
struct PassPaint<'a, 'env> {
    layer: &'a Layer,
    props: [&'a PropValue; 5],
    fixed: [Option<Value>; 5],
    scan: Option<crate::expression::plan::PropertyScan<'env>>,
}

impl<'a: 'env, 'env> PassPaint<'a, 'env> {
    fn new(
        layer: &'a Layer,
        is_text: bool,
        ctx: &Ctx,
        bucket: &SymbolBucket,
        env: &crate::expression::Environment<'env>,
    ) -> Self {
        use crate::expression::style::Paint as PaintKey;
        let keys = if is_text {
            [
                PaintKey::TextColor,
                PaintKey::TextHaloColor,
                PaintKey::TextOpacity,
                PaintKey::TextHaloWidth,
                PaintKey::TextHaloBlur,
            ]
        } else {
            [
                PaintKey::IconColor,
                PaintKey::IconHaloColor,
                PaintKey::IconOpacity,
                PaintKey::IconHaloWidth,
                PaintKey::IconHaloBlur,
            ]
        };
        let props = keys.map(|k| layer.paint(k));
        let fixed = props.map(|p| p.is_feature_constant().then(|| ctx.eval(p, None, &bucket.tile, ctx.transform.zoom)));
        let scan = if fixed.iter().all(Option::is_some) {
            None
        } else {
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
            slot.get_or_init(|| layer.prepare_properties(keys).map(Box::new)).as_ref().map(|plan| plan.scan(env))
        };
        Self { layer, props, fixed, scan }
    }

    fn set_tile(&mut self, tile: crate::expression::CanonicalTileId) {
        if let Some(scan) = &mut self.scan {
            scan.set_tile(tile);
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
    let override_color = if is_text { feature.text_colors.get(section).copied().flatten() } else { None };
    if let Some(scan) = pass.scan.as_mut() {
        let row = scan.evaluate_with_state(&feature.f.feature, ctx.feature_state(pass.layer, &feature.f));
        let fill = match override_color {
            Some(c) => color(&Value::Color(c), 1.0),
            None => color(&row[0], 1.0),
        };
        return Paint {
            fill,
            halo: color(&row[1], 1.0),
            opacity: num(&row[2]) as f32,
            halo_width: num(&row[3]) as f32,
            halo_blur: num(&row[4]) as f32,
        };
    }
    let p = |i: usize| match &pass.fixed[i] {
        Some(v) => Cow::Borrowed(v),
        None => {
            Cow::Owned(ctx.eval_paint(pass.layer, pass.props[i], Some(&feature.f), &bucket.tile, ctx.transform.zoom))
        }
    };
    let mut fill = p(0);
    if let Some(c) = override_color {
        fill = Cow::Owned(Value::Color(c));
    }
    Paint {
        fill: color(&fill, 1.0),
        halo: color(&p(1), 1.0),
        opacity: num(&p(2)) as f32,
        halo_width: num(&p(3)) as f32,
        halo_blur: num(&p(4)) as f32,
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
    let byte = |n| f32x4_div(f32x4_convert_u32x4(v128_and(u32x4_shr(pixels, n), u32x4_splat(255))), f32x4_splat(255.));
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

#[allow(clippy::too_many_arguments)]
fn draw_symbol(
    target: &mut Target,
    mut fades: Option<&mut IconFades>,
    pass: &mut PassPaint<'_, '_>,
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
) {
    let t = ctx.transform;
    let dpr = t.pixel_ratio;
    let mut size = size_data.shader_size(t.zoom, sym.size) as f32 as f64;
    let globe_warp = t.warp().filter(|w| w.is_globe());
    let to_world = ctx.tile_to_world(&bucket.tile);
    let mut gamma_scale_factor = 1.0f32;
    if let Some(warp) = globe_warp {
        let wp = to_world([sym.anchor[0] + item.translation[0], sym.anchor[1] + item.translation[1]]);
        let dr = warp.globe_perspective_scale([wp[0] / t.world_size, wp[1] / t.world_size]);
        let distance_ratio = if pitch_with_map { 1.0 / dr.max(1e-6) } else { dr };
        let persp_ratio = (0.5 + 0.5 * distance_ratio).clamp(0.0, 4.0);
        if !is_offset {
            size *= persp_ratio;
        }
        if pitch_with_map {
            gamma_scale_factor = (1.0 / dr.max(1e-6)) as f32;
        }
    }
    let font_scale = if m.is_text { size / 24.0 } else { size };
    let mut paint_cache: Option<(usize, Paint)> = None;
    for (qi, q) in sym.quads.iter().enumerate() {
        let Some(&(pos, glyph_angle)) = item.positions.get(qi) else { continue };
        if paint_cache.as_ref().is_none_or(|c| c.0 != q.section) {
            paint_cache = Some((q.section, paint_for(pass, ctx, bucket, sym, q.section, m.is_text)));
        }
        let paint = &paint_cache.as_ref().unwrap().1;
        let total_opacity = paint.opacity * item.opacity;
        if total_opacity < 0.1 {
            continue;
        }
        let pxo = |v: f64| int16(v * 16.0) / 16.0;
        let mfs = [int16(q.min_font_scale[0] * 256.0) / 256.0, int16(q.min_font_scale[1] * 256.0) / 256.0];
        let scale = [mfs[0].max(font_scale), mfs[1].max(font_scale)];
        let y = q.glyph_offset[1];
        let (tl, br) = (q.pixel_offset_tl, q.pixel_offset_br);
        let pts = if let Some(warp) = globe_warp.filter(|_| pitch_with_map) {
            let to_tile = EXTENT / ctx.tile_px(&bucket.tile);
            let (anchor_tile, angle) = match item.pitched_tile_anchor {
                Some(a) => (a, glyph_angle + if rotate_with_map { 0.0 } else { -t.bearing_rad }),
                None => ([pos[0] * to_tile, pos[1] * to_tile], glyph_angle),
            };
            let aw = to_world(anchor_tile);
            let am = [aw[0] / t.world_size, aw[1] / t.world_size];
            let proj_scale = warp.globe_pitched_correction(am) * to_tile;
            let (sin, cos) = angle.sin_cos();
            let corner = |i: usize, px: P| {
                let o = q.corners[i];
                let off = [int16(js_round32(o[0] * 32.0)) / 32.0, int16(js_round32((y + o[1]) * 32.0)) / 32.0];
                let v = [off[0] * scale[0] + pxo(px[0]), off[1] * scale[1] + pxo(px[1])];
                let r = [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos];
                t.world_to_screen(to_world([anchor_tile[0] + r[0] * proj_scale, anchor_tile[1] + r[1] * proj_scale]))
            };
            let pts = [corner(0, tl), corner(1, [br[0], tl[1]]), corner(2, [tl[0], br[1]]), corner(3, br)];
            if pts.iter().any(|p| !(p[0].is_finite() && p[1].is_finite())) {
                continue;
            }
            pts
        } else {
            let angle = glyph_angle + item.symbol_rotation;
            let (sin, cos) = angle.sin_cos();
            let corner = |i: usize, px: P| {
                let o = q.corners[i];
                let off = [int16(js_round32(o[0] * 32.0)) / 32.0, int16(js_round32((y + o[1]) * 32.0)) / 32.0];
                let v = [off[0] * scale[0] + pxo(px[0]), off[1] * scale[1] + pxo(px[1])];
                let r = [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos];
                [(pos[0] + r[0]) * screen_scale[0], (pos[1] + r[1]) * screen_scale[1]]
            };
            [corner(0, tl), corner(1, [br[0], tl[1]]), corner(2, [tl[0], br[1]]), corner(3, br)]
        };
        let crossfade = if let Some(f) = fades.as_deref_mut() {
            let overlap = !q.is_sdf && item.opacity < 1. && f.visit(pts, target.clip, item.outgoing_icon);
            if f.survey {
                continue;
            }
            overlap
        } else {
            false
        };
        let [rx, ry, rw, rh] = q.rect.map(|v| v as f32);
        let uv = [[rx, ry], [rx + rw, ry], [rx, ry + rh], [rx + rw, ry + rh]];
        let gamma_base = 0.105 * gamma_scale_factor / dpr as f32;
        let fs = font_scale as f32;
        let sdf = q.is_sdf;
        let gamma = gamma_base / fs;
        let gamma_halo = (paint.halo_blur * 1.19 / 8.0 + gamma_base) / fs;
        let inner = 0.75 + gamma_halo;
        let edge = (6.0 - paint.halo_width / fs) / 8.0;
        // Below both active smoothstep edges the premultiplied source is transparent.
        let cutoff = if !(gamma > 0.0 && gamma.is_finite())
            || (m.halo && !(gamma_halo > 0.0 && gamma_halo.is_finite() && edge.is_finite()))
        {
            f32::NEG_INFINITY
        } else if m.halo {
            (edge - gamma_halo).min(0.75 - gamma)
        } else {
            0.75 - gamma
        };
        let mut shade = |v: &[f32; 2]| -> Option<Rgba> {
            let s = sample(&q.tex, v[0], v[1], m.filter);
            if !sdf {
                return Some(s.map(|c| c * total_opacity));
            }
            let dist = s[3];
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
        if crossfade && let Some(fades) = fades.as_deref_mut() {
            let mut blend = |t: &mut Target, i: usize, c| fades.blend(t, i, c, item.opacity, item.outgoing_icon);
            raster::triangle_with_blend(
                target,
                None,
                [pts[0], pts[2], pts[1]],
                [uv[0], uv[2], uv[1]],
                &mut shade,
                &mut blend,
            );
            raster::triangle_with_blend(
                target,
                None,
                [pts[1], pts[2], pts[3]],
                [uv[1], uv[2], uv[3]],
                &mut shade,
                &mut blend,
            );
            continue;
        }
        // Sample the texture and shade four adjacent pixels at a time.
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use crate::render::x4;
            use core::arch::wasm32::*;
            let f = |x: f32| f32x4_splat(std::hint::black_box(x));
            let to = total_opacity;
            let cutoff = f(cutoff);
            let text_ss = m.plain.then(|| x4::Smoothstep::new(0.75 - gamma, 0.75 + gamma));
            let halo_ss = m.halo.then(|| {
                (
                    x4::Smoothstep::new(inner - gamma_halo, inner + gamma_halo),
                    x4::Smoothstep::new(edge - gamma_halo, edge + gamma_halo),
                )
            });
            let (fill, halo, one, tov) = (paint.fill.map(|c| f(c * to)), paint.halo.map(|c| f(c * to)), f(1.0), f(to));
            let mut shade4 = |v: &[v128; 2], k: &x4::K| {
                let draw = u32x4_splat(u32::MAX);
                let dist = match &q.tex {
                    Tex::Image(img) => {
                        let (w, h) = img.icon().size();
                        let filter = if img.sdf { Filter::Linear } else { m.filter };
                        let c = x4::sample(
                            img.icon().level(filter, filter, 0.0),
                            f32x4_div(v[0], f(w as f32)),
                            f32x4_div(v[1], f(h as f32)),
                            k,
                        );
                        if !sdf {
                            return x4::Shaded { draw, c: c.map(|x| f32x4_mul(x, tov)), uniform: None };
                        }
                        c[3]
                    }
                    Tex::Glyph(g) => sample_glyph4(g, v),
                };
                if u32x4_all_true(f32x4_lt(dist, cutoff)) {
                    return x4::Shaded { draw: u32x4_splat(0), c: [f32x4_splat(0.0); 4], uniform: None };
                }
                let text = match &text_ss {
                    Some(ss) => {
                        let alpha = ss.eval(dist, k);
                        fill.map(|c| f32x4_mul(c, alpha))
                    }
                    None => [f32x4_splat(0.0); 4],
                };
                let halo = match &halo_ss {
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
            x4::triangle(target, None, [pts[0], pts[2], pts[1]], [uv[0], uv[2], uv[1]], &mut shade, &mut shade4);
            x4::triangle(target, None, [pts[1], pts[2], pts[3]], [uv[1], uv[2], uv[3]], &mut shade, &mut shade4);
        }
        // Index order (0, 2, 1), (1, 2, 3).
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            raster::triangle(target, None, [pts[0], pts[2], pts[1]], [uv[0], uv[2], uv[1]], &mut shade);
            raster::triangle(target, None, [pts[1], pts[2], pts[3]], [uv[1], uv[2], uv[3]], &mut shade);
        }
    }
}

fn js_round32(v: f64) -> f64 {
    crate::expression::js::round(v)
}

#[cfg(test)]
mod tests {
    use super::*;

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
