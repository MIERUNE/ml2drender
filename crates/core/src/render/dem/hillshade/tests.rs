use super::*;

#[inline(always)]
fn mercator_cos_lat(my: f64) -> f32 {
    mercator_cos_lat_with(mercator_cos_lat_lut(), my)
}

#[test]
fn flat_dem_has_no_slope() {
    // mapbox encoding of 0 m: 10000 / 0.1 = 100000 = (1, 134, 160).
    let img = Image { w: 4, h: 4, data: [1u8, 134, 160, 255].repeat(16) };
    let dem = Dem::new(&img, "mapbox", [0.0; 4]).unwrap();
    let tex = dem.prepare(10.0, false);
    let p = tex.sample(0.5, 0.5, Filter::Nearest, Filter::Nearest, 0.0);
    assert_eq!((p[0] * 255.0).round(), 128.0);
    assert_eq!((p[1] * 255.0).round(), 128.0);
}

#[test]
fn sloping_dem_rolling_prepare_matches_reference() {
    // Non-flat terrarium ramp: elevation increases with x and y.
    let (w, h) = (8, 8);
    let mut data = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let meters = 100.0 + x as f64 * 25.0 + y as f64 * 40.0;
            let v = (meters + 32768.0).round() as u32;
            let r = ((v >> 8) & 0xff) as u8;
            let g = (v & 0xff) as u8;
            data.extend_from_slice(&[r, g, 0, 255]);
        }
    }
    let dem = Dem::new(&Image { w, h, data }, "terrarium", [0.0; 4]).unwrap();
    let tex = dem.prepare(12.0, false);
    // Center texel must have positive dx and dy (above 128/255).
    let center = tex.sample(0.5, 0.5, Filter::Nearest, Filter::Nearest, 0.0);
    assert!(center[0] > 128.0 / 255.0, "expected positive dx slope, got {}", center[0]);
    assert!(center[1] > 128.0 / 255.0, "expected positive dy slope, got {}", center[1]);
    assert_eq!(center[2], 1.0);
    assert_eq!(center[3], 1.0);
}

#[test]
fn dem_prepare_simd_matches_scalar_across_sizes_and_encodings() {
    for dim in [3usize, 4, 5, 17, 32] {
        let mut data = Vec::with_capacity(dim * dim * 4);
        for y in 0..dim {
            for x in 0..dim {
                let r = ((x * 37 + y * 53 + 120) & 255) as u8;
                let g = ((x * 91 + y * 19 + 40) & 255) as u8;
                let b = ((x * 13 + y * 71) & 255) as u8;
                data.extend_from_slice(&[r, g, b, 255]);
            }
        }
        for (encoding, factors) in
            [("terrarium", [0.0; 4]), ("mapbox", [0.0; 4]), ("custom", [100.0, 1.0, 0.01, 500.0])]
        {
            let dem = Dem::new(&Image { w: dim, h: dim, data: data.clone() }, encoding, factors).unwrap();
            for (zoom, identity) in [(0.5, false), (3.0, false), (12.0, false), (16.0, true)] {
                let actual = dem.prepare(zoom, identity);
                let size = dem.dim + 2;
                let u = dem.unpack;
                let z = zoom as f32;
                let factor = if z < 2.0 {
                    0.4
                } else if z < 4.5 {
                    0.35
                } else {
                    0.3
                };
                let exaggeration = if z < 15.0 { (z - 15.0) * factor } else { 0.0 };
                let world_log2 = if identity { 180.0_f32.log2() } else { 25.2562 };
                let scale = dem.dim as f32 / (exaggeration + (3.0 + world_log2 - z)).exp2();
                let el = |x: usize, y: usize| {
                    let p = dem.data[y * dem.stride + x];
                    p[0] as f32 * u[0] + p[1] as f32 * u[1] + p[2] as f32 * u[2] - u[3]
                };
                let unorm = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                let (lvl, _) = actual.level(Filter::Nearest, Filter::Nearest, 0.0);
                assert_eq!((lvl.w, lvl.h), (size, size));
                for py in 0..size {
                    for col in 0..size {
                        let (a, b, c) = (el(col, py), el(col + 1, py), el(col + 2, py));
                        let (d, f) = (el(col, py + 1), el(col + 2, py + 1));
                        let (g, h, i) = (el(col, py + 2), el(col + 1, py + 2), el(col + 2, py + 2));
                        let dx = ((c + f + f + i) - (a + d + d + g)) * scale;
                        let dy = ((g + h + h + i) - (a + b + b + c)) * scale;
                        let expected = [unorm(dx / 8.0 + 128.0 / 255.0), unorm(dy / 8.0 + 128.0 / 255.0), 255, 255];
                        assert_eq!(
                            lvl.px[py * size + col],
                            expected,
                            "dim={dim} encoding={encoding} zoom={zoom} ({col},{py})"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn hillshade_rows_use_the_latitude_of_their_mercator_position() {
    for (z, y) in [(0, 0), (1, 0), (1, 1), (3, 1), (14, 4000)] {
        let scale = RowScale::new(crate::tile::TileId { z, x: 0, y });
        for v in [0.0f32, 0.25, 0.5, 0.9, 1.0] {
            let lat = crate::tile::mercator_lat((y as f64 + v as f64) / 2f64.powi(z.into()));
            assert!((scale.at(v) as f64 - lat.to_radians().cos()).abs() < 1e-5, "{z}/{y} {v}");
        }
    }
}

#[test]
fn mercator_cos_lat_matches_trig_identity() {
    for i in 1..1000 {
        let my = i as f64 / 1000.0;
        let expected = crate::tile::mercator_lat(my).to_radians().cos() as f32;
        let actual = mercator_cos_lat(my);
        assert!((actual - expected).abs() < 6e-6, "my={my}: actual={actual} expected={expected}");
    }
}

#[cfg(simd)]
#[test]
fn hillshade_simd_matches_scalar_across_all_methods() {
    use crate::render::v128::*;
    let slopes: [[f32; 2]; 12] = [
        [0.0, 0.0],
        [0.0, 1.2],
        [0.0, -0.7],
        [0.8, 0.0],
        [-1.5, 0.0],
        [0.3, 0.4],
        [-0.9, 1.7],
        [2.4, -0.5],
        [-3.1, -2.2],
        [0.01, -0.02],
        [6.5, 4.1],
        [-0.15, 3.8],
    ];
    for method in ["standard", "combined", "igor", "multidirectional", "basic"] {
        let paint = if method == "multidirectional" {
            serde_json::json!({
                "hillshade-method": method,
                "hillshade-exaggeration": 0.65,
                "hillshade-illumination-direction": [315, 45, 180],
                "hillshade-illumination-altitude": [45, 30, 60],
                "hillshade-highlight-color": ["#fff0c0", "#d0f0ff", "#ffffff"],
                "hillshade-shadow-color": ["#102040", "#301020", "#000000"],
            })
        } else {
            serde_json::json!({
                "hillshade-method": method,
                "hillshade-exaggeration": 0.65,
                "hillshade-illumination-direction": 315,
                "hillshade-illumination-altitude": 45,
                "hillshade-highlight-color": "#fff0c0",
                "hillshade-shadow-color": "#102040",
                "hillshade-accent-color": "#204010",
            })
        };
        let style = serde_json::json!({
            "version": 8,
            "sources": {"d": {"type": "raster-dem", "tiles": ["https://example.invalid/{z}/{x}/{y}.png"]}},
            "layers": [{"id": "h", "type": "hillshade", "source": "d", "paint": paint}],
        });
        let r = crate::Renderer::new(&style.to_string(), crate::View::tile(0, 0, 0, 256)).unwrap();
        let params = HillshadeParams::new(&r.style.layers[0], &r.ctx(), false).unwrap();
        let s4 = simd::Standard::new(&params, None, 1.0, 1.0);
        if method == "basic" {
            let tex = Texture::from_premultiplied(
                2,
                2,
                vec![[128, 128, 0, 255], [129, 128, 0, 255], [127, 129, 0, 255], [128, 127, 0, 255]],
                false,
            );
            let k = crate::render::x4::K::new();
            let (lvl, filter) = tex.level(params.filter, params.filter, 0.);
            let bias = f32x4_splat(hoist(0.5_f32.next_down()));
            let mask255 = i32x4_splat(hoist(255));
            for u in [0.251, 0.36, 0.475, 0.632] {
                let v = 0.433;
                let p = tex.sample(u, v, params.filter, params.filter, 0.);
                let expected = params.shade([p[0], p[1]].map(|c| (c - 128. / 255.) * 9.5));
                let mut ref_dst = Target::new(4, 1);
                ref_dst.blend(0, expected);
                let mut got_dst = Target::new(4, 1);
                s4.blend_direct(
                    lvl,
                    filter,
                    f32x4_splat(u * lvl.w as f32),
                    f32x4_splat(v * lvl.h as f32),
                    f32x4_splat(9.5),
                    None,
                    &mut got_dst,
                    0,
                    k.all_ones,
                    bias,
                    mask255,
                    &k,
                );
                assert_eq!(got_dst.px[0], ref_dst.px[0]);
            }
        }
        for chunk in slopes.as_chunks::<4>().0 {
            let d = [
                f32x4(chunk[0][0], chunk[1][0], chunk[2][0], chunk[3][0]),
                f32x4(chunk[0][1], chunk[1][1], chunk[2][1], chunk[3][1]),
            ];
            let out = s4.shade_deriv(d);
            let got: [[f32; 4]; 4] = std::array::from_fn(|c| {
                [
                    f32x4_extract_lane::<0>(out[c]),
                    f32x4_extract_lane::<1>(out[c]),
                    f32x4_extract_lane::<2>(out[c]),
                    f32x4_extract_lane::<3>(out[c]),
                ]
            });
            for (lane, &deriv) in chunk.iter().enumerate() {
                let expected = params.shade(deriv);
                if method == "basic" {
                    assert_eq!(got.map(|c| c[lane]), expected);
                }
                for c in 0..4 {
                    assert!(
                        (got[c][lane] - expected[c]).abs() < 2e-5,
                        "method={method} deriv={deriv:?} c={c}: got={} expected={}",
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
fn direct_default_hillshade_matches_standard_shading() {
    use crate::render::{v128::*, x4};
    let style = serde_json::json!({
        "version":8, "sources":{"d":{"type":"raster-dem","tiles":[]}},
        "layers":[{"id":"h","type":"hillshade","source":"d"}],
    });
    let r = crate::Renderer::new(&style.to_string(), crate::View::tile(0, 0, 0, 256)).unwrap();
    let params = HillshadeParams::new(&r.style.layers[0], &r.ctx(), false).unwrap();
    let s = simd::Standard::new(&params, None, 1., 1.);
    let tex = Texture::from_premultiplied(2, 2, vec![[148, 132, 0, 255]; 4], false);
    let (lvl, filter) = tex.level(params.filter, params.filter, 0.);
    let k = x4::K::new();
    let mut target = Target::new(4, 1);
    target.px.fill([255; 4]);
    let mut reference = Target::new(4, 1);
    reference.px.fill([255; 4]);
    let d = [20., 4.].map(|x| f32x4_splat(x * (9.5 / 255.)));
    x4::blend(&mut reference, 0, s.shade_deriv(d), k.all_ones);
    s.blend_direct(
        lvl,
        filter,
        k.one,
        k.one,
        f32x4_splat(9.5),
        None,
        &mut target,
        0,
        k.all_ones,
        f32x4_splat(0.5_f32.next_down()),
        i32x4_splat(255),
        &k,
    );
    assert_eq!(target.px, reference.px);
}
