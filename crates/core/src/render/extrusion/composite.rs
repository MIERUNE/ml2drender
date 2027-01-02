//! Shade the ground and the roofs, and blend them once into the output.
use super::*;

// Flat roofs have a single normal. Precompute both endpoints and per-material
// lighting constants so fractional shadows avoid per-pixel luminance/ndotl math.
pub(super) struct RoofPaint {
    opacity: f32,
    pub(super) color: [u8; 3],
    sunlit: [u8; 3],
    shaded: [u8; 3],
    base_plus: [f32; 3],
    direct0: f32,
}

impl RoofPaint {
    pub(super) fn new(light: &LightParams, color: [u8; 3], opacity: f32) -> Self {
        let up = [0.0, 0.0, 1.0];
        let base = color.map(|v| f32::from(v) / 255.0);
        let luminance = 0.2126 * base[0] + 0.7152 * base[1] + 0.0722 * base[2];
        let peak = (1.0 - luminance + light.intensity).max(1.0);
        let low = 1.0 - light.intensity;
        let ndotl = light.dir[2].clamp(0.0, 1.0);
        Self {
            color,
            opacity,
            sunlit: light.shade_roof(color, up, 0.0),
            shaded: light.shade_roof(color, up, 1.0),
            base_plus: [base[0] + 0.03, base[1] + 0.03, base[2] + 0.03],
            direct0: (peak - low) * ndotl,
        }
    }

    #[inline]
    fn lit_flat(&self, light: &LightParams, shadow: f32) -> [u8; 3] {
        if shadow == 0.0 {
            return self.sunlit;
        }
        if shadow == 1.0 {
            return self.shaded;
        }
        let direct = self.direct0 * (1.0 - shadow * light.shadow_intensity);
        let mut out = [0u8; 3];
        if let Some(amb) = light.explicit_ambient {
            for c in 0..3 {
                let v = (self.base_plus[c] * (amb[c] + direct * light.color[c])).clamp(0.0, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        } else {
            let implicit_light = (1.0 - light.intensity) + direct;
            for c in 0..3 {
                let minimum = 0.3 * (1.0 - light.color[c]);
                let v = (self.base_plus[c] * implicit_light * light.color[c]).clamp(minimum, 1.0);
                out[c] = (v * 255.0).round() as u8;
            }
        }
        out
    }

    #[inline]
    pub(super) fn lit(&self, light: &LightParams, normal: [f32; 3], shadow: f32) -> [u8; 3] {
        if normal[2] == 1.0 && normal[0] == 0.0 && normal[1] == 0.0 {
            return self.lit_flat(light, shadow);
        }
        light.shade_roof(self.color, normal, shadow)
    }
}

#[cfg(simd)]
#[expect(clippy::too_many_arguments)]
pub(super) fn composite_rows<S: fearless_simd::Simd>(
    simd: S,
    target: &mut Target,
    light: &LightParams,
    paints: &[RoofPaint],
    same_paint: bool,
    coverage: &[u16],
    roof_ids: &[u32],
    normal_buf: &[[f32; 3]],
    color_buf: &[[u8; 4]],
    shadow_buf: &[f32],
    ao_buf: &[f32],
    bw: usize,
    pad_l: usize,
    pad_t: usize,
    window: RoofWindow,
    flat: bool,
) {
    let [cx0, cy0, cx1, cy1] = target.clip;
    let cw = cx1 - cx0;
    let w = target.w;
    let layer_id = target.layer;
    let cull = target.cull;
    let has_ground_fx = !shadow_buf.is_empty() || !ao_buf.is_empty();
    let opaque_flat = flat && paints.iter().all(|p| p.opacity == 1.);
    let wx_off = pad_l - window.x0;
    for y in cy0..cy1 {
        let by = (y - cy0) + pad_t;
        let row_t = y * w + cx0;
        let row_b = by * bw + pad_l;
        let row_v = window.index(pad_l, by);
        let cov_row = &coverage[row_v..row_v + cw];
        let ids_row = &roof_ids[row_v..row_v + cw];
        let sh_row = if shadow_buf.is_empty() { None } else { Some(&shadow_buf[row_b..row_b + cw]) };
        let ao_row = if ao_buf.is_empty() { None } else { Some(&ao_buf[row_v..row_v + cw]) };
        let mut dx = 0usize;
        while dx < cw {
            if dx + 4 <= cw {
                let masks = &cov_row[dx..dx + 4];
                if masks == [0; 4] {
                    if !cull || target.occ[row_t + dx..row_t + dx + 4].iter().all(|&id| id <= layer_id) {
                        if has_ground_fx {
                            let dst = &mut target.px[row_t + dx..row_t + dx + 4];
                            let shadows = sh_row.map(|s| &s[dx..dx + 4]);
                            let ao = ao_row.map(|a| &a[dx..dx + 4]);
                            shade_ground4(simd, light, dst, shadows, ao);
                        }
                        dx += 4;
                        continue;
                    }
                } else if flat
                    && masks == [0x1ff; 4]
                    && (!cull || target.occ[row_t + dx..row_t + dx + 4].iter().all(|&id| id <= layer_id))
                {
                    let paint = if same_paint {
                        Some(&paints[0])
                    } else {
                        let id = ids_row[dx];
                        (ids_row[dx..dx + 4] == [id; 4]).then(|| &paints[id as usize])
                    };
                    if let Some(paint) = paint {
                        let dst = &mut target.px[row_t + dx..row_t + dx + 4];
                        let shadows = sh_row.map(|s| &s[dx..dx + 4]);
                        shade_flat_roof4(simd, light, paint, dst, shadows);
                        dx += 4;
                        continue;
                    }
                }
            }
            let t_idx = row_t + dx;
            let mask = cov_row[dx];
            if cull && target.occ[t_idx] > layer_id {
                dx += 1;
                continue;
            }
            if mask == 0 {
                if has_ground_fx {
                    let ground_shadow = sh_row.map_or(0.0, |s| s[dx]);
                    let ao = ao_row.map_or(1.0, |a| a[dx]);
                    if ground_shadow > 0.0 || ao < 1.0 {
                        let factor = light.ground_factor(ground_shadow, ao);
                        let dst = &mut target.px[t_idx];
                        let a = dst[3];
                        for c in 0..3 {
                            dst[c] = ((f32::from(dst[c]) * factor[c]).round() as u8).min(a);
                        }
                    }
                }
                dx += 1;
                continue;
            }
            if opaque_flat && mask == 0x1ff {
                let shadow = sh_row.map_or(0.0, |s| s[dx]);
                let paint = if same_paint { &paints[0] } else { &paints[ids_row[dx] as usize] };
                let lit = paint.lit_flat(light, shadow);
                target.px[t_idx] = [lit[0], lit[1], lit[2], 255];
                dx += 1;
                continue;
            }
            if mask == 0x1ff && !color_buf.is_empty() && paints[0].opacity >= 1. {
                target.px[t_idx] = color_buf[row_v + dx];
                dx += 1;
                continue;
            }
            let b_idx = row_b + dx;
            let v_idx = row_v + dx;
            let wx = wx_off + dx;
            dx += 1;
            composite_one(
                target,
                t_idx,
                b_idx,
                v_idx,
                wx,
                bw,
                window,
                light,
                paints,
                same_paint,
                coverage,
                roof_ids,
                normal_buf,
                color_buf,
                shadow_buf,
                ao_buf,
                flat,
                &[],
            );
        }
    }
}

#[expect(clippy::too_many_arguments)]
pub(super) fn composite_rows_scalar(
    target: &mut Target,
    light: &LightParams,
    paints: &[RoofPaint],
    same_paint: bool,
    coverage: &[u16],
    roof_ids: &[u32],
    normal_buf: &[[f32; 3]],
    color_buf: &[[u8; 4]],
    shadow_buf: &[f32],
    ao_buf: &[f32],
    bw: usize,
    pad_l: usize,
    pad_t: usize,
    window: RoofWindow,
    flat: bool,
    patterns: &[Pattern],
) {
    let [cx0, cy0, cx1, cy1] = target.clip;
    let w = target.w;
    let layer_id = target.layer;
    let cull = target.cull;
    for y in cy0..cy1 {
        let by = (y - cy0) + pad_t;
        let row_t = y * w;
        let row_b = by * bw;
        let row_v = window.index(pad_l, by);
        for x in cx0..cx1 {
            let t_idx = row_t + x;
            if cull && target.occ[t_idx] > layer_id {
                continue;
            }
            let b_idx = row_b + (x - cx0) + pad_l;
            let v_idx = row_v + (x - cx0);
            let wx = (pad_l - window.x0) + (x - cx0);
            composite_one(
                target, t_idx, b_idx, v_idx, wx, bw, window, light, paints, same_paint, coverage, roof_ids, normal_buf,
                color_buf, shadow_buf, ao_buf, flat, patterns,
            );
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn composite_one(
    target: &mut Target,
    t_idx: usize,
    b_idx: usize,
    v_idx: usize,
    wx: usize,
    bw: usize,
    window: RoofWindow,
    light: &LightParams,
    paints: &[RoofPaint],
    same_paint: bool,
    coverage: &[u16],
    roof_ids: &[u32],
    normal_buf: &[[f32; 3]],
    color_buf: &[[u8; 4]],
    shadow_buf: &[f32],
    ao_buf: &[f32],
    flat: bool,
    patterns: &[Pattern],
) {
    let mask = coverage[v_idx];
    let center_roof = (mask & 0x10) != 0;
    let mut lighting = (b_idx, v_idx);
    if mask != 0x1ff {
        // Sample the missing surface across a silhouette. Using the
        // roof's shadow for the exposed ground leaves a bright seam.
        let mut ground = (b_idx, v_idx);
        if mask != 0 {
            let peer = window.edge_neighbor(b_idx, v_idx, wx, bw, coverage, roof_ids);
            if !center_roof {
                lighting = peer;
            } else {
                ground = peer;
            }
        }
        let ground_shadow = shadow_buf.get(ground.0).copied().unwrap_or(0.0);
        let ao = ao_buf.get(ground.1).copied().unwrap_or(1.0);
        if ground_shadow > 0.0 || ao < 1.0 {
            let factor = light.ground_factor(ground_shadow, ao);
            let dst = &mut target.px[t_idx];
            let a = dst[3];
            for c in 0..3 {
                dst[c] = ((f32::from(dst[c]) * factor[c]).round() as u8).min(a);
            }
        }
    }
    if mask != 0 {
        let paint = if same_paint { &paints[0] } else { &paints[roof_ids[v_idx] as usize] };
        let opacity = paint.opacity;
        let opacity = if mask == 0x1ff { opacity } else { opacity * (mask.count_ones() as f32 / 9.0) };
        let shadow = shadow_buf.get(lighting.0).copied().unwrap_or(0.0);
        if !patterns.is_empty() {
            let pattern = &patterns[roof_ids[v_idx] as usize];
            let facing = if flat { light.up() } else { light.facing(normal_buf[lighting.1]) };
            let p = [(t_idx % target.w) as f64 + 0.5, (t_idx / target.w) as f64 + 0.5];
            let src = pattern.roof(p, light.pattern_light(facing, 1., shadow));
            target.px[t_idx] = raster::blend_pixel(target.px[t_idx], src.map(|v| v * opacity));
            return;
        }
        let lit = match color_buf.get(lighting.1) {
            Some(&[r, g, b, 255]) => [r, g, b],
            None if !flat => paint.lit(light, normal_buf[lighting.1], shadow),
            _ => paint.lit_flat(light, shadow),
        };
        if opacity >= 1.0 {
            target.px[t_idx] = [lit[0], lit[1], lit[2], 255];
        } else {
            let src = [
                (f32::from(lit[0]) / 255.0) * opacity,
                (f32::from(lit[1]) / 255.0) * opacity,
                (f32::from(lit[2]) / 255.0) * opacity,
                opacity,
            ];
            target.px[t_idx] = raster::blend_pixel(target.px[t_idx], src);
        }
    }
}

/// Blend packed, unpremultiplied surface colors. An uncovered lane has a zero word.
/// A uniform opacity overrides the stored alpha without losing precision.
#[cfg(simd)]
#[inline(always)]
pub(super) fn blend_surfaces4<S: fearless_simd::Simd>(
    simd: S,
    dest: &mut [[u8; 4]; 4],
    source: fearless_simd::u32x4<S>,
    opacity: Option<f32>,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let splat = |v| f32x4::splat(simd, v);
    let alpha = opacity.map_or_else(|| (source >> 24).to_float::<f32x4<_>>() / splat(255.), splat);
    let scale = opacity.map_or_else(|| alpha / splat(255.), |v| splat(v / 255.));
    let [r, g, b] =
        [0, 8, 16].map(|shift| ((source >> shift) & u32x4::splat(simd, 255)).to_float::<f32x4<_>>() * scale);
    let keep = !source.simd_eq(u32x4::splat(simd, 0));
    crate::render::simd::blend(simd, dest, [r, g, b, alpha], keep);
}

#[cfg(simd)]
#[inline(always)]
pub(super) fn shade_flat_roof4<S: fearless_simd::Simd>(
    simd: S,
    light: &LightParams,
    paint: &RoofPaint,
    dst: &mut [[u8; 4]],
    shadows: Option<&[f32]>,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let pixels = &mut dst.as_chunks_mut::<4>().0[0];
    let mut store = |out: u32x4<S>| {
        if paint.opacity >= 1. {
            *pixels = out.to_array().map(u32::to_le_bytes);
        } else {
            blend_surfaces4(simd, pixels, out, Some(paint.opacity));
        }
    };
    let solid = |[r, g, b]: [u8; 3]| u32x4::splat(simd, u32::from_le_bytes([r, g, b, 255]));
    let splat = |x| f32x4::splat(simd, x);
    let Some(sh_slice) = shadows else {
        return store(solid(paint.sunlit));
    };
    let sh = f32x4::from_slice(simd, sh_slice);
    if sh.simd_eq(splat(0.)).all_true() {
        return store(solid(paint.sunlit));
    }
    if sh.simd_eq(splat(1.)).all_true() {
        return store(solid(paint.shaded));
    }
    let direct = splat(paint.direct0) * (splat(1.) - sh * splat(light.shadow_intensity));
    let mut out = u32x4::splat(simd, 255) << 24;
    if let Some(amb) = light.explicit_ambient {
        for c in 0..3 {
            let v = crate::render::simd::clamp01(
                simd,
                splat(paint.base_plus[c]) * (splat(amb[c]) + direct * splat(light.color[c])),
            );
            out |= crate::render::simd::round_bytes(simd, v * splat(255.0)) << (8 * c) as u32;
        }
    } else if light.white_light {
        let implicit_light = splat(1.0 - light.intensity) + direct;
        let one = splat(1.0);
        let f255 = splat(255.0);
        for c in 0..3 {
            let v = (splat(paint.base_plus[c]) * implicit_light).min_precise(one);
            out |= crate::render::simd::round_bytes(simd, v * f255) << (8 * c) as u32;
        }
    } else {
        let implicit_light = splat(1.0 - light.intensity) + direct;
        for c in 0..3 {
            let minimum = splat(0.3 * (1.0 - light.color[c]));
            let v = (splat(paint.base_plus[c]) * implicit_light * splat(light.color[c]))
                .max_precise(minimum)
                .min_precise(splat(1.0));
            out |= crate::render::simd::round_bytes(simd, v * splat(255.0)) << (8 * c) as u32;
        }
    }
    store(out);
}

/// Blend a row of sunlit flat roofs from the left of the clip of `target`. `ids` are the indices in
/// `paints` of the roofs that own the pixels, or `None` if they all have the first paint.
pub(super) fn blend_roofs(target: &mut Target, y: usize, masks: &[u16], ids: Option<&[u32]>, paints: &[RoofPaint]) {
    let coverage: [f32; 10] = std::array::from_fn(|samples| samples as f32 / 9.);
    let start = y * target.w + target.clip[0];
    // The four-pixel groups leave a tail.
    let tail = if cfg!(simd) { masks.len() / 4 * 4 } else { 0 };
    #[cfg(simd)]
    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
        use fearless_simd::{f32x4, prelude::*, u32x4};
        let channels = |ids: [u32; 4]| {
            let colors = ids.map(|id| paints[id as usize].sunlit);
            let rgb = std::array::from_fn::<_, 3, _>(|c| {
                f32x4::from_slice(simd, &colors.map(|rgb| f32::from(rgb[c]))) / f32x4::splat(simd, 255.0)
            });
            (rgb, f32x4::from_slice(simd, &ids.map(|id| paints[id as usize].opacity)))
        };
        let mut owners = [0; 4];
        let mut color = channels(owners);
        let layer = u32x4::splat(simd, u32::from(target.layer));
        for (group, mask) in masks.as_chunks::<4>().0.iter().enumerate() {
            if *mask == [0; 4] {
                continue;
            }
            let x = 4 * group;
            if let Some(ids) = ids
                && ids[x..x + 4] != owners
            {
                owners = ids.as_chunks::<4>().0[group];
                color = channels(owners);
            }
            let i = start + x;
            let depth = if target.cull { target.occ[i..i + 4].as_chunks::<4>().0[0] } else { [0; 4] };
            let keep = u32x4::from_slice(simd, &depth.map(u32::from)).simd_le(layer);
            let (rgb, opacity) = color;
            let alpha = opacity * f32x4::from_slice(simd, &mask.map(|m| coverage[m.count_ones() as usize]));
            let [r, g, b] = rgb.map(|c| c * alpha);
            crate::render::simd::blend(simd, &mut target.px[i..i + 4].as_chunks_mut::<4>().0[0], [r, g, b, alpha], keep);
        }
    });
    for x in tail..masks.len() {
        let i = start + x;
        if masks[x] == 0 || target.cull && target.occ[i] > target.layer {
            continue;
        }
        let paint = &paints[ids.map_or(0, |ids| ids[x]) as usize];
        let alpha = paint.opacity * coverage[masks[x].count_ones() as usize];
        let [r, g, b] = paint.sunlit.map(|c| f32::from(c) / 255.0 * alpha);
        target.px[i] = raster::blend_pixel(target.px[i], [r, g, b, alpha]);
    }
}

#[cfg(simd)]
#[inline(always)]
pub(super) fn shade_ground4<S: fearless_simd::Simd>(
    simd: S,
    light: &LightParams,
    dst: &mut [[u8; 4]],
    shadows: Option<&[f32]>,
    ao: Option<&[f32]>,
) {
    use fearless_simd::{f32x4, prelude::*, u32x4};
    let splat = |x| f32x4::splat(simd, x);
    let sh = shadows.map_or(splat(0.), |v| f32x4::from_slice(simd, v));
    let ambient = ao.map_or(splat(1.), |v| f32x4::from_slice(simd, v));
    let active = sh.simd_gt(splat(0.)) | ambient.simd_lt(splat(1.));
    if !active.any_true() {
        return;
    }
    let sun = splat(1.) - crate::render::simd::clamp01(simd, sh) * splat(light.shadow_intensity);
    let pixels = &mut dst.as_chunks_mut::<4>().0[0];
    let rgba = u32x4::from_slice(simd, &pixels.map(u32::from_le_bytes));
    let alpha = rgba >> 24;
    let mask255 = u32x4::splat(simd, 255);
    let mut out = alpha << 24;
    if light.ground_gray {
        let factor = crate::render::simd::clamp01(
            simd,
            splat(light.ground_amb_share[0]) * ambient + splat(light.ground_dir_share[0]) * sun,
        );
        for c in 0..3 {
            let shift = (8 * c) as u32;
            let value = ((rgba >> shift) & mask255).to_float::<f32x4<S>>();
            out |= crate::render::simd::round_bytes(simd, value * factor).min(alpha) << shift;
        }
    } else {
        for c in 0..3 {
            let shift = (8 * c) as u32;
            let factor = crate::render::simd::clamp01(
                simd,
                splat(light.ground_amb_share[c]) * ambient + splat(light.ground_dir_share[c]) * sun,
            );
            let value = ((rgba >> shift) & mask255).to_float::<f32x4<S>>();
            out |= crate::render::simd::round_bytes(simd, value * factor).min(alpha) << shift;
        }
    }
    *pixels = active.select(out, rgba).to_array().map(u32::to_le_bytes);
}
