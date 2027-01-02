//! Paint a raster tile or image quad in Mercator, including parent fades.
use super::*;

/// At 1:1 scale both filters return the original texel at its center.
/// Small power-of-two dimensions make those normalized UVs exact in f32.
/// With neutral paint and full alpha the shader rounds back to the same bytes.
pub(super) fn copy_aligned(target: &mut Target, pts: [P; 4], level: &crate::image::Level) -> bool {
    let [x, y] = pts[0];
    let (w, h) = (level.w, level.h);
    if !w.is_power_of_two() || !h.is_power_of_two() || w.max(h) > 8192 || x.fract() != 0.0 || y.fract() != 0.0 {
        return false;
    }
    let (right, bottom) = (x + w as f64, y + h as f64);
    if pts != [[x, y], [right, y], [x, bottom], [right, bottom]] {
        return false;
    }
    // Float-to-usize casts clip negative coordinates to the framebuffer.
    let [left, top, stop, end] = target.clip;
    let (x0, x1) = (left.max(x as usize), stop.min(right as usize));
    let (y0, y1) = (top.max(y as usize), end.min(bottom as usize));
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let len = x1 - x0;
    let src = (y0 as f64 - y) as usize * w + (x0 as f64 - x) as usize;
    let dst = y0 * target.w + x0;
    for row in 0..y1 - y0 {
        let a = src + row * w;
        let b = dst + row * target.w;
        target.px[b..b + len].copy_from_slice(&level.px[a..a + len]);
    }
    true
}

pub(crate) fn draw_quad(
    target: &mut Target,
    ctx: &Ctx,
    q: &Quad,
    tex: &Texture,
    params: &RasterParams,
    mask: Option<&Mask>,
    fade: Option<&ParentFade>,
) {
    let (g, verts) = q.vertices(ctx);
    let (tw, th) = tex.size();
    let neutral = params.neutral_color();
    let fade_uv = fade.and_then(|f| {
        let [scale, ox, oy] = f.part(&q.tile.canonical)?;
        let (pw, ph) = f.tex.size();
        Some((f, scale, ox, oy, pw as f64 * scale, ph as f64 * scale))
    });
    // Standard unwarped tile quad (`warp == [0, 0, 1]`, `g == 1`): `ratio == 1.0` everywhere, so
    // interpolate 2 varyings `[u, v]` directly without per-pixel perspective division and draw as
    // a single convex quad.
    if !q.subdivided && q.warp == [0.0, 0.0, 1.0] {
        let pts = [verts[0].0, verts[1].0, verts[2].0, verts[3].0];
        let uv2 = [[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let (a, b) = ([1, 0, 2], [1, 2, 3]);
        let lambda = mip_lambda(a.map(|i| verts[i].0), a.map(|i| verts[i].1), tw as f64, th as f64);
        let level = tex.level(params.mag, Filter::Linear, lambda);
        if let Some((f, scale, ox, oy, ptw, pth)) = fade_uv {
            let parent_lambda = mip_lambda(a.map(|i| verts[i].0), a.map(|i| verts[i].1), ptw, pth);
            let parent_level = f.tex.level(params.mag, Filter::Linear, parent_lambda);
            let mut shade = |t: &[f32; 2]| {
                let child_texel = Texture::sample_level(level.0, level.1, t[0], t[1]);
                let pu = (ox + t[0] as f64 * scale) as f32;
                let pv = (oy + t[1] as f64 * scale) as f32;
                let parent_texel = Texture::sample_level(parent_level.0, parent_level.1, pu, pv);
                Some(params.shade(f.mix(parent_texel, child_texel), neutral))
            };
            #[cfg(simd)]
            {
                let shade4 = simd::Shade::new(params, neutral);
                let fade4 = simd::Fade::new(ox as f32, oy as f32, scale as f32, f.t);
                let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv2[i]));
                let mut run4 = |t: &[crate::render::v128::v128; 2], k: &crate::render::x4::K| {
                    let c = shade4.shade_fade_uv(level, parent_level, t[0], t[1], &fade4, k);
                    crate::render::x4::Shaded { draw: k.all_ones, c, uniform: None }
                };
                if let Some(q) = raster::convex_quad(a, b, &pts) {
                    if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                        let k = crate::render::x4::K::new();
                        quad.setup.runs(|y, x0, x1| {
                            let (cut, l, r) = quad.row(y, x0, x1);
                            crate::render::x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut run4);
                        });
                    }
                } else {
                    for t in [a, b] {
                        let (p, v) = tri(t);
                        crate::render::x4::triangle(target, mask, p, v, &mut shade, &mut run4);
                    }
                }
                return;
            }
            #[cfg(not(simd))]
            {
                for t in [a, b] {
                    raster::triangle(target, mask, t.map(|i| pts[i]), t.map(|i| uv2[i]), &mut shade);
                }
                return;
            }
        }
        let opaque = neutral && tex.is_opaque();
        if opaque
            && params.opacity == 1.0
            && mask.is_none()
            && !target.cull
            && !target.counting_fragments()
            && copy_aligned(target, pts, level.0)
        {
            return;
        }
        let mut shade = |t: &[f32; 2]| {
            let texel = Texture::sample_level(level.0, level.1, t[0], t[1]);
            if opaque {
                let channel = |v: f32| ((v - 0.5) + 0.5) * params.opacity;
                Some([channel(texel[0]), channel(texel[1]), channel(texel[2]), params.opacity])
            } else {
                Some(params.shade(texel, neutral))
            }
        };
        #[cfg(simd)]
        {
            let shade4 = simd::Shade::new(params, neutral);
            let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv2[i]));
            use crate::render::{v128::v128, x4};
            let mut run4 = |&[u, v]: &[v128; 2], k: &x4::K| {
                let c = if opaque { shade4.shade_uv_opaque(level, u, v, k) } else { shade4.shade_uv(level, u, v, k) };
                x4::Shaded { draw: k.all_ones, c, uniform: None }
            };
            if let Some(q) = raster::convex_quad(a, b, &pts) {
                if let Some(quad) = raster::QuadSetup::new(target.clip, q, tri(a), tri(b)) {
                    let k = crate::render::x4::K::new();
                    let full_opaque = opaque
                        && params.opacity == 1.0
                        && level.1 == Filter::Linear
                        && level.0.w >= 2
                        && level.0.h >= 2
                        && level.0.px.len() >= level.0.w * level.0.h;
                    let copy_nearest = opaque && params.opacity == 1.0 && level.1 == Filter::Nearest;
                    let blend_linear = neutral && level.1 == Filter::Linear && (0.0..=1.0).contains(&params.opacity);
                    quad.setup.runs(|y, x0, x1| {
                        let (cut, l, r) = quad.row(y, x0, x1);
                        if full_opaque {
                            if l.gx[1] == 0.0 && l.row == r.row && l.gx == r.gx && l.p0x == r.p0x {
                                let (x0, x1, row_mask) = match mask.and_then(|m| m.clip_run(y, x0, x1)) {
                                    Some(run) if run.is_empty() => return,
                                    Some(run) => (run.start, run.end, None),
                                    None => (x0, x1, mask),
                                };
                                if row_mask.is_none() {
                                    simd::draw_opaque_const_row(target, level.0, y, x0, x1, l, &k, &mut shade);
                                    return;
                                }
                            } else {
                                simd::draw_opaque_row(target, mask, level.0, y, x0, x1, cut, l, r, &k, &mut shade);
                                return;
                            }
                        }
                        if copy_nearest {
                            let copy = |t: &mut Target, i, &[u, v]: &[v128; 2], keep| {
                                simd::copy_nearest4(t, i, level.0, u, v, keep, &k);
                            };
                            x4::row_with(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, copy);
                        } else if blend_linear {
                            let blend = |t: &mut Target, i, &[u, v]: &[v128; 2], keep| {
                                let linear = (level.0, Filter::Linear);
                                let c = if opaque {
                                    shade4.shade_uv_opaque(linear, u, v, &k)
                                } else {
                                    shade4.shade_uv(linear, u, v, &k)
                                };
                                simd::blend_neutral4(t, i, c, keep, &k);
                            };
                            x4::row_with(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, blend);
                        } else {
                            x4::row_pub(target, mask, &k, y, x0, x1, cut, l, r, &mut shade, &mut run4);
                        }
                    });
                }
            } else {
                for t in [a, b] {
                    let (p, v) = tri(t);
                    crate::render::x4::triangle(target, mask, p, v, &mut shade, &mut run4);
                }
            }
            return;
        }
        #[cfg(not(simd))]
        {
            for t in [a, b] {
                raster::triangle(target, mask, t.map(|i| pts[i]), t.map(|i| uv2[i]), &mut shade);
            }
            return;
        }
    }
    #[cfg(simd)]
    let shade4 = simd::Shade::new(params, neutral);
    for y in 0..g {
        for x in 0..g {
            let v0 = y * (g + 1) + x;
            let (v1, v2, v3) = (v0 + 1, v0 + g + 1, v0 + g + 2);
            for tri in [[v1, v0, v2], [v1, v2, v3]] {
                let p = tri.map(|i| verts[i].0);
                let v = tri.map(|i| verts[i].1);
                let lambda = mip_lambda(p, v, tw as f64, th as f64);
                if let Some((f, scale, ox, oy, ptw, pth)) = fade_uv {
                    let parent_lambda = mip_lambda(p, v, ptw, pth);
                    let level = tex.level(params.mag, Filter::Linear, lambda);
                    let parent_level = f.tex.level(params.mag, Filter::Linear, parent_lambda);
                    let mut shade = |t: &[f32; 3]| {
                        let u = t[0] / t[2];
                        let vv = t[1] / t[2];
                        let child_texel = Texture::sample_level(level.0, level.1, u, vv);
                        let pu = (ox + u as f64 * scale) as f32;
                        let pv = (oy + vv as f64 * scale) as f32;
                        let parent_texel = Texture::sample_level(parent_level.0, parent_level.1, pu, pv);
                        let mixed = f.mix(parent_texel, child_texel);
                        Some(params.shade(mixed, neutral))
                    };
                    cfg_select! {
                        simd => {
                            let fade4 = simd::Fade::new(ox as f32, oy as f32, scale as f32, f.t);
                            crate::render::x4::triangle(target, mask, p, v, &mut shade, &mut |t, k| {
                                shade4.shade_fade(level, parent_level, t, &fade4, k)
                            });
                        }
                        _ => raster::triangle(target, mask, p, v, &mut shade),
                    }
                    continue;
                }
                let mut shade = |t: &[f32; 3]| {
                    let texel = tex.sample(t[0] / t[2], t[1] / t[2], params.mag, Filter::Linear, lambda);
                    Some(params.shade(texel, neutral))
                };
                cfg_select! {
                    simd => {
                        let level = tex.level(params.mag, Filter::Linear, lambda);
                        crate::render::x4::triangle(target, mask, p, v, &mut shade, &mut |t, k| {
                            shade4.shade(level, t, k)
                        });
                    }
                    _ => raster::triangle(target, mask, p, v, &mut shade),
                }
            }
        }
    }
}
