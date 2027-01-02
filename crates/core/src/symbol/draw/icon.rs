//! Direct axis-aligned rasterizer for non-SDF color icons (no triangle split, hoisted
//! per-icon X coordinates and per-row Y coordinates, zero-work transparent/opaque fast paths).

use super::P;
use crate::image::{Filter, Level};
use crate::render::raster::{self, Target};
use crate::sprite::StyleImage;

const MAX_SPAN: usize = 128;

/// Draw an axis-aligned, non-SDF color icon directly into `target`.
/// Returns `false` if the quad is rotated, degenerate, oversized, or non-finite, in which case
/// the caller falls back to the general textured-quad rasterizer.
pub(super) fn draw_axis_aligned_icon(
    target: &mut Target,
    img: &StyleImage,
    pts: &[P; 4],
    [rx, ry, rw, rh]: [f32; 4],
    filter: Filter,
    total_opacity: f32,
) -> bool {
    let [left, top] = pts[0];
    let [right, bottom] = pts[3];
    if pts[1][1] != top
        || pts[2][1] != bottom
        || pts[2][0] != left
        || pts[1][0] != right
        || !(left < right && top < bottom)
        || !(left.is_finite()
            && right.is_finite()
            && top.is_finite()
            && bottom.is_finite()
            && left.abs() < 1e9
            && right.abs() < 1e9
            && top.abs() < 1e9
            && bottom.abs() < 1e9)
        || !(total_opacity.is_finite() && total_opacity >= 0.0)
    {
        return false;
    }
    let clip = target.clip;
    let x0 = (left - 0.5).ceil().max(clip[0] as f64).min(clip[2] as f64) as usize;
    let x1 = (right - 0.5).ceil().max(clip[0] as f64).min(clip[2] as f64) as usize;
    let y0 = ((top - 0.5).floor() + 1.0).max(clip[1] as f64).min(clip[3] as f64) as usize;
    let y1 = ((bottom - 0.5).floor() + 1.0).max(clip[1] as f64).min(clip[3] as f64) as usize;
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let span = x1 - x0;
    let (level, resolved) = img.icon().level(filter, filter, 0.0);
    if span > MAX_SPAN || level.w > u16::MAX as usize || level.w == 0 || level.h == 0 {
        return false;
    }
    let du = rw as f64 / (right - left);
    let dv = rh as f64 / (bottom - top);
    if !(du.is_finite() && dv.is_finite()) {
        return false;
    }
    match resolved {
        Filter::Nearest => {
            draw_nearest(target, level, x0, y0, y1, span, left, top, rx, ry, du, dv, total_opacity);
            true
        }
        Filter::Linear => {
            draw_linear(target, level, x0, y0, y1, span, left, top, rx, ry, du, dv, total_opacity);
            true
        }
    }
}

#[inline(always)]
fn blend_nearest_pixel(dst: &mut [u8; 4], p: [u8; 4], full_opacity: bool, total_opacity: f32) {
    if full_opacity && p[3] == 255 {
        *dst = p;
    } else {
        let c = if full_opacity { p.map(|v| v as f32 / 255.0) } else { p.map(|v| (v as f32 / 255.0) * total_opacity) };
        *dst = raster::blend_pixel(*dst, c);
    }
}

#[expect(clippy::too_many_arguments)]
fn draw_nearest(
    target: &mut Target,
    level: &Level,
    x0: usize,
    y0: usize,
    y1: usize,
    span: usize,
    left: f64,
    top: f64,
    rx: f32,
    ry: f32,
    du: f64,
    dv: f64,
    total_opacity: f32,
) {
    let w = level.w;
    let wf = w as f32;
    let hf = level.h as f32;
    let wmax = w as i32 - 1;
    let hmax = level.h as i32 - 1;
    let mut x_map = [0u16; MAX_SPAN];
    for (dx, slot) in x_map[..span].iter_mut().enumerate() {
        let tx = (rx as f64 + ((x0 + dx) as f64 + 0.5 - left) * du) as f32;
        let sx = (tx / wf) * wf;
        *slot = (sx.floor() as i32).clamp(0, wmax) as u16;
    }
    let s0 = x_map[0] as usize;
    let contiguous = s0 + span <= w && x_map[..span].iter().enumerate().all(|(dx, &sx)| sx as usize == s0 + dx);
    let full_opacity = total_opacity == 1.0;
    let cull = target.cull;
    let tw = target.w;

    #[cfg(simd)]
    let constants = (span >= 4).then(crate::render::x4::K::new);
    for y in y0..y1 {
        let ty = (ry as f64 + (y as f64 + 0.5 - top) * dv) as f32;
        let sy = (ty / hf) * hf;
        let yi = (sy.floor() as i32).clamp(0, hmax) as usize;
        let src_row = &level.px[yi * w..(yi + 1) * w];
        let row_start = y * tw + x0;
        if contiguous {
            let src = &src_row[s0..s0 + span];
            #[cfg(not(simd))]
            let start = 0;
            #[cfg(simd)]
            let mut start = 0;
            #[cfg(simd)]
            if let Some(k) = &constants {
                use crate::render::{v128::*, x4};
                for pixels in src.as_chunks::<4>().0 {
                    let i = row_start + start;
                    start += 4;
                    // The chunk holds exactly 16 bytes. Atlas rows need not be aligned.
                    let packed = unsafe { v128_load(pixels.as_ptr().cast()) };
                    if !v128_any_true(packed) {
                        continue;
                    }
                    if full_opacity && !cull && u32x4_all_true(i32x4_eq(u32x4_shr(packed, 24), u32x4_splat(255))) {
                        target.px[i..i + 4].copy_from_slice(pixels);
                        continue;
                    }
                    let c = k.channels_raw::<4>(packed).map(|ch| {
                        let unit = f32x4_div(ch, k.f255);
                        if full_opacity { unit } else { f32x4_mul(unit, f32x4_splat(total_opacity)) }
                    });
                    x4::blend_row4(target, i, c);
                }
            }
            for (dx, &p) in src[start..].iter().enumerate() {
                let i = row_start + start + dx;
                if u32::from_ne_bytes(p) != 0 && (!cull || target.visible(i)) {
                    blend_nearest_pixel(&mut target.px[i], p, full_opacity, total_opacity);
                }
            }
        } else {
            let start = cfg_select! {
                simd => {{
                    let mut start = 0;
                    if let Some(k) = &constants {
                        use crate::render::{v128::*, x4};
                        let alpha255 = u32x4_splat(255);
                        let opacity_v = f32x4_splat(total_opacity);
                        for xs in x_map[..span].as_chunks::<4>().0 {
                            let i = row_start + start;
                            start += 4;
                            let pixels = [
                                src_row[xs[0] as usize],
                                src_row[xs[1] as usize],
                                src_row[xs[2] as usize],
                                src_row[xs[3] as usize],
                            ];
                            let packed = u32x4(
                                u32::from_ne_bytes(pixels[0]),
                                u32::from_ne_bytes(pixels[1]),
                                u32::from_ne_bytes(pixels[2]),
                                u32::from_ne_bytes(pixels[3]),
                            );
                            if !v128_any_true(packed) {
                                continue;
                            }
                            if full_opacity && !cull && u32x4_all_true(i32x4_eq(u32x4_shr(packed, 24), alpha255)) {
                                target.px[i..i + 4].copy_from_slice(&pixels);
                                continue;
                            }
                            let c = k.channels_raw::<4>(packed).map(|ch| {
                                let unit = f32x4_div(ch, k.f255);
                                if full_opacity { unit } else { f32x4_mul(unit, opacity_v) }
                            });
                            x4::blend_row4(target, i, c);
                        }
                    }
                    start
                }}
                _ => 0,
            };
            if !cull {
                let dst = &mut target.px[row_start + start..row_start + span];
                for (&sx, d) in x_map[start..span].iter().zip(dst) {
                    let p = src_row[sx as usize];
                    if u32::from_ne_bytes(p) == 0 {
                        continue;
                    }
                    blend_nearest_pixel(d, p, full_opacity, total_opacity);
                }
            } else {
                for (dx, &sx) in x_map[start..span].iter().enumerate() {
                    let p = src_row[sx as usize];
                    if u32::from_ne_bytes(p) == 0 {
                        continue;
                    }
                    let i = row_start + start + dx;
                    if !target.visible(i) {
                        continue;
                    }
                    blend_nearest_pixel(&mut target.px[i], p, full_opacity, total_opacity);
                }
            }
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn draw_linear(
    target: &mut Target,
    level: &Level,
    x0: usize,
    y0: usize,
    y1: usize,
    span: usize,
    left: f64,
    top: f64,
    rx: f32,
    ry: f32,
    du: f64,
    dv: f64,
    total_opacity: f32,
) {
    let w = level.w;
    let wf = w as f32;
    let hf = level.h as f32;
    let wmax = w as i32 - 1;
    let hmax = level.h as i32 - 1;
    let mut x0_map = [0u16; MAX_SPAN];
    let mut x1_map = [0u16; MAX_SPAN];
    let mut fx_map = [0f32; MAX_SPAN];
    for dx in 0..span {
        let tx = (rx as f64 + ((x0 + dx) as f64 + 0.5 - left) * du) as f32;
        let x = (tx / wf) * wf - 0.5;
        let xi = x.floor();
        fx_map[dx] = x - xi;
        let xi = xi as i32;
        x0_map[dx] = xi.clamp(0, wmax) as u16;
        x1_map[dx] = (xi + 1).clamp(0, wmax) as u16;
    }
    let full_opacity = total_opacity == 1.0;
    let cull = target.cull;
    let tw = target.w;

    #[cfg(simd)]
    let constants = (span >= 4).then(crate::render::x4::K::new);
    for y in y0..y1 {
        let ty = (ry as f64 + (y as f64 + 0.5 - top) * dv) as f32;
        let yf = (ty / hf) * hf - 0.5;
        let yi = yf.floor();
        let fy = yf - yi;
        let gy = 1.0 - fy;
        let yi = yi as i32;
        let r0 = &level.px[yi.clamp(0, hmax) as usize * w..];
        let r1 = &level.px[(yi + 1).clamp(0, hmax) as usize * w..];
        let row_start = y * tw + x0;
        #[cfg(not(simd))]
        let start = 0;
        #[cfg(simd)]
        let mut start = 0;
        #[cfg(simd)]
        if let Some(k) = &constants {
            use crate::render::{v128::*, x4};
            let fy_v = f32x4_splat(fy);
            let gy_v = f32x4_splat(gy);
            let opacity_v = f32x4_splat(total_opacity);
            let layer_v = u32x4_splat(target.layer as u32);
            let alpha255 = u32x4_splat(255);
            let simd_end = span & !3;
            while start < simd_end {
                let i = row_start + start;
                let mut draw = if cull { u32x4_le(x4::occlusion4(target, i), layer_v) } else { k.all_ones };
                if !v128_any_true(draw) {
                    start += 4;
                    continue;
                }
                let (i0, i1, i2, i3) = (
                    x0_map[start] as usize,
                    x0_map[start + 1] as usize,
                    x0_map[start + 2] as usize,
                    x0_map[start + 3] as usize,
                );
                let (j0, j1, j2, j3) = (
                    x1_map[start] as usize,
                    x1_map[start + 1] as usize,
                    x1_map[start + 2] as usize,
                    x1_map[start + 3] as usize,
                );
                let p0 = [r0[i0], r0[i1], r0[i2], r0[i3]];
                let pa = u32x4(
                    u32::from_ne_bytes(p0[0]),
                    u32::from_ne_bytes(p0[1]),
                    u32::from_ne_bytes(p0[2]),
                    u32::from_ne_bytes(p0[3]),
                );
                let pb = u32x4(
                    u32::from_ne_bytes(r0[j0]),
                    u32::from_ne_bytes(r0[j1]),
                    u32::from_ne_bytes(r0[j2]),
                    u32::from_ne_bytes(r0[j3]),
                );
                let pc = u32x4(
                    u32::from_ne_bytes(r1[i0]),
                    u32::from_ne_bytes(r1[i1]),
                    u32::from_ne_bytes(r1[i2]),
                    u32::from_ne_bytes(r1[i3]),
                );
                let pd = u32x4(
                    u32::from_ne_bytes(r1[j0]),
                    u32::from_ne_bytes(r1[j1]),
                    u32::from_ne_bytes(r1[j2]),
                    u32::from_ne_bytes(r1[j3]),
                );
                let any = v128_or(v128_or(pa, pb), v128_or(pc, pd));
                draw = v128_and(draw, v128_not(i32x4_eq(any, k.zero)));
                if !v128_any_true(draw) {
                    start += 4;
                    continue;
                }
                let same = v128_and(v128_and(i32x4_eq(pa, pb), i32x4_eq(pa, pc)), i32x4_eq(pa, pd));
                let c = if u32x4_all_true(same) {
                    if full_opacity && !cull && u32x4_all_true(i32x4_eq(u32x4_shr(pa, 24), alpha255)) {
                        target.px[i..i + 4].copy_from_slice(&p0);
                        start += 4;
                        continue;
                    }
                    k.channels_raw::<4>(pa).map(|ch| {
                        let a = f32x4_div(ch, k.f255);
                        if full_opacity { a } else { f32x4_mul(a, opacity_v) }
                    })
                } else {
                    let fx = f32x4(fx_map[start], fx_map[start + 1], fx_map[start + 2], fx_map[start + 3]);
                    let gx = f32x4_sub(k.one, fx);
                    let ca = k.channels_raw::<4>(pa);
                    let cb = k.channels_raw::<4>(pb);
                    let cc = k.channels_raw::<4>(pc);
                    let cd = k.channels_raw::<4>(pd);
                    std::array::from_fn(|ch| {
                        let a = f32x4_div(ca[ch], k.f255);
                        let b = f32x4_div(cb[ch], k.f255);
                        let c_ = f32x4_div(cc[ch], k.f255);
                        let d = f32x4_div(cd[ch], k.f255);
                        let top_v = f32x4_add(f32x4_mul(a, gx), f32x4_mul(b, fx));
                        let bot_v = f32x4_add(f32x4_mul(c_, gx), f32x4_mul(d, fx));
                        let blended = f32x4_add(f32x4_mul(top_v, gy_v), f32x4_mul(bot_v, fy_v));
                        let v = v128_bitselect(a, blended, same);
                        if full_opacity { v } else { f32x4_mul(v, opacity_v) }
                    })
                };
                x4::blend(target, i, c, draw);
                start += 4;
            }
        }
        for dx in start..span {
            let (xi0, xi1) = (x0_map[dx] as usize, x1_map[dx] as usize);
            let (pa, pb, pc, pd) = (r0[xi0], r0[xi1], r1[xi0], r1[xi1]);
            let (ua, ub, uc, ud) =
                (u32::from_ne_bytes(pa), u32::from_ne_bytes(pb), u32::from_ne_bytes(pc), u32::from_ne_bytes(pd));
            if (ua | ub | uc | ud) == 0 {
                continue;
            }
            let i = row_start + dx;
            if cull && !target.visible(i) {
                continue;
            }
            if ua == ub && ua == uc && ua == ud {
                blend_nearest_pixel(&mut target.px[i], pa, full_opacity, total_opacity);
                continue;
            }
            let fx = fx_map[dx];
            let gx = 1.0 - fx;
            let mut c = [0.0f32; 4];
            for ch in 0..4 {
                let top_v = (pa[ch] as f32 / 255.0) * gx + (pb[ch] as f32 / 255.0) * fx;
                let bot_v = (pc[ch] as f32 / 255.0) * gx + (pd[ch] as f32 / 255.0) * fx;
                let v = top_v * gy + bot_v * fy;
                c[ch] = if full_opacity { v } else { v * total_opacity };
            }
            target.px[i] = raster::blend_pixel(target.px[i], c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sprite::StyleImage;
    use crate::symbol::draw::sdf::{SdfParams, draw_textured_quad};
    use crate::symbol::draw::{Mode, Paint};
    use crate::symbol::shaping::Tex;
    use std::rc::Rc;

    fn test_image() -> Rc<StyleImage> {
        // 6x5 RGBA icon with transparent border, translucent edges, and opaque interior.
        let (w, h) = (6, 5);
        let mut data = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                if x == 0 || y == 0 || x == w - 1 || y == h - 1 {
                    data[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
                } else if x == 1 || y == 1 {
                    data[i..i + 4].copy_from_slice(&[200, 90, 40, 128]);
                } else {
                    data[i..i + 4].copy_from_slice(&[30 + (x as u8) * 35, 60 + (y as u8) * 30, 210, 255]);
                }
            }
        }
        let mut renderer =
            crate::Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, crate::View::tile(0, 0, 0, 256)).unwrap();
        renderer.add_image_rgba("test", &data, [w, h], "{}").unwrap();
        Rc::clone(renderer.sprites.images().get("test").unwrap())
    }

    #[test]
    fn axis_aligned_icon_matches_textured_quad_pixel_for_pixel() {
        let img = test_image();
        let rect = [0.0f32, 0.0, 8.0, 7.0]; // padded 6x5 -> 8x7 texture
        let uv = [
            [rect[0], rect[1]],
            [rect[0] + rect[2], rect[1]],
            [rect[0], rect[1] + rect[3]],
            [rect[0] + rect[2], rect[1] + rect[3]],
        ];
        let tex = Tex::Image(Rc::clone(&img));
        let cases: &[([P; 4], Filter, f32, [usize; 4], bool)] = &[
            // 1:1 nearest, integer aligned
            ([[4.0, 3.0], [12.0, 3.0], [4.0, 10.0], [12.0, 10.0]], Filter::Nearest, 1.0, [0, 0, 24, 24], false),
            // 1:1 nearest, fractional offset + partial opacity + clip + occlusion culling
            ([[3.25, 2.75], [11.25, 2.75], [3.25, 9.75], [11.25, 9.75]], Filter::Nearest, 0.6, [5, 4, 15, 12], true),
            // An unaligned source, one complete group, then three scalar pixels.
            ([[4.0, 3.0], [12.0, 3.0], [4.0, 10.0], [12.0, 10.0]], Filter::Nearest, 0.45, [5, 3, 12, 10], false),
            // 2x scaled nearest
            ([[2.5, 1.5], [18.5, 1.5], [2.5, 15.5], [18.5, 15.5]], Filter::Nearest, 1.0, [0, 0, 24, 24], false),
            // 1:1 linear, fractional offset
            ([[3.3, 2.6], [11.3, 2.6], [3.3, 9.6], [11.3, 9.6]], Filter::Linear, 1.0, [0, 0, 24, 24], false),
            // Scaled linear + partial opacity + clip + occlusion culling
            ([[1.2, 0.8], [15.6, 0.8], [1.2, 13.4], [15.6, 13.4]], Filter::Linear, 0.75, [2, 2, 14, 11], true),
        ];
        for &(pts, filter, opacity, clip, cull) in cases {
            let paint = Paint { fill: [1.0; 4], halo: [0.0; 4], opacity, halo_width: 0.0, halo_blur: 0.0 };
            let m = Mode { halo: false, plain: true, is_text: false, filter };
            let params = SdfParams::new(&paint, 1.0, 0.105, 1.0, &m);
            let mut fast = Target::new(24, 24);
            let mut reference = Target::new(24, 24);
            for t in [&mut fast, &mut reference] {
                for (i, px) in t.px.iter_mut().enumerate() {
                    *px = [(i as u8).wrapping_mul(17), (i as u8).wrapping_mul(31), 90, 255];
                }
                t.clip = clip;
                t.cull = cull;
                t.layer = 2;
                if cull {
                    t.occ = vec![0; 24 * 24].into();
                    for y in 0..24 {
                        for x in 0..24 {
                            if (x + y) % 3 == 0 {
                                t.occ[y * 24 + x] = 3;
                            }
                        }
                    }
                }
            }
            assert!(draw_axis_aligned_icon(&mut fast, &img, &pts, rect, filter, opacity));
            draw_textured_quad(&mut reference, None, &m, &tex, &paint, &params, pts, uv);
            assert_eq!(
                fast.px, reference.px,
                "mismatch for pts={pts:?}, opacity={opacity}, clip={clip:?}, cull={cull}"
            );
        }
        // Rotated quad must fall back cleanly.
        let mut target = Target::new(24, 24);
        let rotated = [[4.0, 3.0], [12.0, 4.0], [3.0, 10.0], [11.0, 11.0]];
        assert!(!draw_axis_aligned_icon(&mut target, &img, &rotated, rect, Filter::Nearest, 1.0));
    }
}
