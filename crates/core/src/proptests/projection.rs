use super::cases;
use crate::projection::test_crs;
use crate::reproject::Warp;
use crate::tile::Transform;
use crate::{Projection, View};
use proptest::prelude::*;

proptest! {
    #![proptest_config(cases(128))]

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
}
