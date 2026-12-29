//! Property-based tests (`proptest`) covering geometry/subdivision safety, MVT/PBF encoding and
//! overzoom slicing, projection/Globe invariants, rasterizer equivalence, and stateful renderer
//! cache reuse. Submodules cover renderers whose data or resources change.

mod delivery;
mod reuse;
mod updates;

use crate::expression::{Object, Properties, Value};
use crate::geojson::{GeoJsonIndex, Options as GeoJsonOptions};
use crate::mvt::{self, Feature, FeatureId, GeomType, Geometry, Layer};
use crate::projection::test_crs;
use crate::render::raster;
use crate::reproject::Warp;
use crate::supercluster::{ClusterIndex, Options as ClusterOptions, Point as ClusterPoint};
use crate::symbol::anchors::{self, PathInterpolator};
use crate::tile::{TileId, Transform};
use crate::{Projection, Renderer, View};
use proptest::prelude::*;
use serde_json::json;
use std::borrow::Cow;
use std::sync::Arc;

/// `PROPTEST_CASES` scales every suite relative to the default of 256, keeping slow suites smaller.
pub(crate) fn cases(default: u32) -> ProptestConfig {
    let scale = std::env::var("PROPTEST_CASES").ok().and_then(|n| n.parse::<u32>().ok()).unwrap_or(256);
    ProptestConfig { cases: (default * scale).div_ceil(256), ..Default::default() }
}

fn finite_coord() -> impl Strategy<Value = f64> {
    -16384.0f64..16384.0
}

fn edge_coord() -> impl Strategy<Value = f64> {
    prop_oneof![
        8 => -65536.0f64..65536.0,
        1 => prop::num::f64::ANY,
    ]
}

proptest! {
    #![proptest_config(cases(128))]

    #[test]
    fn grid_crossings_ordered_finite_and_bounded(
        a in [edge_coord(), edge_coord()],
        b in [edge_coord(), edge_coord()],
        cell in prop_oneof![
            8 => prop::sample::select(vec![16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0]),
            1 => prop::sample::select(vec![0.0, -16.0, f64::NAN, f64::INFINITY, 1e-9, 1e12]),
        ],
        unit in prop_oneof![
            8 => prop::sample::select(vec![0.25, 0.5, 1.0, 2.0]),
            1 => prop::sample::select(vec![0.0, -1.0, f64::NAN, f64::INFINITY]),
        ],
    ) {
        let mut pts = Vec::new();
        crate::render::grid_crossings(a, b, cell, unit, |p| pts.push(p));
        // Must respect the hard vertex cap and emit only finite coordinates.
        prop_assert!(pts.len() <= 8193);
        for p in &pts {
            prop_assert!(p[0].is_finite() && p[1].is_finite(), "non-finite crossing {p:?}");
        }
        // For well-behaved finite inputs, crossings lie on a grid line and advance monotonically along a->b.
        if a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()
            && cell >= 16.0 && cell.is_finite() && unit > 0.0 && unit <= 2.0
            && a[0].abs() <= 32768.0 && a[1].abs() <= 32768.0
            && b[0].abs() <= 32768.0 && b[1].abs() <= 32768.0
        {
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len_sq = dx * dx + dy * dy;
            let mut prev_proj = -1e-6f64;
            for p in &pts {
                let on_x = (p[0] / cell - (p[0] / cell).round()).abs() < 1e-9;
                let on_y = (p[1] / cell - (p[1] / cell).round()).abs() < 1e-9;
                prop_assert!(on_x || on_y, "crossing {p:?} not on grid cell {cell}");
                if len_sq > 0.0 {
                    let proj = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len_sq;
                    // Rounding the off-grid coordinate by <= unit/2 can nudge projection slightly.
                    let slack = (unit * (dx.abs() + dy.abs())) / len_sq + 1e-6;
                    prop_assert!(proj >= prev_proj - slack && proj <= 1.0 + slack,
                        "non-monotonic crossing proj={proj} prev={prev_proj} slack={slack}");
                    prev_proj = proj.max(prev_proj);
                }
            }
        }
    }

    #[test]
    fn densify_preserves_endpoints_and_bounds_segment_length(
        line in prop::collection::vec([finite_coord(), finite_coord()], 2..12),
        max in 64.0f64..2048.0,
        tol in 0.5f64..16.0,
    ) {
        let project = |p: [f64; 2]| [p[0] * 0.05 + 1e-6 * p[1] * p[1], p[1] * 0.05 - 1e-6 * p[0] * p[0]];
        let out = crate::render::densify(&line, max, tol, project);
        prop_assert!(out.len() >= line.len());
        prop_assert_eq!(out[0], line[0]);
        prop_assert_eq!(*out.last().unwrap(), *line.last().unwrap());
        for p in &out {
            prop_assert!(p[0].is_finite() && p[1].is_finite());
        }
        for w in out.windows(2) {
            let d = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
            prop_assert!(d <= max * 1.0001 + 1e-6, "segment length {d} exceeded max {max}");
        }
    }

    #[test]
    fn clip_line_outputs_stay_within_clip_rect(
        line in prop::collection::vec([-500.0f64..500.0, -500.0f64..500.0], 1..16),
        x1 in -300.0f64..100.0,
        y1 in -300.0f64..100.0,
        w in 1.0f64..400.0,
        h in 1.0f64..400.0,
    ) {
        let (x2, y2) = (x1 + w, y1 + h);
        let clipped = anchors::clip_line(&[line], x1, y1, x2, y2);
        for seg in clipped {
            prop_assert!(seg.len() >= 2);
            for p in seg {
                prop_assert!(p[0].is_finite() && p[1].is_finite());
                // `clip_line` rounds cut coordinates to integers, so allow 1.0 px around boundary.
                prop_assert!(p[0] >= x1 - 1.0 && p[0] <= x2 + 1.0, "x={} outside [{x1}, {x2}]", p[0]);
                prop_assert!(p[1] >= y1 - 1.0 && p[1] <= y2 + 1.0, "y={} outside [{y1}, {y2}]", p[1]);
            }
        }
    }

    #[test]
    fn merge_lines_preserves_total_segment_count(
        items in prop::collection::vec(
            (
                prop::sample::select(vec![None, Some(""), Some("a"), Some("b"), Some("c")]),
                prop::collection::vec(
                    prop::collection::vec([(-8i32..8).prop_map(f64::from), (-8i32..8).prop_map(f64::from)], 2..5),
                    0..4,
                ),
            ),
            0..12,
        ),
    ) {
        let count_edges = |geoms: &[Vec<Vec<[f64; 2]>>]| -> usize {
            geoms.iter().flat_map(|g| g.iter()).map(|l| l.len().saturating_sub(1)).sum()
        };
        let labels: Vec<Option<Cow<'static, str>>> = items.iter().map(|(l, _)| l.map(Cow::Borrowed)).collect();
        let mut geoms: Vec<Vec<Vec<[f64; 2]>>> = items.into_iter().map(|(_, g)| g).collect();
        let before = count_edges(&geoms);
        anchors::merge_lines(labels.into_iter().zip(geoms.iter_mut()));
        let after = count_edges(&geoms);
        prop_assert_eq!(before, after);
        for g in &geoms {
            for line in g {
                prop_assert!(line.len() >= 2);
            }
        }
    }

    #[test]
    fn path_interpolator_stays_finite_and_within_bbox(
        pts in prop::collection::vec([-1000.0f64..1000.0, -1000.0f64..1000.0], 1..16),
        padding in 0.0f64..500.0,
        t in -2.0f64..3.0,
    ) {
        let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
        for p in &pts {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_y = min_y.min(p[1]);
            max_y = max_y.max(p[1]);
        }
        let interp = PathInterpolator::new(&pts, padding);
        let p = interp.lerp(t);
        prop_assert!(p[0].is_finite() && p[1].is_finite());
        prop_assert!(p[0] >= min_x - 1e-6 && p[0] <= max_x + 1e-6);
        prop_assert!(p[1] >= min_y - 1e-6 && p[1] <= max_y + 1e-6);
    }

    #[test]
    fn mvt_decode_never_panics_on_arbitrary_bytes(data in prop::collection::vec(any::<u8>(), 0..512)) {
        let _ = mvt::decode(&data, |_| true);
    }

    #[test]
    fn mvt_encode_decode_roundtrip_preserves_features(
        pts in prop::collection::vec([-4096i32..8192, -4096i32..8192], 1..6),
        line in prop::collection::vec([-4096i32..8192, -4096i32..8192], 2..8),
        x0 in 0i32..2000,
        y0 in 0i32..2000,
        w in 10i32..1000,
        h in 10i32..1000,
        id in 0u64..1_000_000,
        sval in "[a-z0-9_]{0,16}",
        nval in -10_000i32..10_000,
        bval in any::<bool>(),
    ) {
        let mut props = Object::default();
        props.insert("s".into(), Value::String(sval.clone().into()));
        props.insert("n".into(), Value::Number(nval as f64));
        props.insert("b".into(), Value::Bool(bval));
        let props = Properties::Object(Arc::new(props));

        // Deduplicate consecutive identical points in `line` because MVT drops zero-length steps.
        let mut clean_line = Vec::with_capacity(line.len());
        for p in line {
            if clean_line.last() != Some(&p) {
                clean_line.push(p);
            }
        }
        let has_line = clean_line.len() >= 2;

        let mut features = vec![
            Feature {
                id: Some(FeatureId::Mvt(id)),
                ty: GeomType::Point,
                properties: props.clone(),
                geometry: Geometry::from_paths(pts.iter().map(|&p| vec![p]).collect()),
            },
            Feature {
                id: Some(FeatureId::Mvt(id + 1)),
                ty: GeomType::Polygon,
                properties: props.clone(),
                geometry: Geometry::from_paths(vec![vec![
                    [x0, y0],
                    [x0 + w, y0],
                    [x0 + w, y0 + h],
                    [x0, y0 + h],
                    [x0, y0],
                ]]),
            },
        ];
        if has_line {
            features.push(Feature {
                id: Some(FeatureId::Mvt(id + 2)),
                ty: GeomType::LineString,
                properties: props,
                geometry: Geometry::from_paths(vec![clean_line.clone()]),
            });
        }
        let expected_count = features.len();
        let layer = Layer { name: "test".into(), extent: 4096, features };
        let encoded = mvt::encode(&[layer]);
        let decoded = mvt::decode(&encoded, |_| true).expect("encoded MVT must decode");
        prop_assert_eq!(decoded.len(), 1);
        let l = &decoded[0];
        prop_assert_eq!((l.name.as_str(), l.extent, l.features.len()), ("test", 4096, expected_count));
        prop_assert_eq!(l.features[0].geometry.to_vec(), pts.iter().map(|&p| vec![p]).collect::<Vec<_>>());
        prop_assert!(matches!(l.features[0].id, Some(FeatureId::Mvt(v)) if v == id));
        prop_assert!(matches!(l.features[0].properties.get("s").map(|v| v.to_value()), Some(Value::String(s)) if *s == sval));
        prop_assert!(matches!(l.features[0].properties.get("n").map(|v| v.to_value()), Some(Value::Number(v)) if v == nval as f64));
        prop_assert!(matches!(l.features[0].properties.get("b").map(|v| v.to_value()), Some(Value::Bool(v)) if v == bval));
        if has_line {
            prop_assert_eq!(l.features[2].geometry.to_vec(), vec![clean_line]);
        }
    }

    #[test]
    fn mvt_overzoom_slice_maps_interior_points_exactly(
        dz in 1u8..=4,
        cx_off in 0u32..16,
        cy_off in 0u32..16,
        local_x in 64i32..4032,
        local_y in 64i32..4032,
        extra_line in prop::collection::vec([-512i32..4608, -512i32..4608], 2..8),
    ) {
        let scale = 1u32 << dz;
        let dx = cx_off % scale;
        let dy = cy_off % scale;
        let parent = TileId { z: 4, x: 5, y: 6 };
        let child = TileId { z: parent.z + dz, x: parent.x * scale + dx, y: parent.y * scale + dy };
        let extent = 4096i32;
        // Pick a parent-tile point strictly inside `child` so its scaled coordinates stay exact.
        let px = ((dx as i32) * extent + local_x) / scale as i32;
        let py = ((dy as i32) * extent + local_y) / scale as i32;
        let expected_x = px * scale as i32 - (dx as i32) * extent;
        let expected_y = py * scale as i32 - (dy as i32) * extent;

        let layer = Layer {
            name: "l".into(),
            extent: extent as u32,
            features: vec![
                Feature {
                    id: Some(FeatureId::Mvt(1)),
                    ty: GeomType::Point,
                    properties: Properties::Object(Arc::new(Object::default())),
                    geometry: Geometry::Point([px, py]),
                },
                Feature {
                    id: Some(FeatureId::Mvt(2)),
                    ty: GeomType::LineString,
                    properties: Properties::Object(Arc::new(Object::default())),
                    geometry: Geometry::from_paths(vec![extra_line]),
                },
            ],
        };
        let sliced = mvt::slice_layer(&layer, parent, child, true);
        let pt_feat = sliced.features.iter().find(|f| f.ty == GeomType::Point).expect("interior point kept");
        let ext_scale = (sliced.extent / extent as u32) as i32;
        prop_assert_eq!(pt_feat.geometry.to_vec(), vec![vec![[expected_x * ext_scale, expected_y * ext_scale]]]);
    }

    #[test]
    fn transform_world_screen_roundtrip(
        lng in -180.0f64..180.0,
        lat in -80.0f64..80.0,
        zoom in 0.0f64..18.0,
        bearing in -180.0f64..180.0,
        width in 64.0f64..1024.0,
        height in 64.0f64..1024.0,
        dpr in prop::sample::select(vec![1.0, 1.5, 2.0, 3.0]),
        sx in 0.0f64..1024.0,
        sy in 0.0f64..1024.0,
    ) {
        let t = Transform::new([lng, lat], zoom, bearing, width, height, dpr);
        let sp = [sx.min(width * dpr), sy.min(height * dpr)];
        let w = t.screen_to_world(sp);
        let back = t.world_to_screen(w);
        prop_assert!((back[0] - sp[0]).abs() < 1e-4 && (back[1] - sp[1]).abs() < 1e-4,
            "roundtrip failed: sp={sp:?} -> w={w:?} -> back={back:?}");
    }

    #[test]
    fn globe_fast_helpers_and_inverse_match_reference(
        center_lng in -180.0f64..180.0,
        center_lat in -75.0f64..75.0,
        zoom in 0.0f64..6.0,
        bearing in -180.0f64..180.0,
        globeness in prop_oneof![3 => Just(1.0), 1 => 0.1f64..0.99],
        mx in -0.2f64..1.2,
        my in 0.05f64..0.95,
    ) {
        let view = View {
            center: [center_lng, center_lat],
            zoom,
            bearing,
            width: 256,
            height: 256,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let (warp, _) = Warp::new_globe(&view, globeness);
        let p = [mx, my];
        let (dr, occ, corr) = warp.globe_perspective_info(p);
        let ref_dr = warp.globe_perspective_scale(p);
        let ref_occ = warp.on_map(p).is_none();
        let ref_corr = warp.globe_pitched_correction(p);
        prop_assert!((dr - ref_dr).abs() < 1e-10, "dr {dr} vs {ref_dr}");
        prop_assert_eq!(occ, ref_occ);
        prop_assert!((corr - ref_corr).abs() < 1e-10, "corr {corr} vs {ref_corr}");

        if globeness == 1.0 {
            let (scr, vis) = warp.globe_pure_project_screen(p);
            prop_assert_eq!(vis, warp.in_domain(p));
            let (clip, _) = warp.globe_rotate_clip(p, 0.0, 0.0).unwrap();
            let ref_scr = warp.globe_clip_to_screen(clip);
            prop_assert!((scr[0] - ref_scr[0]).abs() < 1e-8 && (scr[1] - ref_scr[1]).abs() < 1e-8);
        }
    }

    #[test]
    fn projections_forward_inverse_roundtrip(
        kind in 0usize..7,
        lon_0 in -150.0f64..150.0,
        dlon in -35.0f64..35.0,
        lat in -55.0f64..55.0,
    ) {
        let (proj, test_lat) = match kind {
            0 => (test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[("Longitude of natural origin", lon_0)]), lat),
            1 => (test_crs::projected("Lambert Azimuthal Equal Area", test_crs::WGS84, &[("Latitude of natural origin", 20.0), ("Longitude of natural origin", lon_0)]), lat.clamp(-40.0, 60.0)),
            2 => (test_crs::projected("Equal Earth", test_crs::WGS84, &[("Longitude of natural origin", lon_0)]), lat),
            3 => (test_crs::projected("Lambert Conic Conformal (2SP)", test_crs::WGS84, &[("Latitude of false origin", 35.0), ("Longitude of false origin", lon_0), ("Latitude of 1st standard parallel", 25.0), ("Latitude of 2nd standard parallel", 45.0)]), lat.clamp(10.0, 60.0)),
            4 => (test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 15.0), ("Longitude of natural origin", lon_0)]), lat.clamp(-25.0, 50.0)),
            5 => (test_crs::projected("Mollweide", test_crs::WGS84, &[("Longitude of natural origin", lon_0)]), lat),
            _ => (test_crs::projected("Robinson", test_crs::WGS84, &[("Longitude of natural origin", lon_0)]), lat),
        };
        let p = Projection::parse(&proj).expect("valid PROJJSON");
        let lng = ((lon_0 + dlon + 180.0).rem_euclid(360.0)) - 180.0;
        let xy = p.forward(lng, test_lat);
        prop_assert!(xy[0].is_finite() && xy[1].is_finite(), "forward non-finite for kind={kind}");
        let back = p.inverse(xy).expect("inverse must succeed in valid domain");
        let dlng = ((back[0] - lng + 180.0).rem_euclid(360.0) - 180.0).abs();
        let dlat = (back[1] - test_lat).abs();
        prop_assert!(dlng < 1e-3 && dlat < 1e-3, "kind={kind} ({lng},{test_lat}) -> {back:?}");
    }

    #[test]
    fn projections_never_panic_on_extreme_or_non_finite_coords(
        kind in 0usize..7,
        lng in prop_oneof![4 => -1e6f64..1e6, 1 => prop::num::f64::ANY],
        lat in prop_oneof![4 => -1e6f64..1e6, 1 => prop::num::f64::ANY],
        x in prop_oneof![4 => -1e9f64..1e9, 1 => prop::num::f64::ANY],
        y in prop_oneof![4 => -1e9f64..1e9, 1 => prop::num::f64::ANY],
    ) {
        let proj = match kind {
            0 => test_crs::projected("Popular Visualisation Pseudo Mercator", test_crs::WGS84, &[]),
            1 => test_crs::projected("Lambert Azimuthal Equal Area", test_crs::WGS84, &[("Latitude of natural origin", 52.0), ("Longitude of natural origin", 10.0)]),
            2 => test_crs::projected("Equal Earth", test_crs::WGS84, &[]),
            3 => test_crs::projected("Lambert Conic Conformal (2SP)", test_crs::WGS84, &[("Latitude of false origin", 35.0), ("Latitude of 1st standard parallel", 25.0), ("Latitude of 2nd standard parallel", 45.0)]),
            4 => test_crs::projected("Orthographic", test_crs::WGS84, &[("Latitude of natural origin", 35.0), ("Longitude of natural origin", 135.0)]),
            5 => test_crs::projected("Mollweide", test_crs::WGS84, &[]),
            _ => test_crs::projected("Robinson", test_crs::WGS84, &[]),
        };
        let p = Projection::parse(&proj).expect("valid PROJJSON");
        let _ = p.forward(lng, lat);
        let _ = p.forward_continuous(lng, lat);
        let _ = p.inverse([x, y]);
    }

    #[test]
    fn convex_quad_is_strictly_convex_and_oriented(
        pts in [
            [-64.0f64..64.0, -64.0f64..64.0],
            [-64.0f64..64.0, -64.0f64..64.0],
            [-64.0f64..64.0, -64.0f64..64.0],
            [-64.0f64..64.0, -64.0f64..64.0],
        ],
    ) {
        if let Some(q) = raster::convex_quad([0, 1, 2], [2, 1, 3], &pts) {
            // All four consecutive edge cross products must share the same strict sign.
            let mut signs = [0.0f64; 4];
            for i in 0..4 {
                let (a, b, c) = (q[i], q[(i + 1) % 4], q[(i + 2) % 4]);
                signs[i] = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
            }
            let all_pos = signs.iter().all(|&s| s > 0.0);
            let all_neg = signs.iter().all(|&s| s < 0.0);
            prop_assert!(all_pos || all_neg, "quad {q:?} not strictly convex: signs={signs:?}");
        }
    }

    #[test]
    fn globe_owner_runs_are_disjoint_sorted_and_match_pixel_world(
        center_lng in -180.0f64..180.0,
        center_lat in -75.0f64..75.0,
        zoom in 0.0f64..5.0,
        bearing in -180.0f64..180.0,
        margin in prop::sample::select(vec![0usize, 8, 16]),
    ) {
        let view = View {
            center: [center_lng, center_lat],
            zoom,
            bearing,
            width: 48,
            height: 48,
            pixel_ratio: 1.0,
            margin: margin as u32,
            tiled: false,
        };
        let (warp, _) = Warp::new_globe(&view, 1.0);
        let [w, h] = warp.size;
        let z = zoom.floor().clamp(0.0, 5.0) as u8;
        let n = (1u64 << z) as f64;
        let lookup = |m: [f64; 2]| -> u32 {
            if !m[0].is_finite() || !m[1].is_finite() {
                return u32::MAX;
            }
            let tx = (m[0] * n).floor().rem_euclid(n) as u32;
            let ty = (m[1] * n).floor().clamp(0.0, n - 1.0) as u32;
            (tx << 8) | ty
        };
        let mut from_runs = vec![u32::MAX; w * h];
        let mut last_x = vec![0usize; h];
        warp.for_each_owner_run(z, lookup, |y, x0, x1, owner| {
            assert!(y < h && x0 < x1 && x1 <= w);
            assert!(x0 >= last_x[y], "overlapping or unsorted run on row {y}: {x0} < {}", last_x[y]);
            last_x[y] = x1;
            for x in x0..x1 {
                from_runs[y * w + x] = owner;
            }
        });
        let from_pixels: Vec<u32> = warp.pixel_world().map(lookup).collect();
        prop_assert_eq!(from_runs, from_pixels);
    }

    #[test]
    fn raster_blend_pixel_matches_scalar_and_opaque_fast_path(
        d in [any::<u8>(), any::<u8>(), any::<u8>(), any::<u8>()],
        r in 0.0f32..=1.0,
        g in 0.0f32..=1.0,
        b in 0.0f32..=1.0,
        a in 0.0f32..=1.2,
    ) {
        let c = [r * a.min(1.0), g * a.min(1.0), b * a.min(1.0), a];
        let got = raster::blend_pixel(d, c);
        // Scalar reference.
        let inv = 1.0 - c[3].clamp(0.0, 1.0);
        let opaque = c[3] >= 1.0;
        let expected: [u8; 4] = std::array::from_fn(|k| {
            let v = if opaque { c[k].clamp(0.0, 1.0) * 255.0 } else { c[k].clamp(0.0, 1.0) * 255.0 + d[k] as f32 * inv };
            raster::round(v).clamp(0.0, 255.0) as u8
        });
        prop_assert_eq!(got, expected);
        if a >= 1.0 {
            prop_assert_eq!(raster::opaque_pixel(c), Some(got));
        } else {
            prop_assert_eq!(raster::opaque_pixel(c), None);
        }
        prop_assert_eq!(raster::blend_pixel(d, [0.0; 4]), d);
    }

    #[test]
    fn raster_for_each_run_matches_for_each_pixel(
        p in [
            [-16.0f64..80.0, -16.0f64..80.0],
            [-16.0f64..80.0, -16.0f64..80.0],
            [-16.0f64..80.0, -16.0f64..80.0],
        ],
    ) {
        let (w, h) = (64usize, 64usize);
        let mut by_pixel = vec![false; w * h];
        raster::for_each_pixel(w, h, p, |x, y, _| by_pixel[y * w + x] = true);
        let mut by_run = vec![false; w * h];
        raster::for_each_run(w, h, p, |y, x0, x1| {
            for x in x0..x1 {
                by_run[y * w + x] = true;
            }
        });
        prop_assert_eq!(by_run, by_pixel);
    }

    #[test]
    fn geojson_and_supercluster_never_panic_on_random_features(
        coords in prop::collection::vec((-180.0f64..180.0, -85.0f64..85.0), 1..24),
        z in 0u8..=8,
    ) {
        let features: Vec<_> = coords
            .iter()
            .enumerate()
            .map(|(i, &(lng, lat))| {
                json!({
                    "type": "Feature",
                    "id": i,
                    "properties": {"v": i},
                    "geometry": {"type": "Point", "coordinates": [lng, lat]}
                })
            })
            .collect();
        let fc = json!({"type": "FeatureCollection", "features": features});
        let idx = GeoJsonIndex::new(
            &fc,
            GeoJsonOptions {
                maxzoom: 8,
                buffer: 128.0,
                tolerance: 3.0,
                generate_id: false,
                promote_id: None,
                layer_promote_id: None,
                line_metrics: false,
                cluster: None,
                identity: false,
            },
        );
        let n = 1u32 << z;
        let _ = idx.tile(z, 0, 0);
        let _ = idx.tile(z, n - 1, n - 1);

        let cluster_pts: Vec<_> = coords
            .iter()
            .enumerate()
            .map(|(i, &(lng, lat))| ClusterPoint {
                xy: [crate::tile::mercator_x(lng), crate::tile::mercator_y(lat)],
                id: Some(Value::Number(i as f64)),
                props: Arc::new(Object::default()),
            })
            .collect();
        let clusters = ClusterIndex::new(
            cluster_pts,
            ClusterOptions {
                max_zoom: 8,
                min_points: 2,
                radius: 40.0,
                extent: 512.0,
                generate_id: false,
                identity: false,
                promote_id: None,
                properties: std::sync::Arc::from([]),
            },
        );
        let _ = clusters.tile(z, 0, 0);
        let _ = clusters.tile(z, n - 1, n - 1);
    }
}

proptest! {
    #![proptest_config(cases(16))]

    #[test]
    fn reused_renderer_matches_fresh_renders_across_random_camera_sequences(
        globe in any::<bool>(),
        steps in prop::collection::vec(
            (
                -60.0f64..60.0,
                -45.0f64..45.0,
                0.5f64..6.5,
                -180.0f64..180.0,
                prop::sample::select(vec![0u32, 8, 16]),
            ),
            2..6,
        ),
    ) {
        let style = json!({
            "version": 8,
            "projection": {"type": if globe { "globe" } else { "mercator" }},
            "sources": {
                "g": {
                    "type": "geojson",
                    "data": {
                        "type": "FeatureCollection",
                        "features": [
                            {
                                "type": "Feature",
                                "geometry": {"type": "Polygon", "coordinates": [[[-30, -20], [30, -20], [30, 20], [-30, 20], [-30, -20]]]},
                                "properties": {}
                            },
                            {
                                "type": "Feature",
                                "geometry": {"type": "LineString", "coordinates": [[-50, -30], [0, 10], [50, 30]]},
                                "properties": {}
                            },
                            {
                                "type": "Feature",
                                "geometry": {"type": "Point", "coordinates": [10, 5]},
                                "properties": {}
                            }
                        ]
                    }
                }
            },
            "layers": [
                {"id": "bg", "type": "background", "paint": {"background-color": "#eef2f6"}},
                {"id": "f", "type": "fill", "source": "g", "paint": {"fill-color": "#3366cc", "fill-opacity": 0.6}},
                {"id": "l", "type": "line", "source": "g", "paint": {"line-color": "#cc3344", "line-width": 2.5}},
                {"id": "c", "type": "circle", "source": "g", "paint": {"circle-radius": 5, "circle-color": "#22aa55"}}
            ]
        }).to_string();

        let mk_view = |(lng, lat, zoom, bearing, margin)| View {
            center: [lng, lat],
            zoom,
            bearing,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin,
            tiled: false,
        };

        let mut reused = Renderer::new(&style, mk_view(steps[0])).expect("valid style");
        for &step in &steps {
            let v = mk_view(step);
            reused.set_view(v);
            let got = reused.render().expect("reused render");
            let mut fresh = Renderer::new(&style, v).expect("valid style");
            let expected = fresh.render().expect("fresh render");
            prop_assert_eq!(got, expected, "reuse mismatch on globe={} step={:?}", globe, step);
        }
    }
}
