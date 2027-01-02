use super::*;
use crate::render::{BucketPaths, Mask, UNPROJECTED};
use proptest::prelude::*;

#[test]
fn simple_world_cut_preserves_densified_vertices() {
    let ring = vec![[0.5, 0.], [0.75, 0.], [1.5, 0.], [1.5, 0.5], [0.5, 0.5], [0.5, 0.]];
    let rings = [ring];
    assert_eq!(clip_globe_rings(&rings, 0., 1.), mvt::clip_axis(&rings, GeomType::Polygon, 0., 1., 0));
}

#[test]
fn world_cut_keeps_interior_holes_in_their_original_coordinates() {
    let outer = vec![[0., 0.], [1.1, 0.], [1.1, 1.], [0., 1.], [0., 0.]];
    let cut = vec![[0.9, 0.5], [0.9, 0.75], [1.1, 0.75], [1.1, 0.5], [0.9, 0.5]];
    let inner = vec![[0.1, 0.1], [0.1, 0.2], [0.2, 0.2], [0.2, 0.1], [0.1, 0.1]];
    let parts = clip_globe_rings(&[outer, cut, inner.clone()], 0., 1.);
    assert_eq!(parts.len(), 2);
    assert!(parts.contains(&inner));
}

#[test]
fn globe_world_cut_separates_disconnected_parts_before_horizon_clipping() {
    // Two arms connected only in the tile buffer. Connecting them across
    // the gap on the antimeridian would introduce a zero-width spike.
    let ring = [
        [0.75, 0.125],
        [1.125, 0.125],
        [1.125, 0.875],
        [0.75, 0.875],
        [0.75, 0.75],
        [1.0625, 0.75],
        [1.0625, 0.25],
        [0.75, 0.25],
        [0.75, 0.125],
    ];
    for wrap in [-1., 0., 1.] {
        let shifted = ring.iter().map(|&[x, y]| [x + wrap, y]).collect();
        let parts = clip_globe_rings(&[shifted], wrap, wrap + 1.);
        assert_eq!(parts.len(), 2);
        assert!(parts.iter().all(
            |part| part.first() == part.last() && part.array_windows().all(|[a, b]| (a[1] - b[1]).abs() < 0.2)
        ));
        assert!(parts.iter().any(|part| part[0][1] < 0.5));
        assert!(parts.iter().any(|part| part[0][1] > 0.5));
    }
}

#[test]
fn polygon_scan_cancels_a_diagonal_with_duplicated_vertices() {
    let points = [[0., 0.], [4., 0.], [4., 4.], [0., 4.], [0., 0.], [4., 4.]];
    // The second triangle uses copies of the diagonal's endpoints and opposite winding.
    let mut outline = Vec::new();
    triangle_outline(&points, &[0, 1, 2, 4, 3, 5], &mut outline, &mut Vec::new());
    let mut rows = Vec::new();
    assert!(raster::Scan::default().runs([0, 0, 4, 4], &points, &outline, |y, x0, x1, _| {
        rows.push((y, x0, x1));
    }));
    assert_eq!(rows, [(0, 0, 4), (1, 0, 4), (2, 0, 4), (3, 0, 4)]);
}

#[test]
fn fill_bounds_enclose_fractional_and_large_coordinates() {
    for x in [0.1, 8192.0001, 33554433.5] {
        let [l, t, r, b] = FillPolygon::bounds_of(&[[-x, -x], [x, x]]).map(f64::from);
        assert!(l <= -x && t <= -x && r >= x && b >= x);
    }
}

#[test]
fn fill_outline_defers_persistent_triangles_until_a_pattern_needs_them() {
    let points = [[0., 0.], [8., 0.], [8., 4.], [4., 4.], [4., 8.], [0., 8.]];
    let rings = [points.len()];
    let polygon = FillPolygon {
        crs: 0,
        points: 0..points.len(),
        ring_lens: 0..1,
        triangles: Default::default(),
        outline: Default::default(),
        bounds: FillPolygon::bounds_of(&points),
        edge: false,
        ring_outline: false,
        rings: false,
    };
    let mut outline = Vec::new();
    let mut triangles = vec![9, 10, 11];
    let (mut earcut, mut holes, mut indices, mut edges) = (None, vec![], vec![], vec![]);
    for _ in 0..2 {
        let boundary = polygon.boundary_lazy(
            &points,
            &rings,
            &mut outline,
            &mut triangles,
            &mut earcut,
            &mut holes,
            &mut indices,
            &mut edges,
            &mut RingCheck::default(),
        );
        assert_eq!(boundary.unwrap().len(), 6);
        assert!(polygon.triangles.get().is_none());
        assert_eq!(triangles, [9, 10, 11]);
    }
    // A solid L needs no triangulation, even in scratch. A later pattern
    // still gets the same indices as a fresh earcut of the ring.
    assert!(earcut.is_none() && indices.is_empty() && edges.is_empty());
    let mut expected: Vec<u32> = Vec::new();
    earcut::Earcut::new().earcut_slice(&points, &[], &mut expected);
    assert_eq!(expected.len(), 12);
    for _ in 0..2 {
        let actual = polygon.ensure_triangles(&points, &rings, &mut triangles, &mut earcut, &mut holes, &mut indices);
        assert_eq!(actual, expected);
        assert_eq!(triangles.len(), 15);
    }
    assert_eq!(outline.len(), 6);
}

#[test]
fn fill_boundaries_share_storage_and_cache_failed_attempts() {
    let polygon = || FillPolygon {
        crs: 0,
        points: 0..4,
        ring_lens: 0..1,
        triangles: std::cell::OnceCell::from(0..6),
        outline: Default::default(),
        bounds: [0.0, 0.0, 4096.0, 4096.0],
        edge: false,
        ring_outline: false,
        rings: false,
    };
    let points = [[0., 0.], [8., 0.], [8., 8.], [0., 8.]];
    let mut storage = Vec::new();
    let mut scratch = Vec::new();
    let (first, second, invalid) = (polygon(), polygon(), polygon());
    let triangles = [0, 1, 2, 2, 3, 0];
    let expected = first.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap().to_vec();
    assert_eq!(expected.len(), 4);
    assert!(invalid.boundary(&points, &[0, 1, 2, 2, 3, 3], &mut storage, &mut scratch).is_none());
    assert!(matches!(invalid.outline.get(), Some(Outline::Stored(range)) if range.is_empty()));
    second.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap();
    assert_eq!(first.boundary(&points, &triangles, &mut storage, &mut scratch).unwrap(), expected);
    assert_eq!(storage.len(), 8);
}

#[test]
fn ring_outlines_match_earcut_and_reject_ambiguous_cases() {
    let ring_outline = |pts: &[[f64; 2]], out: &mut Vec<[u32; 2]>| {
        pts.len() > 3 && convex_ring_outline(pts, out) || RingCheck::default().outline(pts, &[pts.len()], out)
    };
    let mut earcut = earcut::Earcut::new();
    let mut tris = Vec::new();
    let mut scratch = Vec::new();
    let mut check_matches = |pts: &[[f64; 2]]| {
        let mut fast = Vec::new();
        assert!(ring_outline(pts, &mut fast), "expected the rings of {pts:?}");
        tris.clear();
        earcut.earcut_slice(pts, &[], &mut tris);
        let mut ref_out = Vec::new();
        triangle_outline(pts, &tris, &mut ref_out, &mut scratch);
        let coords = |edges: &[[u32; 2]]| {
            let mut v: Vec<([u64; 2], [u64; 2])> = edges
                .iter()
                .map(|&[i, j]| (pts[i as usize].map(f64::to_bits), pts[j as usize].map(f64::to_bits)))
                .collect();
            v.sort_unstable();
            v
        };
        assert_eq!(coords(&fast), coords(&ref_out), "mismatch for {pts:?}");
    };
    // CW and CCW quads, closed and open, and convex octagons.
    check_matches(&[[0., 0.], [10., 0.], [10., 10.], [0., 10.], [0., 0.]]);
    check_matches(&[[0., 0.], [0., 10.], [10., 10.], [10., 0.], [0., 0.]]);
    let mut concave_quad = [[0., 0.], [10., 0.], [2., 2.], [0., 10.]];
    check_matches(&concave_quad);
    concave_quad.reverse();
    check_matches(&concave_quad);
    check_matches(&[[2., 0.], [6., 0.], [8., 2.], [8., 6.], [6., 8.], [2., 8.], [0., 6.], [0., 2.]]);

    let mut building = [[0., 0.], [10., 0.], [10., 4.], [4., 4.], [4., 10.], [0., 10.]];
    check_matches(&building);
    building.reverse();
    check_matches(&building);
    let far = building.map(|[x, y]| [x + 8_388_608., y]);
    assert!(!ring_outline(&far, &mut Vec::new()));
    // Include both the closing vertex and a concave corner across the wrap.
    check_matches(&[[4., 4.], [4., 10.], [0., 10.], [0., 0.], [10., 0.], [10., 4.], [4., 4.]]);
    // Alternate long and short radii.
    let mut notches = [
        [10., 0.],
        [5., 2.],
        [7., 7.],
        [2., 5.],
        [0., 10.],
        [-2., 5.],
        [-7., 7.],
        [-5., 2.],
        [-10., 0.],
        [-5., -2.],
        [-7., -7.],
        [-2., -5.],
        [0., -10.],
        [2., -5.],
        [7., -7.],
        [5., -2.],
    ]
    .to_vec();
    check_matches(&notches);
    notches.push([8., -1.]);
    check_matches(&notches);
    // Reject 5-point self-intersecting stars, non-integer coordinates, and large coordinates.
    let mut out = Vec::new();
    let rejected: &[&[[f64; 2]]] = &[
        // Crossings (including the closing edge), a non-adjacent touch and a reversal.
        &[[0., 0.], [10., 0.], [0., 10.], [10., 10.]],
        &[[0., 0.], [10., 10.], [0., 10.], [10., 0.]],
        &[[0., 0.], [10., 0.], [10., 10.], [4., 0.], [0., 10.]],
        &[[0., 0.], [10., 0.], [6., 0.], [6., 10.], [0., 10.]],
        // Pentagram: all turns same sign, winds twice (dx_flips == 4).
        &[[0., -100.], [59., 81.], [-95., -31.], [95., -31.], [-59., 81.]],
        &[[0.5, 0.], [10., 0.], [10., 10.], [0., 10.]],
        &[[0., 0.], [20_000_000., 0.], [20_000_000., 10.], [0., 10.]],
    ];
    for &pts in rejected {
        out.clear();
        assert!(!ring_outline(pts, &mut out), "expected rejection for {pts:?}");
        assert!(out.is_empty());
    }
}

#[test]
fn translucent_scan_matches_overlapping_triangles_with_mask_and_depth() {
    let points = [[0., 0.], [6., 0.], [6., 4.], [0., 4.], [2., 0.], [8., 0.], [8., 4.], [2., 4.]];
    // Two overlapping rectangles with opposite orientations and a repeated triangle.
    let indices = [0, 1, 2, 2, 3, 0, 4, 6, 5, 4, 7, 6, 0, 1, 2];
    let mut outline = Vec::new();
    triangle_outline(&points, &indices, &mut outline, &mut Vec::new());
    let c = [0.23, 0.07, 0.17, 0.37];
    let mask = raster::Mask::from_owners(8, 4, 1, (0..32).map(|i| if i % 8 == 3 { u32::MAX } else { 0 }));
    for mask in [None, Some(&mask[0])] {
        let mut expected = raster::Target::cleared(8, 4, [27, 18, 9, 124]);
        let mut actual = raster::Target::cleared(8, 4, [27, 18, 9, 124]);
        for t in [&mut expected, &mut actual] {
            t.cull = true;
            t.occ = vec![0; 32].into();
            t.occ[4] = 1;
        }
        for t in indices.as_chunks::<3>().0 {
            raster::triangle(&mut expected, mask, t.map(|i| points[i as usize]), [[]; 3], &mut |_| Some(c));
        }
        let mut max_count = 0;
        assert!(raster::Scan::default().runs(actual.clip, &points, &outline, |y, x0, x1, count| {
            max_count = max_count.max(count);
            actual.blend_run(mask, y, x0..x1, c, count);
        }));
        assert_eq!(max_count, 3);
        assert_eq!(actual.px, expected.px);
        assert_eq!(actual.occ, expected.occ);
    }
}

#[test]
fn polygon_scan_matches_its_triangles() {
    // xorshift: reproducible without a dependency.
    let mut state = 0x9e3779b97f4a7c15u64;
    let mut next = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let (w, h) = (48usize, 40usize);
    let mut earcut = earcut::Earcut::new();
    let (mut scan, mut edges) = (raster::Scan::default(), Vec::new());
    let (mut rings, mut certified) = (RingCheck::default(), [0; 2]);
    let (mut scanned, mut outlined, mut refused, mut overlapped, mut single) = (0, 0, 0, 0, 0);
    for case in 0..6000 {
        // Rings of a few points on a coarse or fine grid: coarse grids give collinear,
        // repeated and crossing edges; some rings are holes, some lie outside the first.
        let grid = [4, 16, 256][case % 3] as u64;
        let mut points: Vec<[f64; 2]> = Vec::new();
        let mut holes: Vec<u32> = Vec::new();
        for ring in 0..1 + next(3) {
            if ring != 0 {
                holes.push(points.len() as u32);
            }
            // Some are stars, which do not cross themselves: a large one around small holes.
            if case % 6 == 5 {
                let (x, r) = [(128.0, 100), (90.0, 10), (166.0, 10)][ring as usize];
                let n = 5 + next(20);
                points.extend((0..n).map(|i| {
                    let (sin, cos) = (i as f64 / n as f64 * std::f64::consts::TAU).sin_cos();
                    let r = (r + next(28)) as f64;
                    [(x + r * cos).round(), (128.0 + r * sin).round()]
                }));
                continue;
            }
            for _ in 0..3 + next(6) {
                points.push([next(grid) as f64 * (256 / grid) as f64, next(grid) as f64 * (256 / grid) as f64]);
            }
        }
        let mut indices: Vec<u32> = Vec::new();
        earcut.earcut_slice(&points, &holes, &mut indices);
        let mut outline = Vec::new();
        let mut starts = vec![0];
        starts.extend(holes.iter().map(|&h| h as usize));
        starts.push(points.len());
        let lens: Vec<usize> = starts.array_windows().map(|[a, b]| b - a).collect();
        if holes.is_empty() && convex_ring_outline(&points, &mut outline) {
        } else if rings.outline(&points, &lens, &mut outline) {
            // `earcut` gives something else for a hole outside the outer ring.
            let area = |i: &[u32]| signed_area(&[0, 1, 2].map(|k| points[i[k] as usize])).abs();
            let areas = starts.array_windows().map(|&[a, b]| signed_area(&points[a..b]).abs());
            let net: f64 = areas.enumerate().map(|(k, a)| if k == 0 { a } else { -a }).sum();
            if indices.chunks(3).map(area).sum::<f64>() != net {
                continue;
            }
            certified[usize::from(!holes.is_empty())] += 1;
        } else {
            triangle_outline(&points, &indices, &mut outline, &mut edges);
        }
        // Screen transforms that put corners on pixel centers and rows, and rotated ones.
        let (scale, angle, shift) = match next(4) {
            0 => (0.125, 0.0, 0.5),
            1 => (0.25, std::f64::consts::FRAC_PI_2, 0.0),
            2 => (0.03 + next(1000) as f64 / 2000.0, next(628) as f64 / 100.0, next(100) as f64 / 7.0),
            _ => (1.0 + next(100) as f64, next(628) as f64 / 100.0, -(next(3000) as f64)),
        };
        let (sin, cos) = f64::sin_cos(angle);
        let screen: Vec<[f64; 2]> = points
            .iter()
            .map(|p| {
                let x = scale * (cos * p[0] - sin * p[1]) + shift + 4.0;
                [x, scale * (sin * p[0] + cos * p[1]) + shift + 2.0]
            })
            .collect();
        let clip = [next(6) as usize, next(6) as usize, w - next(6) as usize, h - next(6) as usize];
        let mut expected = vec![0usize; w * h];
        for t in indices.as_chunks::<3>().0 {
            if let Some(setup) = raster::Setup::new(clip, t.map(|i| screen[i as usize])) {
                setup.runs(|y, x0, x1| expected[y * w + x0..y * w + x1].iter_mut().for_each(|n| *n += 1));
            }
        }
        if outline.is_empty() {
            continue;
        }
        outlined += 1;
        let mut actual = vec![0usize; w * h];
        let mut rows = Vec::new();
        let drawn = scan.runs(clip, &screen, &outline, |y, x0, x1, count| {
            assert!(x0 < x1 && clip[0] <= x0 && x1 <= clip[2] && clip[1] <= y && y < clip[3]);
            // Runs of a row are disjoint and ascending.
            assert!(rows.last().is_none_or(|&(py, px)| py < y || (py == y && px <= x0)), "case {case}");
            rows.push((y, x1));
            actual[y * w + x0..y * w + x1].fill(count);
        });
        if !drawn {
            assert!(rows.is_empty());
            refused += 1;
            continue;
        }
        scanned += expected.iter().filter(|c| **c > 0).count();
        if expected.iter().any(|&count| count > 1) {
            overlapped += 1;
        } else {
            single += 1;
        }
        assert!(actual == expected, "case {case}: {points:?} {holes:?} scale {scale} angle {angle} shift {shift}");
    }
    assert!(outlined > 3000 && scanned > 100_000 && refused < outlined / 15, "{outlined} {scanned} {refused}");
    assert!(certified.iter().all(|&n| n > 50), "{certified:?}");
    assert!(overlapped > 100 && single > 1000, "{overlapped} {single}");
    // Too large for the row arithmetic: the caller draws triangles instead.
    assert!(!scan.runs(
        [0, 0, 8, 8],
        &[[0.0, 0.0], [1e300, 0.0], [0.0, f64::NAN]],
        &[[0, 1], [1, 2], [2, 0]],
        |_, _, _, _| panic!()
    ));
}

#[test]
fn fill_clip_requires_a_common_outside_edge() {
    let clip = [10, 20, 80, 90];
    for ring in [
        [[8., 25.], [6., 40.], [7., 95.]],
        [[82., 25.], [86., 40.], [87., 95.]],
        [[20., 18.], [45., 16.], [85., 17.]],
        [[20., 92.], [45., 96.], [85., 97.]],
    ] {
        assert!(outside_clip(&ring, clip));
    }
    // No vertex inside, but the polygon surrounds the entire visible area.
    assert!(!outside_clip(&[[0., 0.], [100., 0.], [100., 100.], [0., 100.]], clip));
    // The first point is off both edges. Later points cross different edges.
    assert!(!outside_clip(&[[0., 0.], [50., 0.], [0., 80.]], clip));
    assert!(!outside_clip(&[[0., 30.], [9.5, 40.], [0., 50.]], clip));
    assert!(!outside_clip(&[[30., 30.], [35., 40.], [30., 50.]], clip));
}

#[test]
fn projected_rings_bound_a_polygon_unless_they_turn_over() {
    // Tile units have y down, and the CRS has y up.
    let flip = |p: &[[f64; 2]]| p.iter().map(|&[x, y]| [x, -y]).collect::<Vec<_>>();
    let square = |[l, t, r, b]: [f64; 4]| vec![[l, t], [r, t], [r, b], [l, b], [l, t]];
    let outer = square([0., 0., 8., 8.]);
    let hole = square([2., 2., 4., 4.]);
    let reversed = |p: &[[f64; 2]]| p.iter().rev().copied().collect::<Vec<_>>();
    // Whatever the direction of either ring, the outline winds around the area between them once.
    for outer in [outer.clone(), reversed(&outer)] {
        for hole in [hole.clone(), reversed(&hole)] {
            let points = [outer.clone(), hole].concat();
            let mut outline = vec![[7, 7]];
            assert!(projected_ring_outline(&points, &flip(&points), &[5, 5], |_, _| true, &mut outline));
            let area: f64 = outline[1..]
                .iter()
                .map(|&[i, j]| {
                    let (a, b) = (points[i as usize], points[j as usize]);
                    a[0] * b[1] - a[1] * b[0]
                })
                .sum();
            assert_eq!(area / 2., 64. - 4.);
            assert_eq!(outline.len(), 1 + 8);
        }
    }
    // A ring around a singularity turns over, and an edge can jump. Neither leaves edges behind.
    let mut outline = vec![[7, 7]];
    assert!(!projected_ring_outline(&outer, &outer, &[5], |_, _| true, &mut outline));
    assert!(!projected_ring_outline(&outer, &flip(&outer), &[5], |i, _| i != 2, &mut outline));
    assert_eq!(outline, [[7, 7]]);
}

#[test]
fn buckets_keep_crs_points() {
    use crate::projection::test_crs::{WGS84, projected};
    use serde_json::json;
    let style = crate::style::Style::parse(json!({"layers":[{"id":"f","source":"s","type":"fill"}]}));
    let ring = |[l, t, r, b]: [i32; 4]| vec![[l, t], [r, t], [r, b], [l, b], [l, t]];
    // Small and tile-sized rings, a hole, and one that an orthographic horizon cuts.
    let features = [
        vec![ring([1900, 1500, 2300, 1900]), ring([2000, 1700, 2010, 1600])],
        vec![ring([2000, 1800, 2020, 1810])],
        vec![ring([-128, -128, 4224, 4224])],
        vec![ring([100, 1000, 2300, 3000])],
    ]
    .map(|rings| mvt::Feature {
        id: None,
        ty: GeomType::Polygon,
        properties: ex::Properties::Object(ex::Object::default().into()),
        geometry: mvt::Geometry::from_paths(rings),
    });
    let layer = mvt::Layer { name: "p".into(), extent: 4096, features: features.into() };
    let images = crate::sprite::ImageMap::default();
    for name in ["Robinson", "Orthographic", "Azimuthal Equidistant", "Transverse Mercator"] {
        let crs = projected(name, WGS84, &[]);
        let view = crate::reproject::ProjectedView::fit(&crs, [-6e6, -6e6, 6e6, 6e6], 512, 1., 0);
        let (mut tests, mut rings) = (0, 0);
        for (z, x, y) in [(0, 0, 0), (1, 1, 0), (9, 256, 200)] {
            let base = Transform::new([0., 0.], 0., 0., 512., 512., 1.);
            let warp = Rc::new(crate::reproject::Warp::new(&view).unwrap().0);
            let transform = base.reprojected(Rc::clone(&warp));
            let ctx = Ctx::new(&transform, &images);
            let tile = RenderTile { canonical: crate::tile::TileId { z, x, y }, overscaled_z: z, wrap: 0 };
            let tf = TileFeatures { tile, mask: &Mask::empty(), layer: &layer, buckets: None };
            let same = |crs: &[[f64; 2]], points: &[[f64; 2]]| {
                assert_eq!(crs.len(), points.len());
                let project = Ctx::tile_projector(&warp, &tile);
                crs.iter().zip(points).filter(|(q, _)| **q != UNPROJECTED).for_each(|(q, &p)| {
                    assert_eq!(q.map(f64::to_bits), project(p).map(f64::to_bits), "{name} {tile:?} {p:?}");
                });
                crs.iter().filter(|q| q[0].is_finite()).count()
            };
            let mut paths = BucketPaths::default();
            for f in ctx.bucket_features(&style.layers[0], &tf, None) {
                paths.load(&ctx, &tf, f.index);
                if !paths.crs.is_empty() {
                    tests += same(&paths.crs, &paths.points);
                }
            }
            let bucket = FillBucket::new(&style.layers[0], &ctx, &tf, 0.0);
            rings += bucket.polygons.iter().filter(|p| p.rings).count();
            assert!(bucket.polygons.iter().all(|p| !p.rings || !p.edge && p.triangles.get().is_none()));
            let project = Ctx::tile_projector(&warp, &tile);
            for p in bucket.polygons.iter().filter(|p| bucket.crs.len() > 0 && !p.edge) {
                let points = &bucket.points[p.points.clone()];
                for (q, &p) in bucket.polygon_crs(p, points.len()).zip(points) {
                    let [q, exact] = [q, project(p)].map(|p| warp.crs_to_screen(p));
                    assert!((q[0] - exact[0]).hypot(q[1] - exact[1]) < 1e-3, "{name} {tile:?} {p:?}");
                    tests += 1;
                }
            }
            let stored: usize = bucket.polygons.iter().filter(|p| !p.edge).map(|p| p.points.len()).sum();
            assert!([0, stored].contains(&bucket.crs.len()));
        }
        assert!(tests > 100, "{name}: {tests}");
        // The Transverse Mercator series folds over itself far from its center.
        assert_eq!(rings > 0, name != "Transverse Mercator", "{name}: {rings}");
    }
}

#[test]
fn projected_fill_checks_nearly_coincident_subdivision_vertices() {
    let points = [[1., 2.], [4., 8.], [1., 2.0_f64.next_up()], [4., 2.]];
    let project = |p: [f64; 2]| [p[0], p[1] - 2.];
    assert!(!bent_short_edge(&points, &[0, 1, 3], |_| panic!("unexpected projection")));
    assert!(!bent_short_edge(&points, &[0, 3, 0], project));
    // Only the closing edge of the second triangle is nearly collapsed.
    assert!(bent_short_edge(&points, &[0, 1, 3, 0, 3, 2], project));
}

#[test]
fn shared_fill_paint_tracks_zoom_and_matches_per_feature_evaluation() {
    use crate::{Renderer, View};
    // The polygon crosses tile boundaries. Its hole and the second polygon both
    // exercise the separate outline pass after reusing the vertex scratch space.
    let mut style = serde_json::json!({
        "version": 8,
        "sources": {"g": {"type": "geojson", "data": {"type": "Feature", "properties": {"alpha": 0.3},
            "geometry": {"type": "MultiPolygon", "coordinates": [
                [[[-10,-8],[4,-8],[4,8],[-10,8],[-10,-8]], [[-6,-3],[-6,3],[-2,3],[-2,-3],[-6,-3]]],
                [[[6,-5],[10,1],[6,5],[6,-5]]]
            ]}}}},
        "layers": [{"id": "f", "source": "g", "type": "fill",
            "paint": {"fill-color": "#0088ff", "fill-outline-color": "#f36307",
                "fill-opacity": ["interpolate", ["linear"], ["zoom"], 2, 0.3, 3, 0.8]}}]
    });
    let view = |zoom| View { center: [0.0, 0.0], zoom, bearing: 17.0, tiled: false, ..View::tile(0, 0, 0, 256) };
    let mut shared = Renderer::new(&style.to_string(), view(2.0)).unwrap();
    assert!(shared.style.layers[0].paint(crate::expression::style::Paint::FillOpacity).is_feature_constant());
    style["layers"][0]["paint"]["fill-opacity"][4] = serde_json::json!(["number", ["get", "alpha"]]);
    let dynamic = style.to_string();
    let mut previous = None;
    for zoom in [2.0, 2.75, 2.25, 2.0] {
        let mut reference = Renderer::new(&dynamic, view(zoom)).unwrap();
        assert!(!reference.style.layers[0].paint(crate::expression::style::Paint::FillOpacity).is_feature_constant());
        shared.set_view(view(zoom));
        let rgba = shared.render().unwrap();
        assert!(rgba.iter().any(|&v| v != 0));
        assert!(rgba == reference.render().unwrap(), "zoom {zoom}");
        assert!(previous.as_ref() != Some(&rgba));
        previous = Some(rgba);
    }
}

#[test]
fn shared_mercator_outlines_match_individually_projected_rings() {
    use crate::{Renderer, View};
    // Shared paint can retain the visible ring positions. A feature query
    // keeps the per-feature draw order and projects the outlines separately.
    let features: Vec<_> = (0..300)
        .map(|i| {
            let x = (i % 20) * 16 - 156;
            let y = (i / 20) * 8 - 60;
            serde_json::json!({"type": "Feature", "properties": {}, "geometry": {
                "type": "Polygon", "coordinates": [
                    [[x,y],[x+9,y],[x+9,y+6],[x,y+6],[x,y]],
                    [[x+2,y+2],[x+2,y+4],[x+6,y+4],[x+6,y+2],[x+2,y+2]]
                ]
            }})
        })
        .collect();
    let style = serde_json::json!({
        "version": 8,
        "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": features}}},
        "layers": [{"id": "f", "source": "g", "type": "fill", "paint": {
            "fill-color": "#3476af", "fill-opacity": 0.6, "fill-outline-color": "#261713", "fill-translate": [3, -2]
        }}]
    })
    .to_string();
    for bearing in [0., 27.] {
        let view = View { bearing, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut shared = Renderer::new(&style, view).unwrap();
        let mut reference = Renderer::new(&style, view).unwrap();
        reference.enable_feature_queries();
        let pixels = shared.render().unwrap();
        assert!(pixels.iter().any(|&v| v != 0));
        assert!(pixels == reference.render().unwrap(), "bearing {bearing}");
    }
}

#[test]
fn lazy_outlines_share_only_matching_edges() {
    let mut storage = vec![[9, 9]];
    let mut rings = RingCheck::default();
    let mut check = |points: &[[f64; 2]], lens: &[usize], shared: bool| {
        let polygon = FillPolygon::lazy(points, 0..points.len(), 0..lens.len());
        let mut expected = Vec::new();
        assert!(rings.outline(points, lens, &mut expected));
        let start = storage.len();
        for _ in 0..2 {
            let edges = polygon
                .boundary_lazy(
                    points,
                    lens,
                    &mut storage,
                    &mut Vec::new(),
                    &mut None,
                    &mut Vec::new(),
                    &mut Vec::new(),
                    &mut Vec::new(),
                    &mut rings,
                )
                .unwrap();
            // A convex quad closes at index zero even with a repeated last point.
            let coords = |edges: &[[u32; 2]]| edges.iter().map(|e| e.map(|i| points[i as usize])).collect::<Vec<_>>();
            assert_eq!(coords(edges), coords(&expected));
            let stored = if shared { 0 } else { expected.len() };
            assert_eq!(polygon.outline.get().unwrap().stored_len(), stored);
            assert_eq!(storage.len(), start + stored);
            assert_eq!(storage[0], [9, 9]);
        }
    };
    let mut quad = [[0., 0.], [8., 0.], [8., 8.], [0., 8.], [0., 0.]];
    let mut concave = [[0., 0.], [8., 0.], [8., 4.], [4., 4.], [4., 8.], [0., 8.], [0., 0.]];
    for _ in 0..2 {
        check(&quad, &[5], true);
        check(&quad[..4], &[4], true);
        check(&concave, &[7], true);
        check(&concave[..6], &[6], false);
        let mut repeated = concave.to_vec();
        repeated.insert(2, concave[2]);
        check(&repeated, &[8], false);
        quad.reverse();
        concave.reverse();
    }
    let hole = [[1., 1.], [1., 3.], [3., 1.], [1., 1.]];
    check(&[&quad[..], &hole[..]].concat(), &[5, 4], false);
    for n in [64, 65] {
        let mut points: Vec<_> = (0..n)
            .map(|i| {
                let (s, c) = (i as f64 * std::f64::consts::TAU / n as f64).sin_cos();
                [(s * 1000.).round(), (c * 1000.).round()]
            })
            .collect();
        points.push(points[0]);
        check(&points, &[n + 1], n == 64);
    }
}

/// A star-shaped ring of small integers, in either direction.
fn star(offset: i32, radius: std::ops::RangeInclusive<i32>) -> impl Strategy<Value = Vec<[f64; 2]>> {
    let center = [-offset..=offset, -offset..=offset];
    (center, prop::collection::vec(radius, 3..12), any::<bool>()).prop_map(|([x, y], radii, reverse)| {
        let step = std::f64::consts::TAU / radii.len() as f64;
        let corner = |(i, r): (usize, i32)| {
            let (sin, cos) = (i as f64 * step).sin_cos();
            [f64::from(x) + (f64::from(r) * cos).round(), f64::from(y) + (f64::from(r) * sin).round()]
        };
        let mut ring: Vec<_> = radii.into_iter().enumerate().map(corner).collect();
        if reverse {
            ring.reverse();
        }
        ring
    })
}

/// Later rings may lie inside the first one, outside it, around it or in each other.
fn rings() -> impl Strategy<Value = Vec<Vec<[f64; 2]>>> {
    (star(5, 25..=60), prop::collection::vec(star(40, 3..=12), 0..4), any::<prop::sample::Index>()).prop_map(
        |(outer, holes, at)| {
            let mut rings = holes;
            rings.insert(0, outer);
            // Now and then a hole comes first.
            let n = rings.len();
            if at.index(8) == 0 {
                rings.swap(0, n - 1);
            }
            rings
        },
    )
}

proptest! {
    #![proptest_config(crate::proptests::cases(1024))]

    /// The shortcut may give up, but must not disagree with the triangles that it replaces.
    #[test]
    fn accepted_rings_outline_the_triangulated_area(rings in rings()) {
        let points = rings.concat();
        let lens: Vec<usize> = rings.iter().map(Vec::len).collect();
        let mut outline = Vec::new();
        if RingCheck::default().outline(&points, &lens, &mut outline) {
            let twice = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
            let at = |i: u32| points[i as usize];
            let wound: f64 = outline.iter().map(|&[i, j]| twice(at(i), at(j))).sum();
            let (mut holes, mut indices) = (Vec::new(), Vec::new());
            let triangles = FillPolygon::triangulate(&points, &lens, &mut None, &mut holes, &mut indices);
            let area = |t: &[u32; 3]| (0..3).map(|k| twice(at(t[k]), at(t[(k + 1) % 3]))).sum::<f64>().abs();
            let covered: f64 = triangles.as_chunks::<3>().0.iter().map(area).sum();
            prop_assert_eq!(wound.abs(), covered);
        }
    }
}

/// The property above means nothing if the shortcut turns down every polygon with holes.
#[test]
fn random_rings_reach_both_answers() {
    use proptest::{strategy::ValueTree, test_runner::TestRunner};
    let mut runner = TestRunner::deterministic();
    let mut found = [0; 2];
    for _ in 0..1024 {
        let rings = rings().new_tree(&mut runner).unwrap().current();
        if rings.len() > 1 {
            let lens: Vec<usize> = rings.iter().map(Vec::len).collect();
            found[usize::from(RingCheck::default().outline(&rings.concat(), &lens, &mut Vec::new()))] += 1;
        }
    }
    assert!(found.iter().all(|&n| n > 50), "{found:?}");
}
