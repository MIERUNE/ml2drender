use super::cases;
use crate::symbol::anchors::{self, PathInterpolator};
use proptest::prelude::*;
use std::borrow::Cow;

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
}
