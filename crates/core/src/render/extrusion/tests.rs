use super::shape::uses_radial_wedges;
use super::{RadialFootprint, RoofFrame, RoofShape, perspective};
use crate::{Renderer, View};
use crate::{projection::test_crs, reproject::ProjectedView};
use serde_json::json;

#[test]
fn projected_elevated_runs_match_per_column_masks() {
    use super::{ShadowColumns, ShadowSweep};
    for (w, h) in [(1, 9), (4, 7), (19, 13), (32, 17)] {
        let mut columns = ShadowColumns::new(w * h);
        for i in 0..w * h {
            if (i + 3 * (i / w)) % 17 < 9 || i % w == w - 1 {
                columns.insert(i, -1., 4., 9.);
                if i % 3 == 0 {
                    columns.insert(i, 9., 12., 15.);
                }
            }
        }
        for slope in [0., 0.173, -0.5, 0.87, -1.] {
            for dir in [[1., slope], [-1., slope], [slope, 1.], [slope, -1.]] {
                let sweep = ShadowSweep::new(w, h, dir, 1.25);
                let mut expected = vec![false; sweep.ray_count()];
                for (i, col) in columns.heads.iter().enumerate() {
                    if col.0 != 0 {
                        let (x, y) = (i % w, i / w);
                        let (a, b) = if sweep.across { (x, y) } else { (y, x) };
                        let offset = (sweep.row(a) as f64 * sweep.slope).round() as isize;
                        let j = ((b + sweep.origin()) as isize - offset) as usize;
                        expected[j - 1..=j + 1].fill(true);
                    }
                }
                assert_eq!(sweep.elevated_rays(&columns), expected, "{w}x{h} {dir:?}");
            }
        }
    }
}

#[test]
fn interval_pairs_match_individual_receivers_including_air_gaps() {
    let spans = [[0., 3.], [6., 9.], [10., 11.]];
    for k in [1e-5, 0.25, 1., 1.37, 4.] {
        let sweep = super::ShadowSweep::new(23, 41, [0.7, 1.], k);
        for n in 0..=spans.len() {
            let weighted =
                spans.map(|[lo, hi]| super::shadow::ShadowSpan { lo, hi, alpha: if lo == 0. { 0.3 } else { 0.8 } });
            let active = &spans[..n];
            let reference = |z: f32| {
                let mut cov = 0.0f32;
                for &[lo, hi] in active {
                    let from_top = (hi - z - 0.05) * sweep.inv_k;
                    let from_bottom = (z - lo + k) * sweep.inv_k;
                    cov = cov.max(from_top.min(from_bottom).clamp(0., 1.) * if lo == 0. { 0.3 } else { 0.8 });
                }
                cov
            };
            let samples = [0., 2.8, 2.95, 3., 4., 6. - k, 6. - 0.3 * k, 6., 8.95, 9., 10., 12.];
            for a in samples {
                for b in samples {
                    let expected = [reference(a), reference(b)];
                    assert_eq!(sweep.interval_pair(&weighted[..n], a, b), expected, "n={n}, k={k}, a={a}, b={b}");
                }
            }
        }
    }
}

#[cfg(simd)]
#[test]
fn two_grounded_opacities_match_weighted_rays_in_both_axes() {
    use super::{FeatureShape, RoofFrame, ShadowColumns, ShadowSweep};
    let (w, h) = (41, 29);
    let shapes = [0.8, 0.25].map(|opacity| FeatureShape {
        faces: 0..0,
        bbox: [0.; 4],
        height: 20.,
        base: 0.,
        opacity,
        color: [0; 3],
        eaves: 20.,
        roof_shape: RoofShape::Flat,
        frame: RoofFrame::default(),
        radial: None,
    });
    for slope in [0., 0.039, -0.121, 0.73, -0.93, 1.] {
        for dir in [[1., slope], [-1., slope], [slope, 1.], [slope, -1.]] {
            let sweep = ShadowSweep::new(w, h, dir, 1.25);
            let mut fast = sweep.columns(&shapes, false, true).unwrap();
            assert!(fast.stronger.is_some());
            let mut reference = ShadowColumns::for_shadows(w * h, true, false, true).unwrap();
            let mut heights = vec![-1f32; w * h];
            for (i, z) in heights.iter_mut().enumerate() {
                for (j, shape) in shapes.iter().enumerate() {
                    let hi = ((17 * i + i / w + 7 * j) % 31) as f32 - 12.;
                    if hi > 0. {
                        fast.caster(i, *z, shape, hi);
                        reference.caster(i, *z, shape, hi);
                        *z = z.max(hi);
                    }
                }
            }
            let actual = sweep.shadows(&heights, Some(&fast));
            let expected = sweep.shadows(&heights, Some(&reference));
            for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
                assert!((a - b).abs() < 1e-5, "{dir:?} pixel {i}: {a} vs {b}");
            }
        }
    }
}

#[test]
fn batched_shadows_match_individual_rays_in_both_axes_and_at_edges() {
    use super::{ShadowColumns, ShadowSweep};
    let (w, h) = (41, 29);
    let mut heights: Vec<_> = (0..w * h)
        .map(|i| match (i * 17 + i / w) % 13 {
            0..=4 => -1.,
            5..=8 => 2.5,
            _ => 17.,
        })
        .collect();
    let mut columns = ShadowColumns::new(w * h);
    let bridge = 13 * w + 19;
    columns.insert(bridge, 0., 4., 12.);
    columns.insert(bridge, 12., 17., 20.);
    heights[bridge] = 20.;
    for slope in [0., 1e-11, 0.039, -0.121, 0.2, -0.5, 0.73, -0.93, 1.] {
        for dir in [[1., slope], [-1., slope], [slope, 1.], [slope, -1.]] {
            let sweep = ShadowSweep::new(w, h, dir, 1.25);
            assert_eq!(sweep.shared_steps(), slope != 1e-11 && slope != 0.2 && slope != -0.5);
            let mut expected = vec![0.; w * h];
            sweep.horizon_rays(&heights, &mut expected);
            assert_eq!(sweep.shadows(&heights, None), expected, "ground {dir:?}");
            expected.fill(0.);
            sweep.interval_rays(&heights, &columns, &mut expected, None);
            assert_eq!(sweep.shadows(&heights, Some(&columns)), expected, "bridge {dir:?}");
        }
    }
}

#[cfg(simd)]
#[test]
fn ground_groups_match_scalar_lighting_with_optional_buffers() {
    let light = super::LightParams {
        dir: [0., 0., 1.],
        shadow_xy: [1., 0.],
        azimuth_deg: 0.0,
        tan_polar: 1.,
        color: [1.; 3],
        intensity: 1.,
        shadow_intensity: 0.75,
        explicit_ambient: None,
        ground_amb_share: [0., 0.5, 0.8],
        ground_dir_share: [1., 0.5, 0.2],
        #[cfg(simd)]
        ground_gray: false,
        #[cfg(simd)]
        white_light: true,
    };
    for shadows in [None, Some([0., 0.5, 1., 0.3])] {
        for ao in [None, Some([1., 0.25, 0., 0.8])] {
            let mut pixels = [[41, 13, 21, 64], [255, 222, 5, 255], [0; 4], [17, 60, 125, 125]];
            let expected: [[u8; 4]; 4] = std::array::from_fn(|i| {
                let mut pixel = pixels[i];
                let factor = light.ground_factor(shadows.map_or(0., |s| s[i]), ao.map_or(1., |a| a[i]));
                for c in 0..3 {
                    pixel[c] = ((f32::from(pixel[c]) * factor[c]).round() as u8).min(pixel[3]);
                }
                pixel
            });
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                super::composite::shade_ground4(simd, &light, &mut pixels, shadows.as_ref().map(|v| &v[..]), ao.as_ref().map(|v| &v[..])));
            assert_eq!(pixels, expected);
        }
    }
}

#[test]
fn ao_reuses_uniform_storage_and_saturates_far_candidates() {
    // Two overlapping 16-pixel groups. Beyond the wall, a candidate
    // with dy² + dx² > 255 must never wrap to a nearby wall.
    let (w, h) = (31, 32);
    for radius in [15., 15.01, 25.] {
        let mut emitters = vec![0.; w * h];
        emitters[..w * 3].fill(0.75);
        let storage = emitters.as_ptr();
        let mut strengths = super::AoStrengths::default();
        strengths.include(0.75);
        let light = super::occlusion::compute_ground_ao(emitters, w, h, radius, strengths);
        assert_eq!(light.as_ptr(), storage);
        for (y, row) in light.chunks_exact(w).enumerate() {
            let dy = y.saturating_sub(2) as f32;
            let a = (1. - dy * (1. / radius)).clamp(0., 1.);
            let expected = 1. - 0.75 * a * a.sqrt();
            assert!(row.iter().all(|&v| v == expected), "radius={radius}, y={y}");
        }
    }
}

#[test]
fn offscreen_ao_emitters_leave_visible_strengths_unchanged() {
    let (w, h) = (137, 31);
    for weaker in [0.7, 0.69995, 0.25] {
        let mut emitters = vec![0.; w * h];
        emitters[..300].fill(0.7);
        emitters[2_048..2_350].fill(weaker);
        for radius in [1., 6., 15.5, 25.] {
            let draw = |extra| {
                let mut bounds = super::AoStrengths::default();
                for s in [0., extra, weaker, 0.7, 0.] {
                    bounds.include(s);
                }
                super::occlusion::compute_ground_ao(emitters.clone(), w, h, radius, bounds)
            };
            assert!(draw(0.) == draw(0.95), "weaker={weaker} radius={radius}");
        }
    }
}

#[test]
fn sparse_walls_survive_skips_over_ground_and_strong_emitters() {
    // The last wall can be in any SIMD lane, or the scalar tail. With
    // no strong walls the same scan handles sparse input by itself.
    for strong in [0., 0.75] {
        for x in 17..35 {
            let mut emitters = vec![0.; 35];
            for i in (0..12).step_by(2) {
                emitters[i] = strong;
            }
            emitters[x] = 0.25;
            let mut bounds = super::AoStrengths::default();
            bounds.include(strong);
            bounds.include(0.25);
            let light = super::occlusion::compute_ground_ao(emitters, 35, 1, 3., bounds);
            assert_eq!(light[x], 0.75);
            assert!(light[x - 1] < 1.);
            assert_eq!(light[x - 3], 1.);
        }
    }
}

#[test]
fn ao_segments_and_wide_distance_transform_match_point_emitters() {
    for (w, h) in [(1, 7), (13, 9), (19, 5), (20, 5), (29, 4), (264, 2)] {
        for mixed in [false, true] {
            let mut strengths = vec![0.0; w * h];
            for (i, s) in strengths.iter_mut().enumerate() {
                *s = match (i * 17 + i / w) % 23 {
                    0..=4 if mixed => 0.24,
                    5..=15 => 0.77,
                    _ => 0.0,
                };
            }
            for r in [0.5f32, 1., 1.5, 2., 5., 7.05, 8.25, 14.99, 15., 15.01, 23.99, 24., 24.01, 260.] {
                let mut bounds = super::AoStrengths::default();
                for &s in &strengths {
                    bounds.include(s);
                }
                let actual = super::occlusion::compute_ground_ao(strengths.clone(), w, h, r, bounds);
                let inv = 1.0 / r;
                for (p, &value) in actual.iter().enumerate() {
                    let mut expected = 1.0f32;
                    for (q, &s) in strengths.iter().enumerate() {
                        let dx = (p % w).abs_diff(q % w);
                        let dy = (p / w).abs_diff(q / w);
                        let d2 = (dx * dx + dy * dy) as f32;
                        if d2 < r * r {
                            let a = (1.0 - d2.sqrt() * inv).clamp(0.0, 1.0);
                            expected = expected.min(1.0 - s * a * a.sqrt());
                        }
                    }
                    assert_eq!(value, expected, "{w}x{h} r={r} mixed={mixed} pixel={p}");
                }
            }
        }
    }
}

#[test]
fn shadow_filter_matches_unmodified_neighbors_across_clips_and_lane_tails() {
    for w in 3..24 {
        let h = 9;
        let n = w * h;
        let heights: Vec<_> = (0..n).map(|i| [-1., -1., 0., 1., 3., 8., -1.][i % 7]).collect();
        let raw: Vec<_> = (0..n)
            .map(|i| match i / w {
                0..=2 => 1.0,
                6.. => 0.0,
                _ => ((i * 13) % 17) as f32 / 17.,
            })
            .collect();
        for [x0, y0, x1, y1] in [[0, 0, w, h], [1, 1, w - 1, h - 1], [w / 3, 0, w, 5]] {
            let result = super::smooth_shadows_depth_aware(raw.clone(), &heights, w, h, [x0, y0, x1, y1]);
            for (p, &actual) in result.iter().enumerate() {
                let (x, y) = (p % w, p / w);
                if !(x0..x1).contains(&x) || !(y0..y1).contains(&y) {
                    assert_eq!(actual, raw[p]);
                    continue;
                }
                let mut weight = 0.;
                let mut sum = 0.;
                for (q, &v) in raw.iter().enumerate() {
                    let (dx, dy) = (x.abs_diff(q % w), y.abs_diff(q / w));
                    let (a, b): (f32, f32) = (heights[p], heights[q]);
                    if dx <= 1 && dy <= 1 && ((a < 0. && b < 0.) || (a >= 0. && b >= 0. && (a - b).abs() <= 2.)) {
                        let k = ((2 - dx) * (2 - dy)) as f32;
                        weight += k;
                        sum += k * v;
                    }
                }
                assert_eq!(actual, sum / weight, "width={w} x={x} y={y}");
            }
        }
    }
}

#[test]
fn joined_roofs_match_triangles_across_clips_and_elevated_columns() {
    use super::{FeatureShape, RoofFace, RoofFrame, RoofShape, RoofWindow, ShadowColumns};
    let shapes = [12., 8.].map(|height| FeatureShape {
        opacity: 1.,
        faces: 0..1,
        bbox: [-2., -1., 18., 7.],
        height,
        base: 0.,
        eaves: height,
        color: [0; 3],
        roof_shape: RoofShape::Flat,
        frame: RoofFrame::default(),
        radial: None,
    });
    let draw = |faces: &[RoofFace]| {
        let mut heights = [-1.; 19 * 7];
        let mut ids = [0; 19 * 7];
        let mut coverage = [0; 19 * 7];
        let mut ao = super::AoEmitter::F32(vec![0.; 19 * 7]);
        // One scanline crosses a bridge. Other scanlines are grounded.
        let bridge = 3 * 19 + 8;
        let mut columns = ShadowColumns::new(heights.len());
        columns.insert(bridge, -1., 15., 20.);
        heights[bridge] = 20.;
        #[cfg(simd)]
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            super::rasterize_roof(
                simd,
                &shapes,
                faces,
                RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
                RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
                0.6,
                0,
                1.,
                (0., 0., 19, 7),
                &mut heights,
                Some(&mut columns),
                &mut ao,
                &mut super::Slopes::Normals(&mut []),
                &mut ids,
                &mut coverage,
                1,
            );
        });
        #[cfg(not(simd))]
        super::rasterize_roof(
            &shapes,
            faces,
            RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
            RoofWindow { x0: 0, y0: 0, x1: 19, y1: 7 },
            0.6,
            0,
            1.,
            (0., 0., 19, 7),
            &mut heights,
            Some(&mut columns),
            &mut ao,
            &mut super::Slopes::Normals(&mut []),
            &mut ids,
            &mut coverage,
            1,
        );
        let mut intervals = Vec::new();
        columns.for_each(columns.heads[bridge], heights[bridge], |lo, hi| intervals.push((lo, hi)));
        assert_eq!(intervals, [(15., 20.), (0., 8.)]);
        let super::AoEmitter::F32(ao) = ao else { unreachable!() };
        (heights, ids, coverage, ao)
    };
    let indices = [[0, 1, 2], [2, 3, 0]];
    for offset in [0., 1. / 6., 0.5, 0.75] {
        let points = [[-2., offset], [17. + offset, -1.], [16., 5. + offset], [2., 7.]];
        let mut faces = Vec::new();
        super::append_faces(&mut faces, &points, &indices);
        assert!(matches!(faces.as_slice(), [RoofFace::Quad(_)]));
        let triangles = indices.map(|t| RoofFace::Triangle(t.map(|i| points[i as usize])));
        assert_eq!(draw(&faces), draw(&triangles));
    }
    let mut concave = Vec::new();
    super::append_faces(&mut concave, &[[0., 0.], [4., 0.], [1., 1.], [0., 4.]], &indices);
    assert!(matches!(concave.as_slice(), [RoofFace::Triangle(_), RoofFace::Triangle(_)]));
}

#[test]
fn overlapping_fringes_keep_the_highest_owner_and_center_hits() {
    let shapes = [2., 11., 7.].map(|height| super::FeatureShape {
        opacity: 1.,
        faces: 0..0,
        bbox: [0., 0., 11., 1.],
        height,
        base: 0.,
        eaves: height,
        color: [0; 3],
        roof_shape: super::RoofShape::Flat,
        frame: super::RoofFrame::default(),
        radial: None,
    });
    let mut ids = [0, 0, 0, 0, 0, 1, 0, 1, 1, 0, 0];
    let heights = [-1., 2., -1., -1., -1., -1., 2., 11., -1., -1., 2.];
    let coverage = [0, 0, 0, 0, 1, 1, 0x1ff, 0x1ff, 1, 0, 1];
    super::coverage::fringe_owners(&mut ids, &heights, &coverage, &shapes, 2);
    assert_eq!(ids, [2, 0, 2, 2, 2, 1, 0, 1, 1, 2, 0]);
}

#[test]
fn fractional_roof_edges_and_no_cracks_or_double_blending() {
    // Two triangles forming a square, displaced one third of a pixel.
    let pts = [
        [1.0 / 3.0, 1.0 / 3.0],
        [2.0 + 1.0 / 3.0, 1.0 / 3.0],
        [2.0 + 1.0 / 3.0, 2.0 + 1.0 / 3.0],
        [1.0 / 3.0, 2.0 + 1.0 / 3.0],
    ];
    let mut heights = [-1.0; 9];
    let mut ids = [0; 9];
    let mut masks = [0; 9];
    let faces = [[0, 1, 2], [0, 2, 3]].map(|corners| super::RoofFace::Triangle(corners.map(|k| pts[k])));
    let shapes = [0, 1].map(|i| super::FeatureShape {
        opacity: 1.,
        faces: i..i + 1,
        bbox: [0., 0., 3., 3.],
        height: 2.,
        base: 0.,
        eaves: 2.,
        color: [0; 3],
        roof_shape: super::RoofShape::Flat,
        frame: super::RoofFrame::default(),
        radial: None,
    });
    let mut no_ao = super::AoEmitter::Empty;
    for i in 0..shapes.len() {
        #[cfg(simd)]
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            super::rasterize_roof(
                simd,
                &shapes,
                &faces[shapes[i].faces.clone()],
                super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
                super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
                0.,
                0,
                1.,
                (0., 0., 3, 3),
                &mut heights,
                None,
                &mut no_ao,
                &mut super::Slopes::Normals(&mut []),
                &mut ids,
                &mut masks,
                i as u32,
            );
        });
        #[cfg(not(simd))]
        super::rasterize_roof(
            &shapes,
            &faces[shapes[i].faces.clone()],
            super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
            super::RoofWindow { x0: 0, y0: 0, x1: 3, y1: 3 },
            0.,
            0,
            1.,
            (0., 0., 3, 3),
            &mut heights,
            None,
            &mut no_ao,
            &mut super::Slopes::Normals(&mut []),
            &mut ids,
            &mut masks,
            i as u32,
        );
    }
    assert_eq!(masks.map(u16::count_ones), [4, 6, 2, 6, 9, 3, 2, 3, 1]);
    assert_eq!(heights, [2., 2., -1., 2., 2., -1., -1., -1., -1.]);
    assert_eq!(ids[7], 1);
}

#[test]
fn flat_roof_spans_match_the_general_path_with_ties_and_partial_groups() {
    let triangles = [[[0., 0.], [19., 0.], [19., 4.]], [[0., 0.], [19., 4.], [0., 4.]]].map(super::RoofFace::Triangle);
    let make_shape = |height| super::FeatureShape {
        opacity: 1.,
        faces: 0..2,
        bbox: [0., 0., 19., 4.],
        height,
        base: 0.,
        eaves: height,
        color: [0; 3],
        roof_shape: super::RoofShape::Flat,
        frame: super::RoofFrame::default(),
        radial: None,
    };
    let shapes = [make_shape(10.), make_shape(10.)];
    let draw = |normals: &mut [[f32; 3]], ao, window: super::RoofWindow| {
        let mut heights = std::array::from_fn::<_, 76, _>(|i| [5., 10., 15.][i % 3]);
        let mut emitters = if ao {
            let mut v = vec![0.0; 76];
            for e in v.iter_mut().step_by(3) {
                *e = 0.8;
            }
            super::AoEmitter::F32(v)
        } else {
            super::AoEmitter::Empty
        };
        let len = window.width() * (window.y1 - window.y0);
        let mut ids = vec![0; len];
        let mut masks = vec![0; len];
        #[cfg(simd)]
        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
            super::rasterize_roof(
                simd,
                &shapes,
                &triangles,
                window,
                super::RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 },
                0.4,
                0,
                1.,
                (0., 0., 19, 4),
                &mut heights,
                None,
                &mut emitters,
                &mut super::Slopes::Normals(normals),
                &mut ids,
                &mut masks,
                1,
            );
        });
        #[cfg(not(simd))]
        super::rasterize_roof(
            &shapes,
            &triangles,
            window,
            super::RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 },
            0.4,
            0,
            1.,
            (0., 0., 19, 4),
            &mut heights,
            None,
            &mut emitters,
            &mut super::Slopes::Normals(normals),
            &mut ids,
            &mut masks,
            1,
        );
        let emitters = match emitters {
            super::AoEmitter::F32(v) => v,
            super::AoEmitter::Empty => Vec::new(),
            super::AoEmitter::Indexed { .. } => unreachable!(),
        };
        (heights, ids, masks, emitters)
    };
    let full = super::RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 };
    let crop = super::RoofWindow { x0: 3, y0: 1, x1: 15, y1: 3 };
    for ao in [false, true] {
        let actual = draw(&mut [], ao, full);
        assert_eq!(actual, draw(&mut [[0.; 3]; 76], ao, full));
        assert_eq!(actual.1[..3], [1, 1, 0]);
        // Casters outside the material window still affect shadows and AO.
        let (heights, ids, masks, emitters) = draw(&mut [], ao, crop);
        assert_eq!(heights, actual.0);
        assert_eq!(emitters, actual.3);
        for y in crop.y0..crop.y1 {
            for x in crop.x0..crop.x1 {
                assert_eq!(ids[crop.index(x, y)], actual.1[full.index(x, y)]);
                assert_eq!(masks[crop.index(x, y)], actual.2[full.index(x, y)]);
            }
        }
    }
}

#[cfg(simd)]
#[test]
fn two_opacity_flat_roofs_keep_hidden_casters_across_the_clip() {
    use super::{AoEmitter, FeatureShape, RoofFace, RoofFrame, RoofWindow, ShadowSweep};
    let shapes = [(20., 0.2), (12., 0.8), (8., 0.8)].map(|(height, opacity)| FeatureShape {
        faces: 0..1,
        bbox: [0., 0., 19., 4.],
        height,
        base: 0.,
        opacity,
        color: [0; 3],
        eaves: height,
        roof_shape: RoofShape::Flat,
        frame: RoofFrame::default(),
        radial: None,
    });
    let faces = [RoofFace::Quad([[0., 0.], [19., 0.], [19., 4.], [0., 4.]])];
    // Two full groups, three tail pixels and padding on both sides.
    let window = RoofWindow { x0: 3, y0: 1, x1: 14, y1: 3 };
    let draw = |normals: &mut [[f32; 3]]| {
        let sweep = ShadowSweep::new(19, 4, [0., 1.], 1.);
        let mut columns = sweep.columns(&shapes, false, true).unwrap();
        let mut heights = [-1.; 76];
        let mut emitters = AoEmitter::F32(vec![0.; 76]);
        let mut ids = [u32::MAX; 22];
        let mut masks = [0; 22];
        for (id, shape) in shapes.iter().enumerate() {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => super::rasterize_roof(
                simd,
                &shapes,
                &faces,
                window,
                RoofWindow { x0: 0, y0: 0, x1: 19, y1: 4 },
                shape.opacity,
                0,
                1.,
                (0., 0., 19, 4),
                &mut heights,
                Some(&mut columns),
                &mut emitters,
                &mut super::Slopes::Normals(normals),
                &mut ids,
                &mut masks,
                id as u32,
            ));
        }
        let AoEmitter::F32(emitters) = emitters else { unreachable!() };
        (heights, ids, emitters, columns.stronger.unwrap().1)
    };
    let actual = draw(&mut []);
    // Requesting normals forces the per-pixel path.
    assert_eq!(actual, draw(&mut [[0.; 3]; 22]));
    assert_eq!(actual.0, [20.; 76]);
    assert_eq!(actual.1, [0; 22]);
    assert_eq!(actual.2, [0.8; 76]);
    assert_eq!(actual.3, [12.; 76]);
}

#[test]
fn subrows_match_individual_samples() {
    for start in 0..30 {
        for end in start + 1..=30 {
            for shift in [0, 3, 6] {
                let mut expected = [0u16; 10];
                for x in start..end {
                    expected[x / 3] |= 1 << (shift + x % 3);
                }
                let mut masks = [0u16; 10];
                super::coverage::mark_run(start, end, shift, &mut masks);
                assert_eq!(masks, expected);
            }
        }
    }
}

fn ortho_view(center: [f64; 2], zoom: f64, width: u32, height: u32) -> View {
    View { center, zoom, bearing: 0.0, width, height, pixel_ratio: 1.0, margin: 0, tiled: true }
}

fn render_geojson(style: serde_json::Value, view: View) -> Vec<u8> {
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap()
}

fn rect_feature(x0: f64, y0: f64, x1: f64, y1: f64, props: serde_json::Value) -> serde_json::Value {
    json!({
        "type": "Feature",
        "properties": props,
        "geometry": {
            "type": "Polygon",
            "coordinates": [[[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]]
        }
    })
}

#[test]
fn flat_roof_groups_match_narrow_views_at_material_and_shadow_edges() {
    let dx = 360. / (512. * 65536.);
    let features = [
        rect_feature(-19. * dx, -9. * dx, 6. * dx, 9. * dx, json!({"h": 8, "color": "#e08060"})),
        rect_feature(6. * dx, -9. * dx, 19. * dx, 9. * dx, json!({"h": 8, "color": "#224466"})),
        rect_feature(-13. * dx, -6. * dx, -9. * dx, 6. * dx, json!({"h": 20, "color": "#99bbcc"})),
    ];
    for intensity in [0., 0.8] {
        let style = json!({
            "version": 8,
            "light": {"position": [1.5, 270, 45], "shadow-intensity": intensity},
            "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [{"id": "b", "source": "b", "type": "fill-extrusion", "paint": {
                "fill-extrusion-height": ["get", "h"], "fill-extrusion-color": ["get", "color"]
            }}]
        });
        let full = render_geojson(style.clone(), ortho_view([0., 0.], 16., 39, 5));
        assert!(full.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
        // Three-pixel strips cannot enter the four-pixel path.
        for i in 0..13 {
            let x = (3. * i as f64 - 18.) * dx;
            let strip = render_geojson(style.clone(), ortho_view([x, 0.], 16., 3, 5));
            for y in 0..5 {
                let j = (y * 39 + i * 3) * 4;
                assert_eq!(strip[y * 12..y * 12 + 12], full[j..j + 12], "strip {i} row {y} intensity {intensity}");
            }
        }
    }
}

#[test]
fn unlit_flat_roofs_match_the_path_with_shadows() {
    let dx = 360. / (512. * 65536.);
    let mut features = Vec::new();
    for i in 0..14 {
        let (x, y) = (f64::from(i % 5) * 9.3 - 24.7, f64::from(i / 5) * 8.7 - 15.2);
        // Neighbors overlap by a fraction of a pixel, at several heights.
        let size = 5.1 + f64::from(i % 4) * 1.6;
        features.push(rect_feature(
            x * dx,
            y * dx,
            (x + size) * dx,
            (y + size) * dx,
            json!({"h": 5 + i * 7 % 11, "id": i}),
        ));
    }
    let draw = |color: &serde_json::Value, opacity: f64, shadow: f64, bearing: f64| {
        let style = json!({
            "version": 8,
            "light": {"shadow-intensity": shadow},
            "sources": {"s": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#7a9b6c"}},
                {"id": "e", "type": "fill-extrusion", "source": "s", "paint": {
                    "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-color": color,
                    "fill-extrusion-opacity": opacity,
                }},
                // Occludes some roofs.
                {"id": "top", "type": "fill", "source": "s", "filter": ["==", ["get", "id"], 6],
                    "paint": {"fill-color": "#123456"}},
            ]
        });
        render_geojson(style, View { bearing, ..ortho_view([0., 0.], 16., 47, 31) })
    };
    for color in [json!("#e08060"), json!(["match", ["%", ["get", "id"], 3], 0, "#e08060", 1, "#224466", "#99bbcc"])] {
        for opacity in [0.8, 1.] {
            for bearing in [0., 23.] {
                // Too weak to change a color, but it takes the general path.
                assert_eq!(draw(&color, opacity, 0., bearing), draw(&color, opacity, 1e-9, bearing));
            }
        }
    }
}

#[test]
fn ground_ao_window_handles_radius_beyond_addressable_pixels() {
    let style = json!({
        "version": 8,
        "sources": {"b": {"type": "geojson", "data":
            rect_feature(-0.00005, -0.00005, 0.00005, 0.00005, json!({}))
        }},
        "layers": [{"id": "b", "source": "b", "type": "fill-extrusion", "paint": {
            "fill-extrusion-height": 10,
            "fill-extrusion-ambient-occlusion-ground-intensity": 0.5,
            "fill-extrusion-ambient-occlusion-ground-radius": 1e25
        }}]
    });
    let img = render_geojson(style, ortho_view([0., 0.], 16., 17, 17));
    assert_eq!(img[(8 * 17 + 8) * 4 + 3], 255);
}

#[test]
fn ortho_extrusion_casts_directional_shadow_and_ground_ao() {
    let style = json!({
        "version": 8,
        "light": {
            "anchor": "viewport",
            "position": [1.5, 225, 45],
            "color": "#fff5e6",
            "intensity": 0.8,
            "shadow-intensity": 0.55,
            "ambient-color": "#7094df",
            "ambient-intensity": 0.35
        },
        "sources": {
            "b": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        rect_feature(-0.00025, -0.00025, 0.00025, 0.00025, json!({"h": 60, "base": 0}))
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#f0f0f0"}},
            {
                "id": "buildings",
                "type": "fill-extrusion",
                "source": "b",
                "paint": {
                    "fill-extrusion-color": "#d8cfc4",
                    "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-base": ["get", "base"],
                    "fill-extrusion-ambient-occlusion-ground-intensity": 0.5,
                    "fill-extrusion-ambient-occlusion-ground-radius": 8
                }
            }
        ]
    });
    let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
    let px = |x: usize, y: usize| {
        let i = (y * 256 + x) * 4;
        [img[i], img[i + 1], img[i + 2]]
    };
    let far_ground = px(10, 10);
    assert_eq!(far_ground, [240, 240, 240]);

    let ne_shadow = px(160, 96);
    assert!(ne_shadow[0] < far_ground[0] - 40, "expected shadow NE, got {ne_shadow:?}");
    assert!(ne_shadow[2] > ne_shadow[0] + 5, "expected cool ambient shadow tint, got {ne_shadow:?}");

    let sw_far = px(80, 176);
    assert_eq!(sw_far, far_ground);
    // Find SW edge of building along diagonal: ambient-only Ground AO (`nearness^1.5`)
    // gently darkens sunlit ground next to grounded wall without attenuating direct sunlight.
    let mut found_ao = false;
    for d in 1..60 {
        let p = px(128 - d, 128 + d);
        if p[0] < far_ground[0] && p[0] > 180 {
            found_ao = true;
            break;
        }
    }
    assert!(found_ao, "expected ambient-only ground AO darkening next to sunlit SW wall");
}

#[test]
fn taller_building_casts_shadow_onto_lower_roof_and_opacity_does_not_double_blend() {
    let style = json!({
        "version": 8,
        "light": {
            "anchor": "viewport",
            "position": [1.5, 270, 45],
            "color": "#ffffff",
            "intensity": 0.7,
            "shadow-intensity": 0.7,
            "ambient-color": "#ffffff",
            "ambient-intensity": 0.3
        },
        "sources": {
            "b": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        rect_feature(-0.0005, -0.0003, 0.0008, 0.0003, json!({"h": 20, "c": "#cc8866"})),
                        rect_feature(-0.0005, -0.0002, -0.0001, 0.0002, json!({"h": 45, "c": "#cc8866"}))
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#ffffff"}},
            {
                "id": "buildings",
                "type": "fill-extrusion",
                "source": "b",
                "paint": {
                    "fill-extrusion-color": ["get", "c"],
                    "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-opacity": 0.8
                }
            }
        ]
    });
    let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
    let px = |x: usize, y: usize| {
        let i = (y * 256 + x) * 4;
        [img[i], img[i + 1], img[i + 2]]
    };
    let tower_roof = px(100, 128);
    let podium_shadowed = px(128, 128);
    let podium_sunlit = px(175, 128);
    assert_eq!(tower_roof, podium_sunlit, "translucent overlapping roofs must not double-blend");
    assert!(
        podium_shadowed[0] + 25 < podium_sunlit[0],
        "expected tower shadow on podium roof: shadowed={podium_shadowed:?}, sunlit={podium_sunlit:?}"
    );
}

#[test]
fn elevated_skybridge_casts_detached_shadow_with_sunlit_gap_and_no_ground_ao() {
    // Narrow skybridge at x ≈ 123..133 (~11m wide) with base=30m (~25px clearance), height=45m,
    // sun from West (270°, polar 45°). Sunlight passes under the bridge onto x ≈ 136..146,
    // and the detached shadow lands further east at x ≈ 152..168.
    let style = json!({
        "version": 8,
        "light": {
            "anchor": "viewport",
            "position": [1.5, 270, 45],
            "color": "#ffffff",
            "intensity": 0.7,
            "shadow-intensity": 0.6
        },
        "sources": {
            "b": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        rect_feature(-0.00005, -0.0002, 0.00005, 0.0002, json!({"h": 45, "base": 30}))
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#f0f0f0"}},
            {
                "id": "buildings",
                "type": "fill-extrusion",
                "source": "b",
                "paint": {
                    "fill-extrusion-color": "#d0c8be",
                    "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-base": ["get", "base"],
                    "fill-extrusion-ambient-occlusion-ground-intensity": 0.6,
                    "fill-extrusion-ambient-occlusion-ground-radius": 10
                }
            }
        ]
    });
    let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
    let px = |x: usize, y: usize| {
        let i = (y * 256 + x) * 4;
        [img[i], img[i + 1], img[i + 2]]
    };
    // West of floating bridge: no ground AO (base > 0), stays pure background!
    assert_eq!(px(118, 128), [240, 240, 240], "elevated bridge must not cast ground AO");
    // Immediately east of floating bridge: sunlight passes underneath -> sunlit gap!
    let far_ground_expected = 240u8;
    assert_eq!(px(140, 128), [far_ground_expected; 3], "expected sunlit gap under elevated bridge");
    // Further east: detached shadow lands on the ground!
    let detached = px(158, 128);
    assert!(detached[0] < far_ground_expected - 30, "expected detached shadow at x=158, got {detached:?}");
}

#[test]
fn multipolygon_roofs_keep_the_courtyard_and_the_next_building() {
    let ring = |x: f64, r: f64| [[x - r, -r], [x + r, -r], [x + r, r], [x - r, r], [x - r, -r]];
    let mut courtyard = ring(-0.0004, 0.0001);
    courtyard.reverse();
    let style = json!({
        "version": 8,
        "sources": {"b": {"type": "geojson", "data": {
            "type": "Feature", "properties": {}, "geometry": {
                "type": "MultiPolygon",
                "coordinates": [[ring(-0.0004, 0.0003), courtyard], [ring(0.0004, 0.0002)]]
            }
        }}},
        "layers": [{"id": "roofs", "type": "fill-extrusion", "source": "b",
            "paint": {"fill-extrusion-height": 12}}]
    });
    let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
    let alpha = |x: usize| img[(128 * 256 + x) * 4 + 3];
    assert_eq!([alpha(72), alpha(91), alpha(128), alpha(165)], [255, 0, 0, 255]);
}

#[test]
fn shadow_columns_merge_touching_solids_and_reuse_filled_gaps() {
    let mut columns = super::ShadowColumns::new(2);
    let mut top = -1.0;
    let mut add = |columns: &mut super::ShadowColumns, lo, hi| {
        columns.insert(0, top, lo, hi);
        top = top.max(hi);
        let mut spans = Vec::new();
        columns.for_each(columns.heads[0], top, |a, b| spans.push((a, b)));
        spans
    };
    add(&mut columns, 40.0, 50.0);
    add(&mut columns, 0.0, 5.0);
    add(&mut columns, 20.0, 25.0);
    assert_eq!(add(&mut columns, 10.0, 15.0), [(40.0, 50.0), (20.0, 25.0), (10.0, 15.0), (0.0, 5.0)]);
    assert_eq!(add(&mut columns, 12.0, 32.0), [(40.0, 50.0), (10.0, 32.0), (0.0, 5.0)]);
    assert_eq!(add(&mut columns, 5.0, 40.0), [(0.0, 50.0)]);
    let allocated = columns.gaps.len();
    columns.insert(1, -1.0, 0.0, 5.0);
    columns.insert(1, 5.0, 8.0, 10.0);
    assert_eq!(columns.gaps.len(), allocated);
    assert_eq!(add(&mut columns, 60.0, 65.0), [(60.0, 65.0), (0.0, 50.0)]);
}

#[test]
fn overlapping_decks_and_building_cast_separate_shadows_in_any_order() {
    // At z16 the footprint spans x ≈ 123.7..132.3, missing the centers of the edge pixels.
    // A 45° sun from the west offsets each shadow by about 0.84 px per metre, exposing both gaps on the ground.
    let mut features = [(0, 10), (35, 42), (70, 80)]
        .map(|(base, h)| rect_feature(-0.000046, -0.0002, 0.000046, 0.0002, json!({"h": h, "base": base})));
    let render = |features: &[_]| {
        let style = json!({
            "version": 8,
            "light": {"anchor": "viewport", "position": [1.5, 270, 45], "intensity": 0.7, "shadow-intensity": 0.6},
            "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#f0f0f0"}},
                {"id": "decks", "type": "fill-extrusion", "source": "b", "paint": {
                    "fill-extrusion-color": ["case", [">", ["get", "h"], 60], "#3060ef", "#d04010"],
                    "fill-extrusion-base": ["get", "base"], "fill-extrusion-height": ["get", "h"]
                }}
            ]
        });
        render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256))
    };
    let img = render(&features);
    let edge = &img[(128 * 256 + 132) * 4..][..3];
    assert!(edge[2] > edge[0] && edge[0] > img[(128 * 256 + 128) * 4], "expected a blue fringe: {edge:?}");
    let red = |x: usize| img[(128 * 256 + x) * 4];
    for x in [137, 160, 190] {
        assert!(red(x) < 210, "missing shadow at x={x}, red={}", red(x));
    }
    for x in [147, 175, 206] {
        assert_eq!(red(x), 240, "unexpected shadow at x={x}");
    }
    features.reverse();
    assert!(img == render(&features), "roof or shadow changed with feature order");
}

#[test]
fn flat_roofs_match_gl_js_light_at_several_radii() {
    // GL JS: (color + 0.03) * (1 - intensity + intensity * min(radius * cos(polar), 1)).
    for (position, factor) in [(None, 0.99796), (Some(1.0), 0.93301), (Some(0.5), 0.71651), (Some(3.0), 1.0)] {
        let mut style = json!({
            "version": 8,
            "sources": {"b": {"type": "geojson", "data": {
                "type": "FeatureCollection",
                "features": [rect_feature(-0.0004, -0.0005, 0.0004, 0.0005, json!({}))]
            }}},
            "layers": [{
                "id": "buildings", "type": "fill-extrusion", "source": "b",
                "paint": {"fill-extrusion-color": "#808080", "fill-extrusion-height": 40}
            }]
        });
        if let Some(radius) = position {
            style["light"] = json!({"position": [radius, 210, 30]});
        }
        let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 64, 64));
        let expected = ((128.0 / 255.0 + 0.03) * factor * 255.0_f64).round() as u8;
        let i = (32 * 64 + 32) * 4;
        assert_eq!(img[i..i + 4], [expected, expected, expected, 255], "{position:?}");
    }
}

#[test]
fn pitched_roofs_shade_two_slopes_differently_and_radial_dome_has_no_dark_corners() {
    let style = json!({
        "version": 8,
        "light": {
            "anchor": "viewport",
            "position": [1.5, 270, 50],
            "color": "#ffffff",
            "intensity": 0.8,
            "shadow-intensity": 0.6,
            "ambient-color": "#88aadd",
            "ambient-intensity": 0.3
        },
        "sources": {
            "b": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        rect_feature(-0.0004, -0.0005, 0.0004, 0.0005, json!({"h": 40, "rh": 15}))
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#e8e8e8"}},
            {
                "id": "buildings",
                "type": "fill-extrusion",
                "source": "b",
                "layout": {
                    "fill-extrusion-roof-shape": "gabled",
                    "fill-extrusion-roof-direction": 90
                },
                "paint": {
                    "fill-extrusion-color": "#d0c8be",
                    "fill-extrusion-roof-color": "#c86048",
                    "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-roof-height": ["get", "rh"]
                }
            }
        ]
    });
    let img = render_geojson(style, ortho_view([0.0, 0.0], 16.0, 256, 256));
    let px = |x: usize, y: usize| {
        let i = (y * 256 + x) * 4;
        [img[i], img[i + 1], img[i + 2]]
    };
    let west_slope = px(110, 128);
    let east_slope = px(146, 128);
    assert!(
        west_slope[0] > east_slope[0] + 20,
        "expected sunlit west slope brighter than east slope: west={west_slope:?}, east={east_slope:?}"
    );

    // Square dome: sunlit SW corner must remain smoothly lit (no dead dark flat corner!).
    let dome_style = json!({
        "version": 8,
        "light": {
            "anchor": "viewport",
            "position": [1.5, 215, 45],
            "color": "#ffffff",
            "intensity": 0.75,
            "shadow-intensity": 0.5,
            "ambient-color": "#88aadd",
            "ambient-intensity": 0.35
        },
        "sources": {
            "b": {
                "type": "geojson",
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        rect_feature(-0.0004, -0.0004, 0.0004, 0.0004, json!({"h": 40, "rh": 16}))
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#e8e8e8"}},
            {
                "id": "buildings",
                "type": "fill-extrusion",
                "source": "b",
                "layout": { "fill-extrusion-roof-shape": "dome" },
                "paint": {
                    "fill-extrusion-roof-color": "#6a9a8b",
                    "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-roof-height": ["get", "rh"]
                }
            }
        ]
    });
    let dome_img = render_geojson(dome_style, ortho_view([0.0, 0.0], 16.0, 256, 256));
    let dpx = |x: usize, y: usize| {
        let i = (y * 256 + x) * 4;
        [dome_img[i], dome_img[i + 1], dome_img[i + 2]]
    };
    let sw_corner = dpx(96, 160);
    assert!(sw_corner[1] > 100, "expected sunlit SW corner of square dome to stay bright, got {sw_corner:?}");
}

#[test]
fn tile_mode_matches_combined_view_across_tile_seam() {
    let style = json!({
        "version": 8,
        "light": {
            "anchor": "map",
            "position": [1.5, 212, 42],
            "color": "#fff4e0",
            "intensity": 0.75,
            "shadow-intensity": 0.5,
            "ambient-color": "#80a0d8",
            "ambient-intensity": 0.35
        },
        "sources": {
            "b": {
                "type": "geojson",
                "buffer": 128,
                "data": {
                    "type": "FeatureCollection",
                    "features": [
                        rect_feature(-0.0008, -0.0004, 0.0006, 0.0004, json!({"h": 35}))
                    ]
                }
            }
        },
        "layers": [
            {"id": "bg", "type": "background", "paint": {"background-color": "#eeeeee"}},
            {
                "id": "buildings",
                "type": "fill-extrusion",
                "source": "b",
                "paint": {
                    "fill-extrusion-color": "#d8d0c4",
                    "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-ambient-occlusion-ground-intensity": 0.45,
                    "fill-extrusion-ambient-occlusion-ground-radius": 6
                }
            }
        ]
    });
    let left = render_geojson(style.clone(), View::tile(16, 32767, 32767, 256));
    let right = render_geojson(style, View::tile(16, 32768, 32767, 256));
    let mut max_diff = 0i32;
    for y in 0..256 {
        let li = (y * 256 + 255) * 4;
        let ri = (y * 256) * 4;
        for c in 0..3 {
            max_diff = max_diff.max((i32::from(left[li + c]) - i32::from(right[ri + c])).abs());
        }
    }
    assert!(max_diff <= 4, "expected seamless shadow/AO across tile seam, max_diff={max_diff}");
}

fn ngon_feature(cx: f64, cy: f64, r: f64, sides: usize, props: serde_json::Value) -> serde_json::Value {
    let mut ring = Vec::with_capacity(sides + 1);
    for i in 0..=sides {
        let a = (i % sides) as f64 * std::f64::consts::TAU / sides as f64;
        ring.push(json!([cx + r * a.cos(), cy + r * a.sin()]));
    }
    json!({
        "type": "Feature",
        "properties": props,
        "geometry": { "type": "Polygon", "coordinates": [ring] }
    })
}

pub(super) fn town(taller: f64) -> serde_json::Value {
    let shapes = ["flat", "gabled", "hipped", "dome", "skillion", "round", "saltbox", "pyramidal"];
    let colors = ["#d8cfc4", "#c86d51", "#6c7f91"];
    let mut features = Vec::new();
    for i in 0..64usize {
        let [x, y] = [(i % 8) as f64, (i / 8) as f64].map(|v| -0.004 + v * 0.001);
        let h = 8.0 + (i * 37 % 90) as f64 + if i == 27 { taller } else { 0.0 };
        let base = if i % 7 == 0 { h * 0.4 } else { 0.0 };
        let props = json!({"h": h, "base": base, "shape": shapes[i % 8], "c": colors[i % 3]});
        let mut f = if i % 5 == 0 {
            ngon_feature(x + 0.0004, y + 0.0004, 0.0004, 7, props)
        } else {
            rect_feature(x, y, x + 0.0007, y + 0.0008, props)
        };
        if i % 5 == 1 {
            let [a, b, c, d] = [x + 0.0002, y + 0.0002, x + 0.0005, y + 0.0006];
            f["geometry"]["coordinates"].as_array_mut().unwrap().push(json!([[a, b], [a, d], [c, d], [c, b], [a, b]]));
        }
        f["id"] = json!(i);
        features.push(f);
    }
    json!({"version": 8,
        "light": {"anchor": "map", "position": [1.5, 225, 50], "intensity": 0.7, "shadow-intensity": 0.5},
        "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
        "layers": [{"id": "bg", "type": "background", "paint": {"background-color": "#eee"}},
            {"id": "b", "type": "fill-extrusion", "source": "b",
                "layout": {"fill-extrusion-roof-shape": ["get", "shape"]},
                "paint": {"fill-extrusion-color": ["get", "c"], "fill-extrusion-height": ["get", "h"],
                    "fill-extrusion-base": ["get", "base"], "fill-extrusion-opacity": 0.9,
                    "fill-extrusion-translate": [3, -5],
                    "fill-extrusion-ambient-occlusion-ground-intensity": 0.4,
                    "fill-extrusion-ambient-occlusion-ground-radius": 6}}]})
}

#[test]
fn edited_and_moved_buildings_match_a_new_renderer() {
    let view = |x: f64, bearing: f64| View { bearing, ..ortho_view([x, 0.0], 15.3, 256, 256) };
    let mut r = Renderer::new(&town(0.0).to_string(), view(0.0, 0.0)).unwrap();
    assert!(r.needs().is_empty());
    let first = r.render().unwrap();
    let changed = town(60.0)["sources"]["b"]["data"]["features"][27].clone();
    r.update_geojson("b", &[changed], &[]).unwrap();
    for v in [view(0.0, 0.0), view(0.0003, 0.0), view(0.0003, 25.0)] {
        r.set_view(v);
        assert!(r.needs().is_empty());
        let kept = r.render().unwrap();
        assert_eq!(kept, render_geojson(town(60.0), v));
        assert_ne!(kept, first);
    }
}

#[cfg(simd)]
#[test]
fn flat_roof_groups_and_simd_transpose_match_scalar() {
    for dir_z in [0.866, 1.3] {
        for explicit_ambient in [None, Some([0.28, 0.36, 0.52])] {
            let light = super::LightParams {
                dir: [0.3, -0.4, dir_z],
                shadow_xy: [0.6, 0.8],
                azimuth_deg: 0.0,
                tan_polar: 1.0,
                color: [1.0, 0.94, 0.85],
                intensity: 0.72,
                shadow_intensity: 0.58,
                explicit_ambient,
                ground_amb_share: [0.3; 3],
                ground_dir_share: [0.7; 3],
                #[cfg(simd)]
                ground_gray: true,
                #[cfg(simd)]
                white_light: false,
            };
            for opacity in [1., 0.5, 0.17] {
                let paint = super::RoofPaint::new(&light, [216, 192, 168], opacity);
                for shadows in
                    [None, Some([0.0, 0.0, 0.0, 0.0]), Some([1.0, 1.0, 1.0, 1.0]), Some([0.0, 0.25, 0.75, 1.0])]
                {
                    let background = [[0; 4], [42, 20, 50, 120], [255; 4], [40, 60, 70, 255]];
                    let mut pixels = background;
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                        super::composite::shade_flat_roof4(simd, &light, &paint, &mut pixels, shadows.as_ref().map(|s| &s[..])));
                    for i in 0..4 {
                        let s = shadows.map_or(0.0, |v| v[i]);
                        let expected = light.shade_roof(paint.color, [0.0, 0.0, 1.0], s);
                        let [r, g, b] = expected.map(|c| f32::from(c) / 255. * opacity);
                        assert_eq!(pixels[i], super::raster::blend_pixel(background[i], [r, g, b, opacity]));
                    }
                }
            }
        }
    }
    for &(rows, cols) in &[(1, 1), (3, 5), (4, 4), (7, 11), (13, 9)] {
        let src: Vec<f32> = (0..rows * cols).map(|i| i as f32 * 0.5 + 1.0).collect();
        let t = fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
            super::shadow::transpose_f32_simd(simd, &src, rows, cols));
        for y in 0..rows {
            for x in 0..cols {
                assert_eq!(t[x * rows + y], src[y * cols + x]);
            }
        }
    }
}

#[test]
fn diagonal_and_cardinal_trig_angles_stay_on_shared_steps() {
    use super::ShadowSweep;
    let (w, h) = (37, 29);
    let heights: Vec<_> = (0..w * h).map(|i| if (i * 11 + i / w) % 7 == 0 { 16.0 } else { -1.0 }).collect();
    for deg in [0.0f64, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0] {
        let (sa, ca) = deg.to_radians().sin_cos();
        let sweep = ShadowSweep::new(w, h, [-sa, ca], 1.1);
        assert!(sweep.shared_steps(), "deg={deg} should stay on shared_steps");
        let mut expected = vec![0.0; w * h];
        sweep.horizon_rays(&heights, &mut expected);
        assert_eq!(sweep.shadows(&heights, None), expected, "deg={deg}");
    }
}

#[test]
fn wavefront_intervals_and_windowed_ao_match_full_paths() {
    use super::occlusion::{compute_ground_ao, compute_ground_ao_window};
    use super::{RoofWindow, ShadowColumns, ShadowSweep};
    let (w, h) = (43, 35);
    let mut heights = vec![-1.0f32; w * h];
    let mut columns = ShadowColumns::new(w * h);
    // Stack 6 disjoint elevated decks along multiple rays to exercise SmallSpans spill and demotion.
    for deck in 0..6 {
        let lo = 4.0 + deck as f32 * 7.0;
        let hi = lo + 3.0;
        let y0 = 3 + deck * 4;
        for y in y0..y0 + 3 {
            for x in 4..w - 4 {
                let i = y * w + x;
                columns.insert(i, heights[i], lo, hi);
                heights[i] = heights[i].max(hi);
            }
        }
    }
    for dir in [[1.0, 0.37], [-1.0, -0.37], [0.41, 1.0], [-0.41, -1.0], [1.0, 1.0]] {
        let sweep = ShadowSweep::new(w, h, dir, 1.2);
        assert!(sweep.shared_steps());
        let mut expected = vec![0.0; w * h];
        sweep.interval_rays(&heights, &columns, &mut expected, None);
        assert_eq!(sweep.shadows(&heights, Some(&columns)), expected, "dir={dir:?}");
    }

    // Windowed AO must match the full-buffer AO across short, mixed, and wide (>24 px) radii.
    let win = RoofWindow { x0: 7, y0: 5, x1: w - 6, y1: h - 4 };
    for (radius, mixed) in [(4.5f32, false), (12.0, false), (12.0, true), (28.0, false), (1e25, false), (1e25, true)] {
        let mut emitters = vec![0.0f32; w * h];
        for y in 2..h - 2 {
            for x in 2..w - 2 {
                if (x + y * 3) % 13 == 0 {
                    emitters[y * w + x] = if mixed && (x % 2 == 0) { 0.35 } else { 0.6 };
                }
            }
        }
        let bounds = || {
            let mut strengths = super::AoStrengths::default();
            for &s in &emitters {
                strengths.include(s);
            }
            strengths
        };
        let full = compute_ground_ao(emitters.clone(), w, h, radius, bounds());
        let hint = bounds();
        let cropped = compute_ground_ao_window(emitters.clone(), w, h, radius, win, hint);
        let mut palette = Vec::new();
        for &s in &emitters {
            if s > 0.0 && !palette.contains(&s) {
                palette.push(s);
            }
        }
        palette.sort_by(f32::total_cmp);
        let peak_code = palette.len() as u8;
        let mut codes = vec![0u8; w * h];
        let mut weak_rows = vec![(w, 0usize); h];
        for y in 0..h {
            for x in 0..w {
                let s = emitters[y * w + x];
                if s > 0.0 {
                    let code = (palette.iter().position(|&v| v == s).unwrap() + 1) as u8;
                    codes[y * w + x] = code;
                    if code < peak_code {
                        let row = &mut weak_rows[y];
                        row.0 = row.0.min(x);
                        row.1 = row.1.max(x + 1);
                    }
                }
            }
        }
        let indexed =
            super::occlusion::compute_ground_ao_indexed(codes, &palette, &weak_rows, w, h, radius, win, bounds());
        assert_eq!(indexed, cropped, "indexed AO mismatch for radius={radius} mixed={mixed}");
        for y in win.y0..win.y1 {
            for x in win.x0..win.x1 {
                assert_eq!(cropped[win.index(x, y)], full[y * w + x], "radius={radius} mixed={mixed} at ({x}, {y})");
            }
        }
    }
}

fn blocks(features: Vec<serde_json::Value>, paint: serde_json::Value) -> serde_json::Value {
    let mut all = json!({"fill-extrusion-color": ["get", "c"], "fill-extrusion-height": ["get", "h"],
        "fill-extrusion-base": ["coalesce", ["get", "base"], 0]});
    all.as_object_mut().unwrap().extend(paint.as_object().unwrap().clone());
    json!({"version": 8,
        "sources": {"b": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
        "layers": [{"id": "bg", "type": "background", "paint": {"background-color": "#fff"}},
            {"id": "b", "type": "fill-extrusion", "source": "b", "paint": all}]})
}

#[test]
fn overlapping_shadows_use_the_strongest_caster_at_each_receiver() {
    let unit = 360. / (512. * 65536.);
    let block = |x: f64, base: f64, h: f64, a: f64| {
        rect_feature(x * unit, -20. * unit, (x + 10.) * unit, 20. * unit, json!({"c":"#888","h":h,"base":base,"a":a}))
    };
    // At the equator each metre of height casts about 0.84 pixels east.
    let pale = block(-90., 0., 140., 0.25);
    let dark = block(-60., 0., 36., 0.75);
    let deck = block(-60., 35., 64., 0.75);
    let low = block(-44., 0., 6., 1.);
    for tiled in [true, false] {
        let view = View { tiled, ..ortho_view([0., 0.], 16., 256, 256) };
        let draw = |features, opacity, shadow| {
            let mut style = blocks(features, json!({"fill-extrusion-opacity":opacity}));
            style["light"] = json!({"position":[1.,270,45],"intensity":0.7,
                "shadow-intensity":shadow,"ambient-intensity":0.3});
            render_geojson(style, view)
        };
        let value = |image: &[u8], x: i32| image[(128 * 256 + (128 + x) as usize) * 4];
        let prop = json!(["get", "a"]);
        let baseline = draw(vec![pale.clone()], json!(1.), 0.8);
        let full = value(&baseline, -40);
        assert!(full < 160);
        let check = |image: &[u8], x, alpha: f32| {
            let expected = 255. - (255. - f32::from(full)) * alpha;
            let got = value(image, x);
            assert!((f32::from(got) - expected).abs() < 2., "tiled={tiled} x={x} got={got} expected={expected}");
        };
        check(&draw(vec![pale.clone()], prop.clone(), 0.8), -40, 0.25);
        let both = draw(vec![pale.clone(), dark.clone()], prop.clone(), 0.8);
        assert!(both == draw(vec![dark.clone(), pale.clone()], prop.clone(), 0.8));
        for (x, alpha) in [(-70, 0.25), (-40, 0.75), (5, 0.25), (60, 0.)] {
            check(&both, x, alpha);
        }
        let raised = draw(vec![pale.clone(), deck.clone()], prop.clone(), 0.8);
        for (x, alpha) in [(-42, 0.25), (-14, 0.75), (18, 0.25)] {
            check(&raised, x, alpha);
        }
        // A second solid in the same column must survive rasterization.
        let short = block(-90., 0., 36., 0.75);
        let stacked = draw(vec![pale.clone(), short.clone()], prop.clone(), 0.8);
        let reversed = draw(vec![short, pale.clone()], prop.clone(), 0.8);
        for x in [-70, -40] {
            assert_eq!(value(&stacked, x), value(&reversed, x));
        }
        check(&stacked, -70, 0.75);
        check(&stacked, -40, 0.25);
        // The lower roof sees the same shadow as an opaque building
        // casting with the corresponding reduction in light intensity.
        let roof = draw(vec![pale.clone(), dark.clone(), low.clone()], prop, 0.8);
        let reference = draw(vec![dark.clone(), low.clone()], json!(1.), 0.6);
        let unlit = draw(vec![low.clone()], json!(1.), 0.);
        assert!(value(&reference, -39) + 8 < value(&unlit, -39));
        assert!(value(&roof, -39).abs_diff(value(&reference, -39)) <= 1);
    }
}

#[test]
fn mixed_shadow_strips_match_fresh_renders_after_panning() {
    let mut style = bridges(None);
    style["layers"][1]["paint"]["fill-extrusion-opacity"] = json!(["case", ["==", ["%", ["id"], 2], 0], 0.3, 0.8]);
    let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
    for center in [[0., 0.], [0.0004, 0.], [0.0007, 0.0003], [0.00065, 0.00028], [0., 0.]] {
        let view = camera_view(center, 0.);
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == render_geojson(style.clone(), view), "{center:?}");
    }
}

#[test]
fn opacity_follows_the_visible_building_in_tiles_and_camera_views() {
    let left = rect_feature(-0.0013, -0.00033, -0.00022, 0.00033, json!({"c":"#063","h":24,"a":0.2}));
    let right = rect_feature(0.00022, -0.00033, 0.0013, 0.00033, json!({"c":"#063","h":24,"a":0.8}));
    for (tiled, pitch) in [(true, 0.), (false, 0.), (false, 45.)] {
        let view = View { tiled, ..ortho_view([0., 0.], 16., 259, 161) };
        for (shape, ao) in [("flat", 0.), ("flat", 1.), ("gabled", 1.)] {
            let render = |features, opacity| {
                let mut style = blocks(
                    features,
                    json!({
                        "fill-extrusion-opacity":opacity,
                        "fill-extrusion-ambient-occlusion-ground-radius": 14,
                        "fill-extrusion-ambient-occlusion-ground-intensity": ao
                    }),
                );
                style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
                tilted(&style, view, pitch)
            };
            let a = render(vec![left.clone()], json!(0.2));
            let b = render(vec![right.clone()], json!(0.8));
            let mixed = render(vec![left.clone(), right.clone()], json!(["get", "a"]));
            assert!(a.iter().any(|&v| v < 255) && b.iter().any(|&v| v < 255));
            // Ground in the gap, four pixels from either footprint.
            let ground = |x: usize| mixed[(80 * 259 + x) * 4];
            if ao > 0. {
                assert!(ground(145) < ground(113) && ground(113) < 255);
            } else {
                assert_eq!([ground(113), ground(145)], [255; 2]);
            }
            for (i, (&value, (&l, &r))) in mixed.iter().zip(a.iter().zip(&b)).enumerate() {
                assert!(value.abs_diff(l.min(r)) <= 1, "{tiled} {shape} byte {i}: {value} vs {l} {r}");
            }
        }
    }
}

#[test]
fn feature_state_hides_depth_ao_and_shadows_and_invalidates_cached_strips() {
    let mut upper = rect_feature(-0.00045, -0.00028, -0.00008, 0.00028, json!({"c":"#f00","h":65}));
    upper["id"] = json!(42);
    let lower = rect_feature(-0.00038, -0.0002, 0.00024, 0.0002, json!({"c":"#00f","h":12}));
    let style = |features, opacity| {
        let mut style = blocks(
            features,
            json!({"fill-extrusion-opacity":opacity,
            "fill-extrusion-ambient-occlusion-ground-radius":12,
            "fill-extrusion-ambient-occlusion-ground-intensity":1}),
        );
        style["light"] = json!({"position":[1.3,270,48],"shadow-intensity":0.8});
        style.to_string()
    };
    for tiled in [true, false] {
        let view = View { tiled, ..ortho_view([0., 0.], 16., 257, 163) };
        let mut r = Renderer::new(
            &style(vec![lower.clone(), upper.clone()], json!(["coalesce", ["feature-state", "alpha"], 1])),
            view,
        )
        .unwrap();
        let full = r.render().unwrap();
        let hidden = Renderer::new(&style(vec![lower.clone()], json!(1)), view).unwrap().render().unwrap();
        assert!(full != hidden);
        for a in [0., 0.4, 1., 0.] {
            let state = json!([{"source":"b","id":42,"state":{"alpha":a}}]).to_string();
            r.set_feature_states_json(Some(&state)).unwrap();
            let actual = r.render().unwrap();
            let expected = match a {
                0. => &hidden,
                1. => &full,
                _ => {
                    let fresh = style(vec![upper.clone(), lower.clone()], json!(["case", ["==", ["id"], 42], a, 1]));
                    let mixed = Renderer::new(&fresh, view).unwrap().render().unwrap();
                    assert!(mixed != hidden && mixed != full);
                    assert!(actual == mixed, "mixed opacity, tiled={tiled}");
                    continue;
                }
            };
            assert!(actual == *expected, "alpha={a}, tiled={tiled}");
        }
    }
}

fn camera_view(center: [f64; 2], bearing: f64) -> View {
    View { bearing, tiled: false, ..ortho_view(center, 16.5, 256, 256) }
}

#[test]
fn extrusion_patterns_select_sprites_per_feature_and_follow_runtime_updates() {
    let left = rect_feature(-0.0007, -0.0002, -0.0003, 0.0002, json!({"h":60,"image":"brick"}));
    let right = rect_feature(0.0003, -0.0002, 0.0007, 0.0002, json!({"h":60,"image":"tile"}));
    let style =
        blocks(vec![left, right], json!({"fill-extrusion-pattern":["get","image"],"fill-extrusion-color":"blue"}));
    for (tiled, pitch) in [(false, 0.), (true, 0.), (false, 55.)] {
        let view = View { tiled, ..camera_view([0., 0.], 17.) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        assert!(r.set_pitch(pitch));
        let empty = r.render().unwrap();
        assert!(empty.iter().all(|c| *c == 255));
        r.add_image_rgba("brick", &[255, 0, 0, 255, 80, 0, 0, 255], [2, 1], "{}").unwrap();
        let one = r.render().unwrap();
        r.add_image_rgba("tile", &[0, 255, 0, 255], [1, 1], "{}").unwrap();
        let both = r.render().unwrap();
        let mut reds = std::collections::BTreeSet::new();
        let mut greens = 0;
        for &[red, green, blue, _] in both.as_chunks::<4>().0 {
            if red > 0 && green == 0 && blue == 0 {
                reds.insert(red);
            }
            if red == 0 && green > 0 && blue == 0 {
                greens += 1;
            }
        }
        assert!(reds.len() > 2 && greens > 100, "{tiled:?}, {reds:?}, {greens}");
        r.remove_image("tile").unwrap();
        assert!(r.render().unwrap() == one);
        r.remove_image("brick").unwrap();
        assert!(r.render().unwrap() == empty);
    }
}

#[test]
fn extrusion_patterns_multiply_alpha_once_and_reach_the_walls() {
    let feature = rect_feature(0.0003, -0.0002, 0.0005, 0.0002, json!({"h":150}));
    let mut style = blocks(vec![feature], json!({"fill-extrusion-pattern":"brick","fill-extrusion-opacity":0.5}));
    style["light"] = json!({"intensity":0});
    let draw = |tiled, opacity| {
        let mut doc = style.clone();
        doc["layers"][1]["paint"]["fill-extrusion-opacity"] = json!(opacity);
        let mut r = Renderer::new(&doc.to_string(), View { tiled, ..camera_view([0., 0.], 0.) }).unwrap();
        r.add_image_rgba("brick", &[255, 0, 0, 128].repeat(16), [4, 4], "{}").unwrap();
        r.render().unwrap()
    };
    let full = draw(false, 1.);
    let half = draw(false, 0.5);
    let tile = draw(true, 1.);
    // At this zoom the wall runs from about x=168 to x=201. The roof
    // continues past the orthographic footprint, which ends near x=194.
    let green = |bytes: &[u8], x: usize| bytes[4 * (128 * 256 + x) + 1];
    assert!(green(&full, 180) < 160 && green(&full, 219) < 160);
    assert_eq!(green(&tile, 219), 255);
    // Bilinear filtering can touch transparent corners of the atlas.
    // Compare each pixel to the same sample at full layer opacity.
    for (a, b) in full.as_chunks::<4>().0.iter().zip(half.as_chunks::<4>().0) {
        assert!(a[1] >= 127 && a[1] == a[2]);
        let expected = (255 + u16::from(a[1])) / 2;
        assert!(expected.abs_diff(u16::from(b[1])) <= 1 && b[3] == 255);
    }
}

#[test]
fn mixed_opacity_scales_pattern_alpha_and_omits_hidden_hits() {
    let features = [(-0.0006, 0.25), (0., 0.), (0.0006, 0.75)]
        .map(|(x, a)| rect_feature(x - 0.00015, -0.0002, x + 0.00015, 0.0002, json!({"h": 16, "a": a})));
    let mut style = blocks(
        features.to_vec(),
        json!({
            "fill-extrusion-pattern": "brick", "fill-extrusion-opacity": ["get", "a"]
        }),
    );
    style["light"] = json!({"intensity":0});
    for tiled in [true, false] {
        for deferred in [true, false] {
            let mut r = Renderer::new(&style.to_string(), View { tiled, ..camera_view([0., 0.], 0.) }).unwrap();
            r.add_image_rgba("brick", &[255, 0, 0, 128].repeat(16), [4, 4], "{}").unwrap();
            r.enable_feature_queries();
            if deferred {
                r.defer_feature_hits();
            }
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            for (x, expected) in [(48, 223), (128, 255), (208, 159)] {
                let green = pixels[4 * (128 * 256 + x) + 1];
                assert!(green.abs_diff(expected) <= 1, "{tiled} {deferred} x={x} green={green}");
                let hits = index.query_json(&json!({"bounds":[x,128,x,128]}).to_string()).unwrap();
                assert_eq!(hits == "[]", x == 128);
            }
        }
    }
}

#[test]
fn tilted_patterns_apply_each_opacity_once_and_skip_hidden_hits() {
    let tower = |x: f64, a: f64| rect_feature(x - 0.00012, -0.00015, x + 0.00012, 0.00015, json!({"h":55,"a":a}));
    let draw = |features, opacity, deferred| {
        let style = blocks(features, json!({"fill-extrusion-pattern":"brick","fill-extrusion-opacity":opacity}));
        let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
        assert!(r.set_pitch(55.));
        r.add_image_rgba("brick", &[255, 0, 0, 128].repeat(16), [4, 4], "{}").unwrap();
        r.enable_feature_queries();
        if deferred {
            r.defer_feature_hits();
        }
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        let mut index = r.take_feature_index().unwrap();
        r.settle_hits();
        index.complete();
        let hits = index.query_json(r#"{"bounds":[0,0,256,256]}"#).unwrap();
        let hits: Vec<serde_json::Value> = serde_json::from_str(&hits).unwrap();
        assert!(!hits.is_empty() && hits.iter().all(|h| h["properties"]["a"] != 0.));
        pixels
    };
    let left = tower(-0.00055, 0.25);
    let right = tower(0.00055, 0.75);
    let a = draw(vec![left.clone()], json!(0.25), false);
    let b = draw(vec![right.clone()], json!(0.75), false);
    assert!(a.iter().any(|&v| v < 240) && b.iter().any(|&v| v < 200));
    for deferred in [false, true] {
        let mixed = draw(vec![left.clone(), tower(0., 0.), right.clone()], json!(["get", "a"]), deferred);
        for (&v, (&l, &r)) in mixed.iter().zip(a.iter().zip(&b)) {
            assert!(v.abs_diff(l.min(r)) <= 1);
        }
    }
}

#[test]
fn extrusion_patterns_move_with_the_building_and_respect_sprite_density() {
    let feature = rect_feature(-0.0005, -0.0003, 0.0005, 0.0003, json!({"h":0}));
    let draw = |dx: i32, ratio: i32| {
        let style =
            blocks(vec![feature.clone()], json!({"fill-extrusion-pattern":"stripe","fill-extrusion-translate":[dx,0]}));
        let mut view = camera_view([0., 0.], 0.);
        view.zoom = 16.;
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        let row = [&[255u8, 0, 0, 255].repeat(4)[..], &[0, 0, 255, 255].repeat(4)[..]].concat();
        r.add_image_rgba("stripe", &row.repeat(8), [8, 8], &json!({"pixelRatio":ratio}).to_string()).unwrap();
        r.render().unwrap()
    };
    let normal = draw(0, 1);
    let moved = draw(3, 1);
    let dense = draw(0, 2);
    let red = |bytes: &[u8], x: usize| bytes[4 * (128 * 256 + x)];
    assert!(red(&normal, 128) > red(&normal, 132));
    assert!(red(&dense, 128) > red(&dense, 130));
    for x in 100..150 {
        assert_eq!(red(&normal, x), red(&moved, x + 3));
        assert_eq!(red(&dense, x), red(&dense, x + 4));
    }
}

#[test]
fn projected_roof_stripes_repeat_on_the_output_grid() {
    let feature = rect_feature(-0.0006, -0.0006, 0.0006, 0.0006, json!({"h":0}));
    let style = blocks(vec![feature], json!({"fill-extrusion-pattern":"stripe"}));
    let params = [("Scale factor at natural origin", 1.)];
    let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
    let row = [&[255u8, 0, 0, 255].repeat(4)[..], &[0, 0, 255, 255].repeat(4)[..]].concat();
    r.add_image_rgba("stripe", &row.repeat(8), [8, 8], "{}").unwrap();
    for bearing in [0., 90.] {
        r.set_projected_view(&projected("Transverse Mercator", &params, [0., 0.], 0.85, bearing)).unwrap();
        let image = r.render().unwrap();
        let stride = if bearing == 0. { 1 } else { 256 };
        let red = |i: usize| image[4 * (128 * 256 + 128 + i * stride)];
        assert!((0..8).any(|i| red(i) != red(i + 4)));
        for i in 0..24 {
            assert_eq!(red(i), red(i + 8));
        }
    }
}

#[test]
fn patterned_buildings_do_not_fall_back_to_solid_pickable_roofs() {
    let feature = rect_feature(-0.0004, -0.0004, 0.0004, 0.0004, json!({"h":30,"c":"#f00"}));
    let style = blocks(vec![feature], json!({"fill-extrusion-pattern":"hatch"}));
    let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 0.)).unwrap();
    r.enable_feature_queries();
    assert!(r.needs().is_empty());
    assert!(r.render().unwrap().iter().all(|&v| v == 255));
    assert_eq!(r.take_feature_index().unwrap().query_json(r#"{"bounds":[128,128,128,128]}"#).unwrap(), "[]");
}

#[test]
fn tilted_patterned_roofs_and_walls_match_deferred_hits() {
    let tower = rect_feature(-0.00035, -0.00015, 0.00035, 0.00015, json!({"h":65}));
    for shape in ["flat", "gabled"] {
        let mut style = blocks(vec![tower.clone()], json!({"fill-extrusion-pattern":"brick"}));
        style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
        for deferred in [false, true] {
            let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 12.)).unwrap();
            assert!(r.set_pitch(55.));
            r.add_image_rgba("brick", &[255, 0, 0, 255], [1, 1], "{}").unwrap();
            r.enable_feature_queries();
            if deferred {
                r.defer_feature_hits();
            }
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            let mut index = r.take_feature_index().unwrap();
            r.settle_hits();
            index.complete();
            let mut count = 0;
            for y in (4..256).step_by(9) {
                for x in (4..256).step_by(9) {
                    let colored = pixels[4 * (y * 256 + x) + 1] != 255;
                    let (u, v) = (x as f64 + 0.5, y as f64 + 0.5);
                    let hits = index.query_json(&json!({"bounds":[u,v,u,v]}).to_string()).unwrap();
                    assert_eq!(hits != "[]", colored, "{shape} {deferred} {x} {y}");
                    count += usize::from(colored);
                }
            }
            assert!(count > 20);
        }
    }
}

#[test]
fn building_queries_follow_the_visible_roof_and_wall() {
    let low = rect_feature(0.0006, -0.0002, 0.0009, 0.0002, json!({"h": 20, "c": "#00f"}));
    let tall = rect_feature(0.0003, -0.0002, 0.0005, 0.0002, json!({"h": 150, "c": "#f00"}));
    for (tiled, deferred, shape) in
        [(false, false, "flat"), (false, true, "gabled"), (true, false, "gabled"), (true, true, "flat")]
    {
        let mut style = blocks(vec![tall.clone(), low.clone()], json!({}));
        style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
        let view = View { tiled, ..camera_view([0., 0.], 0.) };
        let mut r = Renderer::new(&style.to_string(), view).unwrap();
        r.enable_feature_queries();
        if deferred {
            r.defer_feature_hits();
        }
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        let mut index = r.take_feature_index().unwrap();
        r.settle_hits();
        index.complete();
        drop(r);
        let query = |bounds: [f64; 4]| -> Vec<serde_json::Value> {
            serde_json::from_str(&index.query_json(&json!({"bounds":bounds}).to_string()).unwrap()).unwrap()
        };
        assert!(query([0., 0., 16., 16.]).is_empty());
        let all = query([0., 0., 256., 256.]);
        assert!(all.iter().all(|hit| hit["layerType"] == "fill-extrusion"));
        for h in [20, 150] {
            assert!(
                all.iter().any(|hit| hit["properties"]["h"].as_f64() == Some(f64::from(h))),
                "{tiled} {shape} {all:?}"
            );
        }
        let mut red = 0;
        for x in 128..256 {
            let i = 4 * (129 * 256 + x);
            let px = &pixels[i..i + 3];
            // Orthographic edges use coverage AA. A partially red pixel
            // can have its center outside the geometric footprint.
            if px[1] > 30 || px[0].abs_diff(px[2]) < 50 {
                continue;
            }
            let p = x as f64 + 0.5;
            let hits = query([p, 129.5, p, 129.5]);
            let h = if px[0] > px[2] {
                red += 1;
                150
            } else {
                20
            };
            assert_eq!(hits.len(), 1, "{tiled} {shape} {x}");
            assert_eq!(hits[0]["properties"]["h"].as_f64(), Some(f64::from(h)), "{tiled} {shape} {x}");
        }
        assert!(red > 10);
    }
}

#[test]
fn perspective_shows_walls_and_the_nearest_surface_in_any_order() {
    let low = rect_feature(0.0006, -0.0002, 0.0009, 0.0002, json!({"h": 20, "c": "#00f"}));
    let tall = rect_feature(0.0003, -0.0002, 0.0005, 0.0002, json!({"h": 150, "c": "#f00"}));
    let draw = |features| render_geojson(blocks(features, json!({})), camera_view([0.0, 0.0], 0.0));
    let picture = draw(vec![low.clone(), tall.clone()]);
    assert_eq!(picture, draw(vec![tall.clone(), low.clone()]));
    // The tall roof leans over the low building, and its wall faces the center.
    let blue = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[2] > p[0]).count();
    assert!(blue(&picture) < blue(&draw(vec![low])));
    let red: std::collections::HashSet<_> =
        picture.as_chunks::<4>().0.iter().filter(|p| p[0] > 40 && p[1] < 40 && p[2] < 40).collect();
    assert!(red.len() > 10, "a wall that runs north gets darker towards the ground");
    let turned = render_geojson(blocks(vec![tall], json!({})), camera_view([0.0004, -0.0004], 0.0));
    let shades: std::collections::HashSet<_> = turned.as_chunks::<4>().0.iter().collect();
    assert!(shades.len() > 10, "so does one that runs east");
}

#[test]
fn plain_buildings_match_the_path_with_shadows_at_every_edge() {
    let draw = |shape: &serde_json::Value, opacity: f64, shadow: f64, view: View| {
        let mut style = town(0.);
        style["light"]["shadow-intensity"] = json!(shadow);
        style["layers"][1]["layout"]["fill-extrusion-roof-shape"] = shape.clone();
        let paint = style["layers"][1]["paint"].as_object_mut().unwrap();
        paint.retain(|name, _| !name.contains("ambient-occlusion"));
        paint["fill-extrusion-opacity"] = json!(opacity);
        render_geojson(style, view)
    };
    for shape in [json!("flat"), json!(["get", "shape"])] {
        for opacity in [0.7, 1.] {
            for (center, bearing) in [([0., 0.], 0.), ([0.0021, 0.0013], 31.), ([-0.0045, 0.003], 200.)] {
                // Small enough to cut buildings on all sides and to leave others out of view.
                let view = || View { width: 171, height: 123, ..camera_view(center, bearing) };
                let plain = draw(&shape, opacity, 0., view());
                assert!(plain.as_chunks::<4>().0.iter().any(|p| p != &plain[..4]));
                // Too weak to change a color, but it keeps every building and its triangles.
                assert!(plain == draw(&shape, opacity, 1e-9, view()), "{shape} {opacity} {center:?} {bearing}");
            }
        }
    }
}

fn tilted(style: &serde_json::Value, view: View, pitch: f64) -> Vec<u8> {
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    assert!(r.set_pitch(pitch));
    assert!(r.needs().is_empty());
    r.render().unwrap()
}

#[test]
fn a_tilt_finds_the_places_that_it_shows() {
    let level = crate::tile::Transform::new([10., 50.], 15., 20., 300., 200., 1.5);
    let pitch = 52f64.to_radians();
    let tilt = perspective::BuildingCamera::new(&level, [pitch.sin(), pitch.cos()], 0.);
    tilt.check();
}

proptest::proptest! {
    #![proptest_config(crate::proptests::cases(256))]

    /// The shadows of a part of a picture have to cover all that it can show.
    #[test]
    fn a_part_of_a_tilt_knows_the_ground_below_all_that_it_shows(
        pitch in 1f64..85.,
        roll in proptest::sample::select(vec![0., 0., 20., 90., 200.]),
        clip in [0usize..200, 0usize..100, 1usize..200, 1usize..100],
        // From almost nothing to beyond the camera.
        height in proptest::prop_oneof![0f64..30., 0f64..400.],
        places in proptest::collection::vec([0f64..=1., 0f64..=1., 0f64..=1.], 20),
    ) {
        let level = crate::tile::Transform::new([0., 0.], 15., 0., 200., 100., 1.);
        let tilt = perspective::BuildingCamera::new(&level, pitch.to_radians().sin_cos().into(), roll);
        let clip = [clip[0], clip[1], (clip[0] + clip[2]).min(200), (clip[1] + clip[3]).min(100)];
        let ground = tilt.receivers(clip, height);
        for [u, v, z] in places {
            let p = [[clip[0], clip[2]], [clip[1], clip[3]]].map(|ends| ends.map(|v| v as f64));
            let p = [p[0][0] + u * (p[0][1] - p[0][0]), p[1][0] + v * (p[1][1] - p[1][0])];
            // The height along a line of sight changes evenly from that of the camera.
            let camera = tilt.place(p, 0.).1;
            let fall = camera - tilt.place(p, 1.).1;
            let w = (camera - z * height.min(camera)) / fall;
            // Lines that end beyond the map can still meet high buildings before.
            if fall <= 0. || w > camera / tilt.end {
                continue;
            }
            let place = tilt.place(p, w).0;
            let inside = ground.iter().zip(ground.iter().cycle().skip(1)).all(|(a, b)| {
                let way = [b[0] - a[0], b[1] - a[1]];
                way[0] * (place[1] - a[1]) - way[1] * (place[0] - a[0]) >= -1e-3 * way[0].hypot(way[1])
            });
            proptest::prop_assert!(ground.len() > 2 && inside, "{place:?} {ground:?}");
        }
    }
}

#[test]
fn a_tilted_building_stands_on_its_fill() {
    let rect = || rect_feature(0.0001, -0.0003, 0.0006, 0.0002, json!({"h": 0.001, "c": "#000"}));
    let walls = blocks(vec![rect()], json!({"fill-extrusion-vertical-gradient": false}));
    let mut ground = walls.clone();
    ground["layers"][1] =
        json!({"id": "b", "type": "fill", "source": "b", "paint": {"fill-color": "#000", "fill-antialias": false}});
    for (pitch, bearing, pixel_ratio, margin, height) in
        [(30., 0., 1., 0, 256), (60., 0., 1., 0, 256), (60., 130., 2., 0, 201), (45., -20., 1.5, 20, 256)]
    {
        let view = View { pixel_ratio, margin, height, ..camera_view([0.0002, 0.0], bearing) };
        let (standing, lying) = (tilted(&walls, view, pitch), tilted(&ground, view, pitch));
        assert!(differing(&lying, &vec![255; lying.len()], 130) > 20);
        let share = differing(&standing, &lying, 130);
        assert!(share <= 1, "{share} of 1000 pixels at {pitch} {bearing}");
        assert!(differing(&lying, &render_geojson(ground.clone(), view), 130) > 5, "it tilts");
    }
}

#[test]
fn a_tilt_shows_the_nearest_surface_in_any_order() {
    let features = || -> Vec<_> {
        (0..5)
            .map(|i| {
                let y = -0.0005 + 0.0002 * f64::from(i);
                rect_feature(-0.0004, y, 0.0004, y + 0.0001, json!({"h": 20 + 15 * i, "c": format!("#{i}{i}8")}))
            })
            .collect()
    };
    let view = camera_view([0., 0.], 10.);
    let forward = tilted(&blocks(features(), json!({})), view, 55.);
    let backward = tilted(&blocks(features().into_iter().rev().collect(), json!({})), view, 55.);
    assert!(forward == backward);
    assert!(forward != render_geojson(blocks(features(), json!({})), view));
}

#[test]
fn queries_find_the_surface_that_a_tilt_shows() {
    let low = rect_feature(-0.0003, 0.0001, 0.0003, 0.0004, json!({"h": 30, "c": "#00f"}));
    let tall = rect_feature(-0.0001, -0.0003, 0.0002, -0.0001, json!({"h": 60, "c": "#f00"}));
    for (pitch, deferred, shape) in
        [(40., false, "flat"), (60., true, "flat"), (60., false, "gabled"), (50., true, "dome")]
    {
        let mut style = blocks(vec![tall.clone(), low.clone()], json!({}));
        style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": shape});
        let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 20.)).unwrap();
        assert!(r.set_pitch(pitch));
        r.enable_feature_queries();
        if deferred {
            r.defer_feature_hits();
        }
        assert!(r.needs().is_empty());
        let pixels = r.render().unwrap();
        let mut index = r.take_feature_index().unwrap();
        r.settle_hits();
        index.complete();
        let mut seen = [0; 3];
        for (i, px) in pixels.as_chunks::<4>().0.iter().enumerate().step_by(7) {
            let [x, y] = [i % 256, i / 256].map(|v| v as f64 + 0.5);
            let hits = index.query_json(&json!({"bounds": [x, y, x, y]}).to_string()).unwrap();
            let hits: Vec<serde_json::Value> = serde_json::from_str(&hits).unwrap();
            let (surface, expected) = match px {
                [r, _, b, _] if r > b => (0, vec![60.]),
                [r, _, b, _] if r < b => (1, vec![30.]),
                _ => (2, vec![]),
            };
            seen[surface] += 1;
            let found: Vec<_> = hits.iter().map(|hit| hit["properties"]["h"].as_f64().unwrap()).collect();
            assert_eq!(found, expected, "{x} {y} {pitch} {shape}");
        }
        assert!(seen.iter().all(|&n| n > 100), "{seen:?}");
    }
}

#[test]
fn a_tilt_cuts_buildings_that_reach_the_camera() {
    // The camera is 384 pixels away, and at this pitch half as high.
    let m_per_px = super::EARTH_CIRCUMFERENCE_M / (512. * 16.5f64.exp2());
    let camera = 384. * 60f64.to_radians().cos() * m_per_px;
    // South of the view, around the place below the camera.
    let around = |h: f64| rect_feature(-0.0004, -0.004, 0.0004, -0.0003, json!({"h": h, "c": "#00f"}));
    for shape in ["flat", "gabled", "dome"] {
        let draw = |h: f64| {
            let mut style = blocks(vec![around(h)], json!({}));
            style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": shape});
            tilted(&style, camera_view([0., 0.], 0.), 60.)
        };
        let share = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[2] > p[0]).count();
        assert!(share(&draw(0.5 * camera)) > 1000, "{shape}");
        // From inside, walls show only their backs, which are left out.
        assert_eq!(share(&draw(3. * camera)), 0, "{shape}");
    }
}

#[test]
fn kept_shadows_match_new_ones_at_any_pitch() {
    let style = bridges(None);
    let mut r = Renderer::new(&style.to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
    let mut reused = 0;
    for (lng, bearing, pitch) in
        [(0., 0., 0.), (0., 0., 35.), (0.0001, 0., 35.), (0.0001, 25., 60.), (0.0001, 25., 0.), (0., 0., 0.)]
    {
        let view = camera_view([lng, 0.], bearing);
        let before = r.shadow_strips.borrow().clone();
        r.set_view(view);
        r.set_pitch(pitch);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == tilted(&style, view, pitch), "{lng} {bearing} {pitch}");
        reused += r.shadow_strips.borrow().shared(&before).1;
    }
    assert!(reused > 0);
}

#[test]
fn map_tiles_do_not_tilt() {
    let style = bridges(None);
    let view = View { tiled: true, ..camera_view([0., 0.], 0.) };
    assert!(tilted(&style, view, 50.) == render_geojson(style.clone(), view));
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    assert!(!r.set_pitch(crate::MAX_PITCH + 1.) && !r.set_pitch(-1.) && !r.set_pitch(f64::NAN));
}

#[test]
fn translucent_perspective_blends_one_surface_per_pixel() {
    let features = || {
        (0..6)
            .map(|i| {
                let x = 0.0002 + 0.0001 * i as f64;
                rect_feature(x, -0.0003, x + 0.0002, 0.0003, json!({"h": 30 + 20 * i, "c": "#000"}))
            })
            .collect()
    };
    let dark = json!({"fill-extrusion-opacity": 0.5, "fill-extrusion-vertical-gradient": false});
    let mut style = blocks(features(), dark);
    style["light"] = json!({"intensity": 0});
    let picture = render_geojson(style, camera_view([0.0, 0.0], 0.0));
    let shades: std::collections::HashSet<_> = picture.as_chunks::<4>().0.iter().collect();
    assert_eq!(shades.len(), 2, "{shades:?}");
}

#[test]
fn perspective_cuts_buildings_that_reach_the_camera() {
    let around = |h: f64, base: f64| {
        let props = json!({"h": h, "base": base, "c": "#f00"});
        render_geojson(
            blocks(vec![rect_feature(-0.0004, -0.0004, 0.0004, 0.0004, props)], json!({})),
            camera_view([0.0, 0.0], 0.0),
        )
    };
    let white = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[..3] == [255; 3]).count();
    assert_eq!(white(&around(2000.0, 1000.0)), 256 * 256);
    // The camera is inside. Every wall shows its back, which GL JS leaves out.
    assert_eq!(white(&around(2000.0, 0.0)), 256 * 256);
}

#[test]
fn kept_perspective_matches_a_new_renderer() {
    let style = |taller: f64| {
        let mut style = town(taller);
        style["layers"][1]["layout"] = json!({});
        style
    };
    let mut r = Renderer::new(&style(0.0).to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap();
    let changed = style(60.0)["sources"]["b"]["data"]["features"][27].clone();
    r.update_geojson("b", &[changed], &[]).unwrap();
    for v in [camera_view([0.0, 0.0], 0.0), camera_view([0.0003, 0.0], 0.0), camera_view([0.0003, 0.0], 25.0)] {
        r.set_view(v);
        assert!(r.needs().is_empty());
        let kept = r.render().unwrap();
        assert_eq!(kept, render_geojson(style(60.0), v));
        assert_ne!(kept, render_geojson(style(60.0), View { tiled: true, ..v }));
    }
}

#[test]
fn a_query_inside_one_tile_excludes_the_other_tiles_buffer() {
    let building = rect_feature(-0.0003, 0.0018, 0.0003, 0.0022, json!({"h":30,"c":"#f00"}));
    for shape in ["flat", "gabled"] {
        let mut style = blocks(vec![building.clone()], json!({}));
        style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape":shape});
        for tiled in [false, true] {
            let view = View { tiled, ..camera_view([0., 0.002], 0.) };
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            r.enable_feature_queries();
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            assert_eq!(pixels, render_geojson(style.clone(), view));
            let index = r.take_feature_index().unwrap();
            for x in [110., 140.] {
                let q = json!({"bounds":[x,125.,x+5.,130.]});
                let hits: Vec<serde_json::Value> =
                    serde_json::from_str(&index.query_json(&q.to_string()).unwrap()).unwrap();
                assert_eq!(hits.len(), 1, "{tiled} {shape} {x} {hits:?}");
            }
        }
    }
}

#[test]
fn a_raised_roof_near_a_tile_edge_has_one_direction() {
    // The buffer of the tile to the south cuts this building to a shape that is wider than long.
    let house = rect_feature(0.0014, 0.0003, 0.0018, 0.0008, json!({"h": 80, "c": "#8c9fb1"}));
    let mut style = blocks(vec![house], json!({}));
    style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": "gabled"});
    for tiled in [true, false] {
        let view = View { tiled, ..ortho_view([0.0016, 0.00055], 17.6, 200, 200) };
        let picture = render_geojson(style.clone(), view);
        for x in [70, 130] {
            let shades: std::collections::HashSet<_> = (60..140).map(|y| &picture[(y * 200 + x) * 4..][..4]).collect();
            assert_eq!(shades.len(), 1, "column {x}, tiled {tiled}");
        }
    }
}

#[test]
fn roofs_change_pitch_where_their_shape_does() {
    let ring = [[-20., -40.], [20., -40.], [20., 40.], [-20., 40.]];
    let frame = RoofFrame::compute(&ring, None);
    for (shape, p, expected) in crate::render::fill::ROOF_HEIGHTS {
        let roof = perspective::Roof { shape, frame, radial: None, eaves: 5., rise: 10., m_per_px: 1. };
        let height = (f64::from(roof.at(p).0) - 5.) / 10.;
        assert!((height - expected).abs() < 1e-5, "{shape:?} at {p:?}: {height}");
    }
}

#[test]
fn roof_facets_cover_the_footprint_and_follow_its_heights() {
    let shapes = [
        RoofShape::Skillion,
        RoofShape::Gabled,
        RoofShape::Gambrel,
        RoofShape::Saltbox,
        RoofShape::Round,
        RoofShape::Hipped,
        RoofShape::HalfHipped,
        RoofShape::Mansard,
        RoofShape::Pyramidal,
        RoofShape::Dome,
    ];
    let box_ = vec![[10., 20.], [90., 30.], [84., 78.], [4., 68.]];
    // The centroid does not see every edge, so there are no radial faces.
    let hook = vec![[0., 0.], [90., 0.], [90., 90.], [70., 90.], [70., 8.], [0., 8.]];
    for ring in [box_, hook] {
        let area = |p: &[[f64; 2]]| {
            let next = p.iter().cycle().skip(1);
            p.iter().zip(next).map(|(a, b)| a[0] * b[1] - b[0] * a[1]).sum::<f64>() * 0.5
        };
        let (mut indices, mut cut) = (Vec::new(), earcut::Earcut::new());
        cut.earcut(ring.iter().copied(), &[], &mut indices);
        for shape in shapes {
            let radial = uses_radial_wedges(shape).then(|| RadialFootprint::from_ring(&ring)).flatten();
            let frame = RoofFrame::compute(&ring, None);
            let roof = perspective::Roof { shape, frame, radial, eaves: 5., rise: 20., m_per_px: 1. };
            let creases = roof.creases();
            let mut covered = 0.;
            for t in indices.as_chunks::<3>().0 {
                roof.facets(t.map(|i: usize| ring[i]), &creases, &mut |part| {
                    covered += area(part).abs();
                    let n = part.len() as f64;
                    let middle = [0, 1].map(|k| part.iter().map(|p| p[k]).sum::<f64>() / n);
                    let mean = part.iter().map(|&p| f64::from(roof.at(p).0)).sum::<f64>() / n;
                    let miss = (f64::from(roof.at(middle).0) - mean).abs();
                    assert!(miss < if roof.curved() { 1. } else { 1e-3 }, "{shape:?}: {miss} at {middle:?}");
                });
            }
            assert!((covered - area(&ring).abs()).abs() < 1e-3, "{shape:?}: {covered}");
        }
    }
}

#[test]
fn hipped_roofs_and_their_walls_are_cut_only_where_they_bend() {
    // Two sides and both halves of two ends. The breaks of a mansard double them.
    for (shape, parts) in [(RoofShape::Hipped, 6), (RoofShape::HalfHipped, 6), (RoofShape::Mansard, 12)] {
        for ring in [[[10., 20.], [90., 30.], [84., 78.], [4., 68.]], [[20., 10.], [30., 90.], [78., 84.], [68., 4.]]] {
            let frame = RoofFrame::compute(&ring, None);
            let roof = perspective::Roof { shape, frame, radial: None, eaves: 5., rise: 20., m_per_px: 1. };
            let creases = roof.creases();
            let mut count = 0;
            creases.split(&ring, &mut |_| count += 1);
            assert_eq!(count, parts, "{shape:?}");
            // Walls in every direction through the roof.
            for i in 0..360 {
                let (sin, cos) = (f64::from(i) * 0.5_f64).to_radians().sin_cos();
                let off = f64::from(i * 7 % 50 - 25) * 0.7;
                let [a, b] = [-60., 60.].map(|t| [47. + t * cos - off * sin, 49. + t * sin + off * cos]);
                let at = |t: f64| roof.at(crate::render::roof::mix(a, b, t));
                let inside = |t: f64| (at(t).0 - roof.eaves).abs() > 0.1;
                let mut cuts = creases.cuts(a, b);
                cuts.sort_by(f64::total_cmp);
                // Only the center line, which also halves the ends, can cut where nothing bends.
                let even = |t: f64| inside(t) && at(t - 1e-6).1 == at(t + 1e-6).1;
                assert!(cuts.iter().filter(|&&t| even(t)).count() <= 1, "{shape:?}: wall {i}");
                for k in 1..1000 {
                    let [s, t] = [k, k + 1].map(|k| f64::from(k) / 1001.);
                    if inside(s) && inside(t) && at(s).1 != at(t).1 {
                        assert!(cuts.iter().any(|c| (s..=t).contains(c)), "{shape:?}: a bend at {s} of wall {i}");
                    }
                }
            }
        }
    }
}

#[test]
fn domes_are_cut_into_strips_within_each_face() {
    let ring = [[10., 20.], [90., 30.], [84., 78.], [4., 68.]];
    let frame = RoofFrame::compute(&ring, None);
    for (shape, strips) in [(RoofShape::Pyramidal, 1), (RoofShape::Dome, 8)] {
        let roof = perspective::Roof { shape, frame, radial: None, eaves: 5., rise: 20., m_per_px: 1. };
        let creases = roof.creases();
        let mut count = 0;
        creases.split(&ring, &mut |_| count += 1);
        assert_eq!(count, 4 * strips, "{shape:?}");
        // The face and the strip at a point, from its distance to the center along the two axes.
        let part = |[x, y]: [f64; 2]| {
            let d = [x - frame.center[0], y - frame.center[1]];
            let [a, b] = [(frame.u, frame.half_u), (frame.v, frame.half_v)]
                .map(|(axis, half)| (d[0] * axis[0] + d[1] * axis[1]) / half);
            let along = a.abs() > b.abs();
            let t = if along { a } else { b };
            let strip = (t.abs().min(1.).asin() / std::f64::consts::FRAC_PI_2 * strips as f64) as usize;
            (along, t > 0., strip.min(strips - 1))
        };
        for i in 0..360 {
            let (sin, cos) = (f64::from(i) * 0.5_f64).to_radians().sin_cos();
            let off = f64::from(i * 7 % 50 - 25) * 0.7;
            let [a, b] = [-60., 60.].map(|t| [47. + t * cos - off * sin, 49. + t * sin + off * cos]);
            let at = |t: f64| part(crate::render::roof::mix(a, b, t));
            let mut cuts = creases.cuts(a, b);
            cuts.sort_by(f64::total_cmp);
            for &t in &cuts {
                assert_ne!(at(t - 1e-7), at(t + 1e-7), "{shape:?}: no bend at {t} of wall {i}");
            }
            for &[start, end] in [0.].into_iter().chain(cuts).chain([1.]).collect::<Vec<_>>().array_windows() {
                if end - start > 1e-6 {
                    assert_eq!(at(start + 3e-7), at(end - 3e-7), "{shape:?}: a missing bend of wall {i}");
                }
            }
        }
    }
}

#[test]
fn tiles_of_one_color_match_those_that_store_normals() {
    let shapes = ["gabled", "hipped", "mansard", "dome", "flat", "gambrel"];
    let mut houses: Vec<_> = (0..36)
        .map(|i| {
            let [x, y] = [i % 6, i / 6].map(|v| f64::from(v) * 0.0008 + 0.0003);
            let size = 0.0005 + f64::from(i % 5) * 0.0001;
            let props = json!({"h": 10 + i * 7 % 40, "c": "#c86d51", "shape": shapes[i as usize % 6]});
            rect_feature(x, y, x + size, y + size * 0.7, props)
        })
        .collect();
    let draw = |houses: &[serde_json::Value], opacity: f64, ao: f64| {
        let mut style = blocks(
            houses.to_vec(),
            json!({"fill-extrusion-opacity": opacity, "fill-extrusion-ambient-occlusion-ground-intensity": ao,
                "fill-extrusion-ambient-occlusion-ground-radius": 4}),
        );
        style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": ["get", "shape"]});
        render_geojson(style, View::tile(16, 32768, 32767, 512))
    };
    houses[1]["properties"]["h"] = json!(60);
    let plain = [(1., 0.), (0.7, 0.), (1., 0.6)].map(|(opacity, ao)| draw(&houses, opacity, ao));
    let colors: std::collections::HashSet<_> = plain[0].as_chunks::<4>().0.iter().collect();
    assert!(colors.len() > 30, "{}", colors.len());
    // Hidden in a taller house. A second color makes the tile keep the normals.
    houses.insert(0, rect_feature(0.0013, 0.0004, 0.0014, 0.0005, json!({"h": 2, "c": "#00f", "shape": "flat"})));
    let mixed = [(1., 0.), (0.7, 0.), (1., 0.6)].map(|(opacity, ao)| draw(&houses, opacity, ao));
    assert!(plain == mixed);
}

#[test]
fn a_shadow_climbs_a_sunlit_wall_and_leaves_its_top_lit() {
    let paint = json!({"fill-extrusion-vertical-gradient": false});
    let house = rect_feature(0.0003, 0.0003, 0.0007, 0.0007, json!({"h": 60, "c": "#ccc"}));
    let front =
        |h: f64, base: f64| rect_feature(0.0001, -0.0001, 0.0005, 0.0001, json!({"h": h, "base": base, "c": "#ccc"}));
    let draw = |features: Vec<serde_json::Value>, paint: &serde_json::Value| {
        let mut style = blocks(features, paint.clone());
        style["light"] = json!({"anchor": "map", "position": [1.15, 180, 45], "intensity": 0.6,
            "shadow-intensity": 1.0});
        render_geojson(style, View { zoom: 17.0, ..camera_view([0.0, -0.0003], 0.0) })
    };
    let column = |px: &[u8]| (0..256).map(|y| px[(y * 256 + 218) * 4]).collect::<Vec<_>>();
    let alone = column(&draw(vec![house.clone()], &paint));
    let shaded = column(&draw(vec![house.clone(), front(40.0, 0.0)], &paint));
    // The wall faces south, so it has one shade between the roof and the ground.
    let foot = alone.iter().rposition(|&v| v != 255).unwrap();
    let wall: Vec<_> = (0..=foot).rev().take_while(|&y| alone[y] == alone[foot]).collect();
    let dark = wall.iter().take_while(|&&y| shaded[y] < alone[y]).count();
    assert!(wall[dark + 1..].iter().all(|&y| shaded[y] == alone[y]), "one edge");
    // The gap is 22 m, so the light over the 40 m block meets the wall 18 m above the ground. The foot is
    // 112 pixels from the center, and the wall leans out by 8% up to there.
    assert!((8..=10).contains(&dark), "{dark} of {}", wall.len());
    let occlusion = json!({"fill-extrusion-vertical-gradient": false,
        "fill-extrusion-ambient-occlusion-wall-intensity": 1.0,
        "fill-extrusion-ambient-occlusion-wall-radius": 20.0});
    let foot = column(&draw(vec![house], &occlusion));
    assert!(foot.iter().zip(&alone).all(|(a, b)| a <= b));
    assert!(foot.iter().zip(&alone).any(|(a, b)| a < b), "the foot of the wall is darker");
}

#[test]
fn a_partial_redraw_of_perspective_buildings_matches_a_new_renderer() {
    let mut style = town(0.0);
    style["layers"][1]["layout"]["fill-extrusion-rounded-corner-distance"] = json!(4);
    style["layers"][1]["paint"]["fill-extrusion-ambient-occlusion-wall-intensity"] = json!(0.6);
    let marker = |x: f64| rect_feature(x, 0.0021, x + 0.0004, 0.0025, json!({}));
    let with = |x: f64| {
        let mut style = style.clone();
        let mut f = marker(x);
        f["id"] = json!(1);
        style["sources"]["m"] = json!({"type": "geojson", "data": {"type": "FeatureCollection", "features": [f]}});
        style["layers"]
            .as_array_mut()
            .unwrap()
            .insert(1, json!({"id": "m", "type": "fill", "source": "m", "paint": {"fill-color": "#f00"}}));
        style
    };
    let view = View { zoom: 15.6, ..camera_view([0.0, 0.0], 20.0) };
    let mut r = Renderer::new(&with(0.0021).to_string(), view).unwrap();
    for x in [0.0021, 0.0019, 0.0012] {
        let mut f = marker(x);
        f["id"] = json!(1);
        r.update_geojson("m", &[f], &[]).unwrap();
        assert!(r.needs().is_empty());
        assert_eq!(r.render().unwrap(), render_geojson(with(x), view), "{x}");
    }
}

/// Buildings of many heights with bridges between them, which cast long shadows.
fn bridges(changed: Option<usize>) -> serde_json::Value {
    let features = (0..120usize)
        .map(|i| {
            let (x, y) = ((i % 12) as f64 * 0.0006 - 0.0036, (i / 12) as f64 * 0.0007 - 0.0035);
            let h = 8. + (i * 37 % 60) as f64 + if changed == Some(i) { 45. } else { 0. };
            let base = if i % 5 == 2 { h * 0.6 } else { 0. };
            let mut f = rect_feature(x, y, x + 0.0004, y + 0.0003, json!({"h": h, "base": base, "c": "#cba"}));
            f["id"] = json!(i + 1);
            f
        })
        .collect();
    let mut style = blocks(
        features,
        json!({"fill-extrusion-ambient-occlusion-ground-intensity": 0.7,
            "fill-extrusion-ambient-occlusion-ground-radius": 9}),
    );
    style["layers"][1]["layout"] = json!({"fill-extrusion-roof-shape": "gabled"});
    style["light"] = json!({"anchor": "map", "position": [1.15, 220, 62], "shadow-intensity": 0.8});
    style
}

#[test]
fn kept_shadows_match_new_ones_wherever_the_view_was_before() {
    let base = camera_view([0.0, 0.0], 0.0);
    let mut r = Renderer::new(&bridges(None).to_string(), base).unwrap();
    let mut changed = None;
    let steps = [(0.0, 0.0, 16.5, 0.0), (0.0004, 0.0, 16.5, 0.0), (0.0008, 0.0003, 16.5, 0.0)]
        .into_iter()
        .chain([(0.0008, 0.0021, 16.5, 0.0), (0.0008, 0.0021, 16.6, 0.0), (0.0001, 0.0012, 17.2, 0.0)])
        .chain([(0.0001, 0.0012, 17.2, 33.0), (-0.0022, -0.0012, 15.7, 33.0), (0.0, 0.0, 16.5, 0.0)]);
    for (i, (x, y, zoom, bearing)) in steps.enumerate() {
        let view = View { center: [x, y], zoom, bearing, ..base };
        r.set_view(view);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == render_geojson(bridges(changed), view), "view {i}");
        let next = 47 + i;
        let mut features = vec![bridges(Some(next))["sources"]["b"]["data"]["features"][next].clone()];
        if let Some(last) = changed {
            features.push(bridges(None)["sources"]["b"]["data"]["features"][last].clone());
        }
        r.update_geojson("b", &features, &[]).unwrap();
        changed = Some(next);
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == render_geojson(bridges(changed), view), "edit {i}");
    }
}

#[test]
fn an_edit_and_a_small_move_leave_other_strips_alone() {
    let view = View { width: 700, height: 500, ..camera_view([0.0, 0.0], 0.0) };
    let mut r = Renderer::new(&bridges(None).to_string(), view).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap();
    let (first, _) = r.shadow_strips.borrow().shared(&Default::default());
    assert!(first > 6, "{first}");
    let before = r.shadow_strips.take();
    *r.shadow_strips.borrow_mut() = before.clone();
    let feature = bridges(Some(66))["sources"]["b"]["data"]["features"][66].clone();
    r.update_geojson("b", &[feature], &[]).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap();
    let (all, shared) = r.shadow_strips.borrow().shared(&before);
    assert!(shared < all && shared * 2 >= all, "{shared} of {all} after an edit");
    // The strips that were rebuilt have room, and the others are rebuilt once.
    r.set_view(View { center: [0.00001, 0.0], ..view });
    assert!(r.needs().is_empty());
    r.render().unwrap();
    let before = r.shadow_strips.borrow().clone();
    r.set_view(View { center: [0.00004, 0.00002], zoom: 16.52, ..view });
    assert!(r.needs().is_empty());
    r.render().unwrap();
    let (all, shared) = r.shadow_strips.borrow().shared(&before);
    assert!(shared + 1 >= all, "{shared} of {all} after a move");
    r.set_keep_buckets(false);
    r.render().unwrap();
    assert_eq!(r.shadow_strips.borrow().shared(&before), (0, 0));
}

#[test]
fn a_square_roof_keeps_its_direction_in_every_view() {
    let ring = [[0., 0.], [20., 0.], [20., 20.], [0., 20.]];
    for deg in 0..360 {
        let (s, c) = (f64::from(deg) + 0.3).to_radians().sin_cos();
        let turned = ring.map(|[x, y]| [x * c - y * s + 1234.5, x * s + y * c + 987.6]);
        let v = RoofFrame::compute(&turned, None).v;
        assert!(v[0] * c + v[1] * s < -0.999, "{deg}: {v:?}");
    }
}

fn projected(method: &str, params: &[(&str, f64)], [x, y]: [f64; 2], units: f64, bearing: f64) -> ProjectedView {
    let half = units * 128.;
    ProjectedView {
        projjson: test_crs::projected(method, test_crs::WGS84, params),
        bbox: [x - half, y - half, x + half, y + half],
        bearing,
        width: 256,
        height: 256,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    }
}

fn render_projected(style: &serde_json::Value, view: &ProjectedView) -> Vec<u8> {
    let mut r = Renderer::new(&style.to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
    r.set_projected_view(view).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap()
}

/// How many of 1000 pixels differ by more than `by`.
fn differing(a: &[u8], b: &[u8], by: u8) -> usize {
    let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > by)).count() * 1000 / a.len()
}

#[test]
fn buildings_of_a_transverse_mercator_far_from_its_meridian_only_turn() {
    // The projection keeps angles, and turns north by more than 8 degrees here.
    let (lng, lat) = (10., 60.);
    let house = |x: f64, y: f64, h: f64, deg: f64| {
        let f = rect_feature(lng + x, lat + y, lng + x + 0.0008, lat + y + 0.0003, json!({"h": h, "c": "#cba"}));
        let mut f = f;
        f["properties"]["d"] = json!(deg);
        f
    };
    let mut style = blocks(
        vec![house(-0.0014, 0.0002, 30., 0.), house(0.0004, 0.0001, 12., 90.), house(-0.0004, -0.0006, 20., 40.)],
        json!({"fill-extrusion-ambient-occlusion-ground-intensity": 0.7,
            "fill-extrusion-ambient-occlusion-ground-radius": 9}),
    );
    style["layers"][1]["layout"] =
        json!({"fill-extrusion-roof-shape": "gabled", "fill-extrusion-roof-direction": ["get", "d"]});
    style["light"] = json!({"anchor": "viewport", "position": [1.15, 220, 50], "shadow-intensity": 0.8});
    let params = [("Scale factor at natural origin", 1.)];
    let crs =
        crate::projection::Projection::parse(&test_crs::projected("Transverse Mercator", test_crs::WGS84, &params));
    let crs = crs.unwrap();
    let ([x, y], north) = (crs.forward(lng, lat), crs.forward(lng, lat + 0.001));
    let turn = (north[0] - x).atan2(north[1] - y).to_degrees();
    assert!(turn.abs() > 8., "{turn}");
    // The scale of Web Mercator there, against that of the ellipsoid.
    let apart = (north[0] - x).hypot(north[1] - y) / 0.001;
    let mercator_apart = |v: f64| (crate::tile::mercator_y(v) - crate::tile::mercator_y(v + 0.001)) / 0.001;
    let units = apart / mercator_apart(lat) / (512. * 16.5f64.exp2());
    let picture = render_projected(&style, &projected("Transverse Mercator", &params, [x, y], units, turn));
    let mercator = render_geojson(style, View { ..camera_view([lng, lat], 0.0) });
    let share = differing(&picture, &mercator, 12);
    assert!(share <= 15, "{share} of 1000 pixels");
}

#[test]
fn projected_tiles_join() {
    let params = [("Longitude of natural origin", -2.), ("Scale factor at natural origin", 0.9996)];
    let style = bridges(None);
    let tile = |x: f64, width: u32| {
        let view = projected("Transverse Mercator", &params, [x, 0.], 0.85, 0.);
        let half = 0.85 * f64::from(width) / 2.;
        let bbox = [x - half, view.bbox[1], x + half, view.bbox[3]];
        render_projected(&style, &ProjectedView { bbox, width, tiled: true, ..view })
    };
    let (left, right) = (tile(222_600. - 0.85 * 128., 256), tile(222_600. + 0.85 * 128., 256));
    let joined: Vec<u8> = left.chunks(1024).zip(right.chunks(1024)).flat_map(|(a, b)| [a, b].concat()).collect();
    let whole = tile(222_600., 512);
    assert!(differing(&whole, &vec![255; whole.len()], 8) > 300);
    // The shadows of each tile start at its own pixels, which moves their edges by a part of a pixel.
    let share = differing(&joined, &whole, 40);
    assert_eq!(share, 0);
}

#[test]
fn kept_shadows_of_projected_views_match_new_ones() {
    let params = [("Longitude of natural origin", -2.), ("Scale factor at natural origin", 0.9996)];
    let style = bridges(None);
    let mut r = Renderer::new(&style.to_string(), camera_view([0.0, 0.0], 0.0)).unwrap();
    let mut reused = 0;
    for (dx, dy, units, bearing) in [
        (0., 0., 0.85, 0.),
        (30., 0., 0.85, 0.),
        (30., 12., 0.85, 21.),
        (30., 12., 0.7, 21.),
        (-160., 90., 1.5, 0.),
        (0., 0., 0.85, 0.),
    ] {
        let view = projected("Transverse Mercator", &params, [222_600. + dx, dy], units, bearing);
        let before = r.shadow_strips.borrow().clone();
        r.set_projected_view(&view).unwrap();
        assert!(r.needs().is_empty());
        assert!(r.render().unwrap() == render_projected(&style, &view), "{dx} {dy} {units} {bearing}");
        reused += r.shadow_strips.borrow().shared(&before).1;
    }
    assert!(reused > 0);
}

#[test]
fn heatmap_margin_and_horizontal_jump_do_not_grow_shadow_strips_unboundedly() {
    let mut style = bridges(None);
    style["sources"]["pts"] = json!({
        "type": "geojson",
        "data": {"type": "FeatureCollection", "features": []}
    });
    style["layers"].as_array_mut().unwrap().push(json!({
        "id": "heat",
        "type": "heatmap",
        "source": "pts"
    }));
    let base = View { margin: 16, ..camera_view([0.0, 0.0], 0.0) };
    let mut r = Renderer::new(&style.to_string(), base).unwrap();
    assert!(r.needs().is_empty());
    r.render().unwrap();
    let initial_slots = r.shadow_strips.borrow().slot_count();
    assert!(initial_slots > 0);

    // Jump horizontally at the same zoom/latitude with a building at the destination:
    // a full frame with margin must not be misclassified as a partial dirty-rect repaint.
    let mut style2 = style.clone();
    style2["sources"]["b"]["data"]["features"].as_array_mut().unwrap().push(rect_feature(
        2.0,
        0.0,
        2.0005,
        0.0005,
        json!({"h": 25.0, "c": "#cba"}),
    ));
    let mut r2 = Renderer::new(&style2.to_string(), base).unwrap();
    r2.render().unwrap();
    r2.set_view(View { center: [2.00025, 0.00025], ..base });
    r2.render().unwrap();
    let after_jump_slots = r2.shadow_strips.borrow().slot_count();
    assert!(after_jump_slots <= initial_slots * 2 + 4, "slots grew to {after_jump_slots} (was {initial_slots})");
}

#[test]
fn shadow_strips_are_cleared_on_empty_view_layer_removal_and_style_switch() {
    let view = camera_view([0.0, 0.0], 0.0);
    let style = bridges(None);
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.render().unwrap();
    assert!(r.shadow_strips.borrow().slot_count() > 0);

    // Panning to an empty ocean drops the layer's cached strips.
    r.set_view(View { center: [10.0, 10.0], ..view });
    r.render().unwrap();
    assert_eq!(r.shadow_strips.borrow().slot_count(), 0);

    // Repopulate, then remove the extrusion layer via style edit.
    r.set_view(view);
    r.render().unwrap();
    assert!(r.shadow_strips.borrow().slot_count() > 0);
    let ext_id = style["layers"][1]["id"].as_str().unwrap();
    r.apply_layer_edits([crate::LayerEdit::remove_layer(ext_id)]).unwrap();
    assert_eq!(r.shadow_strips.borrow().slot_count(), 0);

    // Repopulate, then replace style with one that has no extrusion layers.
    r.set_style(&style.to_string()).unwrap();
    r.render().unwrap();
    assert!(r.shadow_strips.borrow().slot_count() > 0);
    let plain = r#"{"version":8,"sources":{},"layers":[{"id":"bg","type":"background"}]}"#;
    r.set_style(plain).unwrap();
    assert_eq!(r.shadow_strips.borrow().slot_count(), 0);
}

#[test]
fn ao_emitter_and_ray_bounds_do_not_overflow_on_huge_coordinates() {
    let ao_win = super::RoofWindow { x0: 4, y0: 6, x1: 20, y1: 18 };
    let mut emitter = super::AoEmitter::Indexed {
        buf: vec![0; 16 * 12],
        palette: vec![0.25, 0.75],
        weak_rows: vec![(usize::MAX, 0); 12],
    };
    let code = emitter.code_for(0.25, [-1e15, -1e15, 1e15, 1e15], (0.0, 0.0), ao_win);
    assert_eq!(code, 1);
    let super::AoEmitter::Indexed { weak_rows, .. } = &emitter else { panic!("expected indexed emitter") };
    assert!(weak_rows.iter().all(|&(lo, hi)| lo == 0 && hi == 16));

    // Near-zero slope must not overflow 32-bit isize bounds.
    assert_eq!(super::shadow::ray_step_bounds(0, 1e-8, 256, 1000), (0, 256));
    assert_eq!(super::shadow::ray_step_bounds(0, -1e-8, 256, 1000), (0, 256));
}

#[test]
fn a_tall_building_shows_from_a_tile_whose_ground_does_not() {
    // At zoom 17 a tile is 512 pixels wide. Its edge is 200 pixels below the center, beyond the ground in view.
    let lat = |px: f64| crate::tile::mercator_lat(0.5 + px / (512. * 2f64.powi(17)));
    let view = View { zoom: 17., ..camera_view([0.0005, lat(-200.)], 0.) };
    let building = |h: f64| rect_feature(0.0003, lat(60.), 0.0007, lat(30.), json!({"h": h, "c": "#f00"}));
    let red = |h: f64| {
        let pixels = tilted(&blocks(vec![building(h)], json!({})), view, 60.);
        pixels.as_chunks::<4>().0.iter().filter(|p| p[0] > 100 && p[1] < 50).count()
    };
    assert_eq!(red(10.), 0);
    assert!(red(80.) > 300, "{}", red(80.));
}

thread_local! {
    /// Replaces the number of rows that are drawn at a time.
    pub(super) static BAND_ROWS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

proptest::proptest! {
    #![proptest_config(crate::proptests::cases(48))]

    #[test]
    fn bands_of_rows_match_the_whole_picture(
        rows in proptest::prelude::prop_oneof![1usize..8, 8usize..123],
        x in -0.004f64..0.004,
        y in -0.004f64..0.004,
        zoom in 14.5f64..17.5,
        bearing in proptest::sample::select(vec![0., 31., 200.]),
        pitch in proptest::sample::select(vec![0., 0., 40., 60., 75.]),
        opacity in proptest::sample::select(vec![json!(1), json!(0.6), json!(["case", [">", ["get", "h"], 50], 0.5, 1])]),
        shadow in proptest::sample::select(vec![0., 0.5]),
        flat in proptest::bool::ANY,
        // Two layers of buildings hide each other.
        two in proptest::bool::ANY,
        // An opaque fill above the buildings covers part of them.
        covered in proptest::bool::ANY,
        margin in proptest::sample::select(vec![0u32, 16]),
        queries in proptest::bool::ANY,
        patterned in proptest::bool::ANY,
    ) {
        let mut style = town(0.);
        // Steep views show fog behind the buildings.
        style["sky"] = json!({"fog-color": "#0f0", "fog-ground-blend": 0});
        style["light"]["shadow-intensity"] = json!(shadow);
        style["layers"][1]["paint"]["fill-extrusion-opacity"] = opacity;
        if flat {
            style["layers"][1]["layout"] = json!({});
        }
        if patterned {
            style["layers"][1]["paint"]["fill-extrusion-pattern"] = json!("brick");
            // See `a_tower_keeps_the_pattern_of_a_low_building_in_every_band`.
            let features = style["sources"]["b"]["data"]["features"].as_array_mut().unwrap();
            for north in [-0.003, -0.001, 0.001, 0.003] {
                let part = |depth: f64, h: f64| {
                    rect_feature(-0.00003, north - depth, 0.00003, north, json!({"h": h, "c": "#fff"}))
                };
                features.extend([part(0.00007, 5.), part(0.0002, 200.)]);
            }
        }
        let layers = style["layers"].as_array_mut().unwrap();
        if two {
            let mut other = layers[1].clone();
            other["id"] = json!("c");
            other["paint"]["fill-extrusion-color"] = json!("#08f");
            other["paint"]["fill-extrusion-translate"] = json!([20, 9]);
            layers.push(other);
        }
        if covered {
            layers.push(json!({"id": "f", "type": "fill", "source": "b", "filter": ["==", ["get", "shape"], "dome"],
                "paint": {"fill-color": "#222"}}));
        }
        let view = View { zoom, margin, width: 171, height: 123, ..camera_view([x, y], bearing) };
        let draw = |rows: usize| {
            BAND_ROWS.set(Some(rows));
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            assert!(r.set_pitch(pitch));
            // 5 pixels do not repeat evenly within a tile, and one of them is clear.
            let brick = [[200, 30, 30, 255], [90, 0, 60, 255], [0; 4], [240, 200, 0, 255], [20, 20, 90, 128]];
            r.add_image_rgba("brick", brick.as_flattened(), [5, 1], "{}").unwrap();
            if queries {
                r.enable_feature_queries();
            }
            assert!(r.needs().is_empty());
            let pixels = r.render().unwrap();
            BAND_ROWS.set(None);
            let hits: Vec<String> = if queries {
                let mut index = r.take_feature_index().unwrap();
                r.settle_hits();
                index.complete();
                let at = |i: usize| [(i % 12 * 15) as f64 + 0.5, (i / 12 * 13) as f64 + 0.5];
                (0..108).map(at).map(|[u, v]| index.query_json(&json!({"bounds": [u, v, u, v]}).to_string()).unwrap())
                    .collect()
            } else {
                Vec::new()
            };
            (pixels, hits)
        };
        let (banded, whole) = (draw(rows), draw(usize::MAX));
        proptest::prop_assert!(banded.0 == whole.0, "pixels");
        proptest::prop_assert_eq!(banded.1, whole.1);
    }
}

proptest::proptest! {
    #![proptest_config(crate::proptests::cases(96))]

    /// A renderer that keeps nothing leaves out the footprints that its picture does not need.
    #[test]
    fn one_shot_pictures_match_those_from_whole_tiles(
        x in -0.006f64..0.006,
        y in -0.006f64..0.006,
        zoom in 14.2f64..18.5,
        bearing in proptest::sample::select(vec![0., 0., 31., 200.]),
        pitch in proptest::sample::select(vec![0., 0., 0., 45.]),
        tiled in proptest::bool::ANY,
        opacity in proptest::sample::select(vec![json!(1), json!(0.6), json!(["case", [">", ["get", "h"], 50], 0.5, 1])]),
        // Without shadows and ground occlusion, buildings out of view cannot matter.
        plain in proptest::bool::weighted(0.7),
        flat in proptest::bool::ANY,
        rounded in proptest::bool::weighted(0.2),
        translate in proptest::array::uniform2(-90.0f64..90.),
        // Shares the bucket of the first layer, but is moved elsewhere.
        two in proptest::bool::ANY,
    ) {
        let mut style = town(40.);
        if plain {
            style["light"]["shadow-intensity"] = json!(0);
            style["layers"][1]["paint"]["fill-extrusion-ambient-occlusion-ground-intensity"] = json!(0);
        }
        if flat {
            style["layers"][1]["layout"] = json!({});
        }
        if rounded {
            style["layers"][1]["layout"]["fill-extrusion-rounded-corner-distance"] = json!(4);
        }
        style["layers"][1]["paint"]["fill-extrusion-opacity"] = opacity;
        style["layers"][1]["paint"]["fill-extrusion-translate"] = json!(translate);
        if two {
            let layers = style["layers"].as_array_mut().unwrap();
            let mut other = layers[1].clone();
            other["id"] = json!("c");
            other["paint"]["fill-extrusion-color"] = json!("#08f");
            other["paint"]["fill-extrusion-translate"] = json!([-translate[1], translate[0]]);
            layers.push(other);
        }
        let view = if tiled {
            let n = 2f64.powi(zoom as i32);
            let at = |v: f64| ((0.5 + v / 360.) * n) as u32;
            View::tile(zoom as u8, at(x), at(y), 256)
        } else {
            View { zoom, width: 171, height: 123, ..camera_view([x, y], bearing) }
        };
        let draw = |keep: bool| {
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            r.set_keep_buckets(keep);
            assert!(tiled || r.set_pitch(pitch));
            assert!(r.needs().is_empty());
            r.render().unwrap()
        };
        proptest::prop_assert!(draw(false) == draw(true));
    }
}

proptest::proptest! {
    #![proptest_config(crate::proptests::cases(96))]

    /// Shadows and occlusion do not show where the bands of a picture meet.
    #[test]
    fn shadows_in_bands_match_the_whole_picture(
        rows in proptest::prelude::prop_oneof![1usize..8, 8usize..123],
        x in -0.006f64..0.006,
        y in -0.006f64..0.006,
        zoom in 14.2f64..18.5,
        bearing in proptest::sample::select(vec![0., 0., 31., 200.]),
        pitch in proptest::sample::select(vec![0., 0., 40., 60., 75.]),
        tiled in proptest::bool::ANY,
        keep in proptest::bool::ANY,
        opacity in proptest::sample::select(vec![json!(1), json!(0.6), json!(["case", [">", ["get", "h"], 50], 0.5, 1])]),
        shadow in proptest::sample::select(vec![0., 0.5, 1.]),
        sun in (0f64..360., 5f64..85.),
        occlusion in proptest::sample::select(vec![0., 0.4]),
        // Shadows below raised structures depend on those farther up the light.
        base in proptest::sample::select(vec![json!(0), json!(0), json!(12), json!(["case", [">", ["get", "h"], 50], 20, 0])]),
        flat in proptest::bool::ANY,
        two in proptest::bool::ANY,
        margin in proptest::sample::select(vec![0u32, 16]),
    ) {
        let mut style = town(40.);
        // Steep views show fog behind the buildings.
        style["sky"] = json!({"fog-color": "#0f0", "fog-ground-blend": 0});
        style["light"]["shadow-intensity"] = json!(shadow);
        style["light"]["position"] = json!([1.15, sun.0, sun.1]);
        if flat {
            style["layers"][1]["layout"] = json!({});
        }
        let paint = &mut style["layers"][1]["paint"];
        paint["fill-extrusion-ambient-occlusion-ground-intensity"] = json!(occlusion);
        paint["fill-extrusion-opacity"] = opacity;
        paint["fill-extrusion-base"] = base;
        if two {
            let layers = style["layers"].as_array_mut().unwrap();
            let mut other = layers[1].clone();
            other["id"] = json!("c");
            other["paint"]["fill-extrusion-color"] = json!("#08f");
            other["paint"]["fill-extrusion-translate"] = json!([20, -35]);
            layers.push(other);
        }
        let view = if tiled {
            let n = 2f64.powi(zoom as i32);
            let at = |v: f64| ((0.5 + v / 360.) * n) as u32;
            View::tile(zoom as u8, at(x), at(y), 256)
        } else {
            View { zoom, margin, width: 171, height: 123, ..camera_view([x, y], bearing) }
        };
        let fresh = || {
            let mut r = Renderer::new(&style.to_string(), view).unwrap();
            r.set_keep_buckets(keep);
            assert!(tiled || r.set_pitch(pitch));
            assert!(r.needs().is_empty());
            r
        };
        let all = fresh().render().unwrap();
        let mut bands = Vec::new();
        let drawn = fresh().render_bands(0, rows, &mut |px| {
            bands.extend_from_slice(px.as_flattened());
            true
        });
        proptest::prop_assert_eq!(drawn.unwrap(), !tiled);
        if tiled {
            return Ok(());
        }
        let off: Vec<_> = bands.iter().zip(&all).enumerate().filter(|(_, (a, b))| a != b).collect();
        let most = off.iter().map(|(_, (a, b))| a.abs_diff(**b)).max().unwrap_or(0);
        proptest::prop_assert!(off.is_empty(), "in bands {} of {} by {}", off.len(), all.len(), most);
    }
}

#[test]
fn a_tower_keeps_the_pattern_of_a_low_building_in_every_band() {
    // They share a wall across the edge of a tile, whose pattern follows the outline of the low one, which comes
    // first. With south up, the first bands only show the tower.
    let part = |south: f64, h: f64| rect_feature(-0.00005, south, 0.00005, -0.0002, json!({"h": h}));
    let features = vec![part(-0.00027, 5.), part(-0.0004, 150.)];
    let style = blocks(features, json!({"fill-extrusion-pattern": "brick"}));
    for pitch in [0., 40.] {
        let draw = |rows: usize| {
            BAND_ROWS.set(Some(rows));
            let mut r = Renderer::new(&style.to_string(), camera_view([0., 0.], 180.)).unwrap();
            assert!(r.set_pitch(pitch));
            let brick = [[200, 30, 30, 255], [90, 0, 60, 255], [0; 4], [240, 200, 0, 255], [20, 20, 90, 255]];
            r.add_image_rgba("brick", brick.as_flattened(), [5, 1], "{}").unwrap();
            let pixels = r.render().unwrap();
            BAND_ROWS.set(None);
            pixels
        };
        let whole = draw(usize::MAX);
        for rows in [1, 7, 40] {
            let banded = draw(rows);
            assert!(banded == whole, "{pitch} {rows} {}", banded.iter().zip(&whole).filter(|(a, b)| a != b).count());
        }
    }
}
