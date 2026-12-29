use super::cases;
use crate::render::raster;
use proptest::prelude::*;

proptest! {
    #![proptest_config(cases(128))]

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
}
