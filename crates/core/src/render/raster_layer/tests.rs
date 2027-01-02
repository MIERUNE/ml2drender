use super::cpu::copy_aligned;
use super::*;

#[test]
fn aligned_copy_matches_raster_triangles_and_respects_clip() {
    let level =
        crate::image::Level { w: 32, h: 8, px: (0..=255u8).map(|v| [v, 255 - v, v.rotate_left(3), 255]).collect() };
    let params = RasterParams::default_paint();
    let uv = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]];
    for [x, y] in [[0., 0.], [-9., -3.], [14., 5.], [-32., 1.]] {
        let pts = [[x, y], [x + 32., y], [x, y + 8.], [x + 32., y + 8.]];
        for clip in [[0, 0, 32, 8], [3, 1, 29, 7]] {
            let blank = || {
                let mut t = Target::cleared(32, 8, [1, 2, 3, 64]);
                t.clip = clip;
                t
            };
            let mut got = blank();
            assert!(copy_aligned(&mut got, pts, &level));
            for filter in [Filter::Nearest, Filter::Linear] {
                let mut expected = blank();
                for tri in [[1, 0, 2], [1, 2, 3]] {
                    raster::triangle(&mut expected, None, tri.map(|i| pts[i]), tri.map(|i| uv[i]), &mut |t| {
                        Some(params.shade(Texture::sample_level(&level, filter, t[0], t[1]), true))
                    });
                }
                assert_eq!(got.px, expected.px);
            }
        }
    }
}

#[test]
fn aligned_copy_rejects_subpixel_and_transformed_quads() {
    let level = crate::image::Level { w: 2, h: 2, px: vec![[255; 4]; 4] };
    let mut dst = Target::cleared(4, 4, [0; 4]);
    let pts = [[0., 0.], [2., 0.], [0., 2.], [2., 2.]];
    for q in [
        pts.map(|[x, y]| [x + 0.25, y]),
        pts.map(|[x, y]| [2. - y, x]),
        pts.map(|[x, y]| [x * 2., y]),
        [pts[0], pts[1], pts[2], [2., 2.0f64.next_up()]],
    ] {
        assert!(!copy_aligned(&mut dst, q, &level));
    }
    assert_eq!(dst.px.data, [[0; 4]; 16]);
}

#[test]
fn neutral_raster_preserves_shader_rounding() {
    let mut p = RasterParams {
        opacity: 1.0,
        brightness_low: 0.0,
        brightness_high: 1.0,
        saturation: 0.0,
        contrast: 1.0,
        spin: [1.0, 0.0, 0.0],
        mag: Filter::Linear,
        fade_duration: 0.0,
    };
    assert!(p.neutral_color());
    for opacity in [0.0, 0.37, 1.0] {
        p.opacity = opacity;
        for a in [0.0, 1.0 / 255.0, 0.37, 0.5, 254.0 / 255.0, 1.0] {
            for i in 0..=1024 {
                let v = i as f32 / 1024.0;
                let texel = [a * v, a * v * 0.01, a * (1.0 - v), a];
                assert_eq!(
                    p.shade(texel, p.neutral_color()).map(f32::to_bits),
                    p.shade(texel, false).map(f32::to_bits)
                );
            }
        }
    }
    p.spin = [1.0, 0.01, 0.0];
    assert!(!p.neutral_color());
}

#[test]
fn direct_image_inverts_projective_and_bilinear_quads() {
    // 2x2 texture: TL=red, TR=green, BL=blue, BR=white.
    let img = crate::image::Image {
        w: 2,
        h: 2,
        data: vec![
            255, 0, 0, 255, 0, 255, 0, 255, // top row
            0, 0, 255, 255, 255, 255, 255, 255, // bottom row
        ],
    };
    let tex = Texture::new(&img, false);
    let params = RasterParams {
        opacity: 1.0,
        brightness_low: 0.0,
        brightness_high: 1.0,
        saturation: 0.0,
        contrast: 1.0,
        spin: [1.0, 0.0, 0.0],
        mag: Filter::Nearest,
        fade_duration: 0.0,
    };
    let view = crate::View {
        center: [0.0, 0.0],
        zoom: -1.5,
        bearing: 0.0,
        width: 64,
        height: 64,
        pixel_ratio: 1.0,
        margin: 0,
        tiled: false,
    };
    let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.0);
    // Non-parallelogram quad centered over [0, 0].
    let coords = [[-60.0, 45.0], [55.0, 40.0], [65.0, -40.0], [-65.0, -30.0]];
    let corners = coords.map(|c| [crate::tile::mercator_x(c[0]), crate::tile::mercator_y(c[1])]);
    let [px, py, _] = crate::image_warp(&corners);
    // Pure projective (blend = 0) and blended (blend = 0.5) both sample the 4 quadrants cleanly.
    for blend in [0.0, 0.5] {
        let mut dst = Target::new(64, 64);
        assert!(draw_direct_image(&mut dst, &warp, corners, [px, py, blend], &tex, &params));
        // Pixels near the 4 quadrants inside the quad have distinct quadrant colors.
        assert_eq!(dst.px[24 * 64 + 24], [255, 0, 0, 255], "TL red (blend={blend})");
        assert_eq!(dst.px[24 * 64 + 40], [0, 255, 0, 255], "TR green (blend={blend})");
        assert_eq!(dst.px[40 * 64 + 24], [0, 0, 255, 255], "BL blue (blend={blend})");
        assert_eq!(dst.px[40 * 64 + 40], [255, 255, 255, 255], "BR white (blend={blend})");
        // Corners outside the globe remain transparent.
        assert_eq!(dst.px[0], [0, 0, 0, 0]);
    }
}

#[test]
fn level_from_rho2_matches_level_from_lambda() {
    let img = crate::image::Image { w: 256, h: 256, data: vec![128; 256 * 256 * 4] };
    let tex = Texture::new(&img, true);
    for mag in [Filter::Nearest, Filter::Linear] {
        for rho2 in [
            0.0f64, 0.25, 0.999999, 1.0, 1.000001, 1.5, 2.0, 2.0001, 7.999, 8.0, 8.001, 31.99, 32.0, 32.01, 127.9,
            128.0, 128.1, 512.0, 2048.0, 8192.0, 32768.0, 1e9,
        ] {
            let lambda = if rho2 <= 1.0 {
                0.0
            } else if rho2 <= 2.0 {
                0.25
            } else {
                0.5 * rho2.log2() as f32
            };
            let (l1, f1) = tex.level(mag, Filter::Linear, lambda);
            let (l2, f2) = tex.level_from_rho2(mag, Filter::Linear, rho2);
            assert!(std::ptr::eq(l1, l2) && f1 == f2, "mismatch at rho2={rho2}");
        }
    }
}

#[test]
fn default_paint_matches_parsed_raster_layer() {
    let style = crate::style::Style::parse(serde_json::json!({
        "version": 8,
        "sources": { "r": { "type": "raster", "tiles": ["https://example.invalid/{z}/{x}/{y}.png"] } },
        "layers": [{ "id": "r", "type": "raster", "source": "r" }]
    }));
    let r = crate::Renderer::new(
        r#"{"version":8,"sources":{"r":{"type":"raster","tiles":["https://example.invalid/{z}/{x}/{y}.png"]}},"layers":[{"id":"r","type":"raster","source":"r"}]}"#,
        crate::View::tile(0, 0, 0, 256),
    )
    .unwrap();
    let parsed = RasterParams::new(&style.layers[0], &r.ctx()).unwrap();
    let default = RasterParams::default_paint();
    assert_eq!(default.opacity, parsed.opacity);
    assert_eq!(default.brightness_low, parsed.brightness_low);
    assert_eq!(default.brightness_high, parsed.brightness_high);
    assert_eq!(default.saturation, parsed.saturation);
    assert_eq!(default.contrast, parsed.contrast);
    assert_eq!(default.spin, parsed.spin);
    assert!(matches!((default.mag, parsed.mag), (Filter::Linear, Filter::Linear)));
    assert_eq!(default.fade_duration, parsed.fade_duration);
    assert!(default.neutral_color());
}

#[cfg(simd)]
#[test]
fn interior_block_range_guarantees_in_bounds_bilinear_indices() {
    let cases = [
        // (dim, x0, n_blocks, row, gx, p0x)
        (256usize, 0usize, 64usize, 0.0f64, 1.0 / 256.0, 0.0f64),
        (256, 3, 60, 1.0, -1.0 / 256.0, 3.0),
        (256, 10, 40, -0.05, 1.1 / 160.0, 10.0),
        (256, 0, 64, 0.5, 0.0, 0.0),
        (256, 0, 64, 0.001, 0.0, 0.0),
        (4, 0, 16, 0.0, 0.25, 0.0),
        (3, 0, 16, 0.5, 0.01, 0.0),
        (256, 0, 0, 0.5, 0.01, 0.0),
        (256, 3, 64, -1.0e25, 0.01, 0.0),
        (256, 3, 64, 0.0, 1e-300, 0.0),
        (256, 0, 64, f64::NAN, 0.01, 0.0),
        (256, 0, 64, 0.5, f64::INFINITY, 0.0),
    ];
    for (dim, x0, n_blocks, row, gx, p0x) in cases {
        let (b0, b1) = crate::render::x4::interior_block_range(row, gx, p0x, x0, n_blocks, dim as f64, dim);
        assert!(b0 <= b1 && b1 <= n_blocks);
        for b in b0..b1 {
            for lane in 0..4 {
                let x = x0 + b * 4 + lane;
                let tx = ((row + gx * (x as f64 + 0.5 - p0x)) * dim as f64) as f32;
                let xi = (tx - 0.5).floor() as i32;
                assert!(
                    xi >= 0 && xi < dim as i32 - 1,
                    "out of bounds xi={xi} at dim={dim} x={x} tx={tx} range=({b0},{b1})"
                );
            }
        }
    }
}

#[cfg(simd)]
#[test]
fn parent_fade_simd_matches_scalar() {
    use crate::render::v128::*;
    let mk_tex = |seed: u8| {
        let mut px = Vec::with_capacity(8 * 8);
        for y in 0..8u8 {
            for x in 0..8u8 {
                let a = 120u8.saturating_add((x.wrapping_mul(17) ^ y.wrapping_mul(31) ^ seed) % 136);
                let r = ((x.wrapping_mul(29).wrapping_add(seed) as u16) * a as u16 / 255) as u8;
                let g = ((y.wrapping_mul(37).wrapping_add(seed) as u16) * a as u16 / 255) as u8;
                let b = (((x ^ y).wrapping_mul(41).wrapping_add(seed) as u16) * a as u16 / 255) as u8;
                px.push([r, g, b, a]);
            }
        }
        Texture::from_premultiplied(8, 8, px, false)
    };
    let child_tex = mk_tex(13);
    let parent_tex = std::sync::Arc::new(mk_tex(97));
    let k = crate::render::x4::K::new();
    let params_list = [
        RasterParams::default_paint(),
        RasterParams {
            opacity: 0.72,
            brightness_low: 0.1,
            brightness_high: 0.85,
            saturation: 0.35,
            contrast: 1.25,
            spin: [0.8, 0.15, 0.05],
            mag: Filter::Linear,
            fade_duration: 300.0,
        },
    ];
    for params in &params_list {
        let neutral = params.neutral_color();
        let shade4 = simd::Shade::new(params, neutral);
        for t in [0.0f32, 0.25, 0.63, 0.99] {
            let fade =
                ParentFade { tex: std::sync::Arc::clone(&parent_tex), parent_id: TileId { z: 2, x: 1, y: 1 }, t };
            let [scale, ox, oy] = fade.part(&TileId { z: 4, x: 5, y: 6 }).unwrap();
            let fade4 = simd::Fade::new(ox as f32, oy as f32, scale as f32, t);
            let us = [0.05f32, 0.31, 0.67, 0.94];
            let vs = [0.12f32, 0.44, 0.78, 0.89];
            let child_lvl = child_tex.level(params.mag, Filter::Linear, 0.0);
            let parent_lvl = parent_tex.level(params.mag, Filter::Linear, 0.0);
            let out = shade4.shade_fade_uv(
                child_lvl,
                parent_lvl,
                f32x4(us[0], us[1], us[2], us[3]),
                f32x4(vs[0], vs[1], vs[2], vs[3]),
                &fade4,
                &k,
            );
            let got: [[f32; 4]; 4] = std::array::from_fn(|c| {
                [
                    f32x4_extract_lane::<0>(out[c]),
                    f32x4_extract_lane::<1>(out[c]),
                    f32x4_extract_lane::<2>(out[c]),
                    f32x4_extract_lane::<3>(out[c]),
                ]
            });
            for lane in 0..4 {
                let ct = Texture::sample_level(child_lvl.0, child_lvl.1, us[lane], vs[lane]);
                let pu = (ox + us[lane] as f64 * scale) as f32;
                let pv = (oy + vs[lane] as f64 * scale) as f32;
                let pt = Texture::sample_level(parent_lvl.0, parent_lvl.1, pu, pv);
                let expected = params.shade(fade.mix(pt, ct), neutral);
                for c in 0..4 {
                    assert!(
                        (got[c][lane] - expected[c]).abs() < 1e-5,
                        "neutral={neutral} t={t} lane={lane} c={c}: got={} expected={}",
                        got[c][lane],
                        expected[c]
                    );
                }
            }
        }
    }
}

#[cfg(simd)]
#[test]
fn neutral_scanlines_match_generic_quad_with_masks_and_occlusion() {
    use crate::render::{dummy_tile, x4};
    let masks = Mask::from_owners(31, 31, 2, (0..31 * 31).map(|i| u32::from(i % 5 == 2)));
    let images = Default::default();
    for bearing in [0., 27.] {
        let transform = crate::tile::Transform::new([0., 0.], (31.0_f64 / 512.).log2(), bearing, 31., 31., 1.);
        let ctx = Ctx::new(&transform, &images);
        let quad = Quad::tile(dummy_tile());
        let (_, verts) = quad.vertices(&ctx);
        let pts = [0, 1, 2, 3].map(|i| verts[i].0);
        let uv = [[0., 0.], [1., 0.], [0., 1.], [1., 1.]];
        let (a, b) = ([1, 0, 2], [1, 2, 3]);
        let q = raster::convex_quad(a, b, &pts).unwrap();
        let tri = |t: [usize; 3]| (t.map(|i| pts[i]), t.map(|i| uv[i]));
        for opaque in [true, false] {
            let data = (0..117u8)
                .flat_map(|v| [v, 255 - v, v.rotate_left(3), if opaque { 255 } else { v.wrapping_mul(11) }])
                .collect();
            let tex = Texture::new(&crate::image::Image { w: 13, h: 9, data }, false);
            for (mag, opacity) in [(Filter::Nearest, 1.), (Filter::Nearest, 0.5), (Filter::Linear, 0.63)] {
                let params = RasterParams { mag, opacity, ..RasterParams::default_paint() };
                let level = (tex.mip_level(0), mag);
                let shade = simd::Shade::new(&params, true);
                for mask in [None, Some(&masks[0])] {
                    let blank = || {
                        let mut t = Target::cleared(31, 31, [19, 46, 73, 128]);
                        if mask.is_some() {
                            t.occ = (0..31 * 31).map(|i| u8::from(i % 7 == 1)).collect();
                            t.cull = true;
                        }
                        t
                    };
                    let mut expected = blank();
                    x4::quad(
                        &mut expected,
                        mask,
                        q,
                        tri(a),
                        tri(b),
                        &mut |v| Some(params.shade(Texture::sample_level(level.0, mag, v[0], v[1]), true)),
                        &mut |&[u, v], k| {
                            let c = if opaque {
                                shade.shade_uv_opaque(level, u, v, k)
                            } else {
                                shade.shade_uv(level, u, v, k)
                            };
                            x4::Shaded { draw: k.all_ones, c, uniform: None }
                        },
                    );
                    let mut got = blank();
                    draw_quad(&mut got, &ctx, &quad, &tex, &params, mask, None);
                    assert_ne!(expected.px[15 * 31 + 15], [19, 46, 73, 128]);
                    assert_eq!(got.px, expected.px);
                }
            }
        }
    }
}

#[cfg(feature = "gpu-prototype")]
#[test]
fn projected_raster_selects_child_and_parent_mips_along_the_tilt() {
    use crate::render::gpu::picture::Pixels;
    use crate::reproject::{ProjectedView, Warp};

    // All three probes are inside one tile. Its parent has half the
    // resolution on the ground, including where both use linear filtering.
    let view = ProjectedView::fit(&ml2d_projection::test_crs::geographic(), [40., 19., 60., 39.], 128, 1., 0);
    let (warp, _) = Warp::for_camera(&view, None, 55., [0.; 4]).unwrap();
    let texture = || std::sync::Arc::new(Texture::from_premultiplied(512, 512, vec![[255; 4]; 512 * 512], true));
    let tile = TileId { z: 1, x: 1, y: 0 };
    let child = texture();
    let fade = ParentFade { tex: texture(), parent_id: tile.parent_at(0), t: 0.5 };
    let mut bytes = Vec::new();
    let mut params = RasterParams::default_paint();
    params.mag = Filter::Nearest;
    let (pictures, clips) =
        params.projected_tiles(&warp, &[(tile, &child)], &[(tile, fade)].into_iter().collect(), &mut bytes);
    let at = |y: usize| {
        let i = (y * 128 + 64) * 8;
        let id = u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize - 1;
        let [left, top, right, bottom] = clips[id];
        assert!((left..right).contains(&64) && (top..bottom).contains(&y));
        let p = &pictures[id];
        let under = p.under.as_ref().unwrap();
        assert_eq!(under.place, [0.5, 0.5, 0., 0.5]);
        let (Pixels::Image(_, level), Pixels::Image(_, parent)) = (&p.pixels, &under.pixels) else { unreachable!() };
        (*level, *parent, p.nearest, under.nearest)
    };
    assert_eq!(at(127), (0, 0, true, true));
    assert_eq!(at(64), (0, 0, true, true));
    let (child, parent, mag, parent_mag) = at(20);
    assert!(child >= 1 && child == parent + 1 && !mag && !parent_mag);
}

#[test]
fn direct_image_matches_scalar_sampling_across_odd_rows() {
    let view =
        crate::View { zoom: 2., width: 35, height: 33, bearing: 13., tiled: false, ..crate::View::tile(0, 0, 0, 35) };
    let (warp, _) = crate::reproject::Warp::new_globe(&view, 1.);
    let corners = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
    let data = (0..143u8).flat_map(|v| [v, 255 - v, v.rotate_left(3), v.wrapping_mul(11)]).collect();
    let tex = Texture::new(&crate::image::Image { w: 13, h: 11, data }, false);
    for mag in [Filter::Nearest, Filter::Linear] {
        let params = RasterParams { mag, opacity: 0.65, contrast: 1.2, ..RasterParams::default_paint() };
        let mut got = Target::cleared(35, 33, [17, 38, 49, 93]);
        let mut expected = Target::cleared(35, 33, [17, 38, 49, 93]);
        assert!(draw_direct_image(&mut got, &warp, corners, [0., 0., 1.], &tex, &params));
        // Unit-square homography and magnification throughout the center of the globe.
        let mut row = Vec::new();
        for y in 0..33 {
            warp.fill_inner_world_row(y, &mut row);
            for (x, &[u, v]) in row.iter().enumerate() {
                let texel = tex.sample(u as f32, v as f32, mag, Filter::Linear, 0.);
                expected.blend(y * 35 + x, params.shade(texel, false));
            }
        }
        assert_eq!(got.px, expected.px);
    }
}

#[test]
fn tilted_sampling_blurs_only_along_the_long_axis() {
    use super::sampling::{row_shrinks, sample_anisotropic};
    // Black and white columns, one texel wide.
    let n = 64;
    let px = (0..n * n).map(|i| if i % n % 2 == 0 { [0, 0, 0, 255] } else { [255; 4] }).collect();
    let tex = Texture::from_premultiplied(n, n, px, true);
    let at = [10.5 / n as f32, 20.5 / n as f32];
    let sample = |dx: f64, dy: f64| sample_anisotropic(&tex, Filter::Linear, at, [dx / 64., 0.], [0., dy / 64.])[0];
    assert!(sample(1., 4.) < 0.01, "the columns stay sharp where only the rows are squeezed");
    assert!((sample(4., 1.) - 0.5).abs() < 0.01, "columns that share a pixel are averaged");
    // Squeezed both ways it reads a smaller level.
    assert!((sample(4., 4.) - 0.5).abs() < 0.01);

    let row = |y: f64, step: f64| (0..8).map(|i| [0.3 + i as f64 * step, y]).collect::<Vec<_>>();
    assert!(!row_shrinks(&row(0.5, 0.009), &row(0.505, 0.009), 100.));
    assert!(row_shrinks(&row(0.5, 0.01), &row(0.53, 0.01), 100.), "the rows are apart by three texels");
    assert!(row_shrinks(&row(f64::NAN, 0.01), &row(0.5, 0.01), 100.));
}
