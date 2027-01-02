use super::super::raster;
use super::*;

#[test]
fn strokes_too_large_to_shade_leave_the_background() {
    use crate::{Renderer, View};
    use serde_json::json;
    for paint in [
        json!({"line-width": 1e39}),
        json!({"line-width": 1e100}),
        json!({"line-width": 1e100, "line-dasharray": [2, 1]}),
        json!({"line-gap-width": 1e100}),
        json!({"line-blur": 1e100}),
    ] {
        let style = json!({"version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"LineString","coordinates":[[-20,0],[20,0]]}}},
            "layers":[{"id":"bg","type":"background","paint":{"background-color":"white"}},
                {"id":"line","type":"line","source":"s","layout":{"line-cap":"square"},"paint":paint}]});
        let pixels = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 32)).unwrap().render().unwrap();
        assert!(pixels.iter().all(|&channel| channel == 255), "{paint}");
    }
}

#[test]
fn long_dash_restarts_at_a_straight_vertex() {
    use crate::{Renderer, View};
    use serde_json::json;
    let mut points = Vec::new();
    for (x, y) in [(76, 64), (436, 64), (436, 128), (76, 128), (76, 192), (300, 192), (436, 192)] {
        points.push([x as f64 * 360.0 / 512.0 - 180.0, crate::tile::mercator_lat(y as f64 / 512.0)]);
    }
    let style = json!({"version":8,
        "sources":{"s":{"type":"geojson","tolerance":0,"data":{"type":"Feature","properties":{},
            "geometry":{"type":"LineString","coordinates":points}}}},
        "layers":[{"id":"line","type":"line","source":"s",
            "paint":{"line-width":2,"line-dasharray":[3,2]},
            "layout":{"line-join":"round","line-cap":"butt"}}]});
    let view = View { tiled: false, ..View::tile(0, 0, 0, 512) };
    let pixels = Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
    for dx in 0..100 {
        let alpha = pixels[(192 * 512 + 300 + dx) * 4 + 3];
        assert_eq!(alpha > 127, dx % 10 < 6, "after restart at {dx}");
    }
}

#[test]
fn translucent_thin_dash_round_joins_cover_the_corner_once() {
    use crate::{Renderer, View};
    use serde_json::json;

    for points in [json!([[-6, 0], [0, 0], [0, 6]]), json!([[0, 6], [0, 0], [-6, 0]])] {
        let style = json!({"version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},
                "geometry":{"type":"LineString","coordinates":points}}}},
            "layers":[{"id":"line","type":"line","source":"s",
                "paint":{"line-width":2,"line-opacity":0.5,"line-color":"#ff0000","line-dasharray":[48,4]},
                "layout":{"line-join":"round","line-cap":"butt"}}]});
        let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        let pixels = renderer.render().unwrap();
        assert_eq!(pixels[(63 * 128 + 63) * 4 + 3], 128);
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] <= 128));
    }
}

#[test]
fn translucent_thin_round_joins_cover_the_corner_once() {
    use crate::{Renderer, View};
    use serde_json::json;

    for points in [json!([[-6, 0], [0, 0], [0, 6]]), json!([[0, 6], [0, 0], [-6, 0]])] {
        let style = json!({"version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},
                "geometry":{"type":"LineString","coordinates":points}}}},
            "layers":[{"id":"line","type":"line","source":"s",
                "paint":{"line-width":2,"line-opacity":0.5,"line-color":"#ff0000"},
                "layout":{"line-join":"round","line-cap":"butt"}}]});
        let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        let pixels = renderer.render().unwrap();
        assert_eq!(pixels[(63 * 128 + 63) * 4 + 3], 128);
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[3] <= 128));
    }
}

/// Alpha channel of a 128 px view around the origin with one thin line layer.
fn thin_line_alpha(geometry: serde_json::Value, layout: serde_json::Value) -> Vec<u8> {
    use crate::{Renderer, View};
    let style = serde_json::json!({"version":8,
        "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},"geometry":geometry}}},
        "layers":[{"id":"line","type":"line","source":"s",
            "paint":{"line-width":2,"line-color":"#ff0000"},"layout":layout}]});
    let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
    let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
    renderer.render().unwrap().as_chunks::<4>().0.iter().map(|p| p[3]).collect()
}

#[test]
fn thin_offset_lines_are_drawn_beside_their_source() {
    use crate::{Renderer, View};
    // One pixel at zoom 3, and right of an eastward line is south.
    let row = |offset: f64, y: f64| {
        let style = serde_json::json!({"version":8,
            "sources":{"s":{"type":"geojson","data":{"type":"Feature","properties":{},"geometry":
                {"type":"LineString","coordinates":[[-20, 0], [20, 0]]}}}},
            "layers":[{"id":"line","type":"line","source":"s",
                "paint":{"line-width":2,"line-offset":offset}}]});
        let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
        let pixels = Renderer::new(&style.to_string(), view).unwrap().render().unwrap();
        pixels[((64.0 + y) as usize * 128 + 64) * 4 + 3]
    };
    for offset in [-6.0, 0.0, 6.0] {
        for y in -9..9 {
            let covered = (f64::from(y) + 0.5 - offset).abs() < 1.0;
            assert_eq!(row(offset, y.into()), if covered { 255 } else { 0 }, "offset {offset}, row {y}");
        }
    }
}

#[test]
fn joins_that_vary_by_feature_match_separate_layers() {
    use crate::{Renderer, View};
    use serde_json::json;
    // Each feature turns back sharply, so every join looks different. The first is the default join.
    let joins = ["miter", "round", "bevel"];
    let features: Vec<_> = (0..3usize)
        .map(|i| {
            let y = 3.5 - 3.0 * i as f64;
            json!({"type":"Feature","properties":{"i":i,"join":joins[i]},
                "geometry":{"type":"LineString","coordinates":[[-4, y], [3, y], [-3, y - 1.5]]}})
        })
        .collect();
    let draw = |layers: serde_json::Value| {
        let style = json!({"version":8,"layers":layers,
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}}});
        let view = View { center: [0., 0.], zoom: 3., tiled: false, ..View::tile(0, 0, 0, 128) };
        Renderer::new(&style.to_string(), view).unwrap().render().unwrap()
    };
    for paint in [
        json!({"line-width":1}),
        json!({"line-width":3}),
        json!({"line-width":2,"line-dasharray":[4, 1]}),
        json!({"line-width":3,"line-opacity":["-", 1, ["*", 0.2, ["get", "i"]]]}),
    ] {
        let varying = draw(json!([{"id":"l","type":"line","source":"s","paint":paint,
            "layout":{"line-join":["get", "join"]}}]));
        let separate = draw(
            (0..3)
                .map(|i| {
                    json!({"id":i.to_string(),"type":"line","source":"s","paint":paint,
                        "filter":["==", ["get", "i"], i],"layout":{"line-join":joins[i]}})
                })
                .collect(),
        );
        assert!(varying.iter().any(|&v| v != 0));
        assert!(varying == separate, "{paint}");
    }
}

#[test]
fn thin_closed_line_strings_keep_their_caps() {
    use serde_json::json;
    let ring = [[-3, -3], [3, -3], [3, 3], [-3, 3], [-3, -3]];
    let alpha = |ty: &str| {
        let coordinates = if ty == "Polygon" { json!([ring]) } else { json!(ring) };
        thin_line_alpha(json!({"type":ty,"coordinates":coordinates}), json!({"line-join":"miter","line-cap":"butt"}))
    };
    // The outer corner pixels at the start and end point, just outside the bottom-left vertex.
    let corner = |a: &[u8]| {
        let col = (0..128).find(|&x| a[64 * 128 + x] > 0).unwrap();
        let row = (0..128).rev().find(|&y| a[y * 128 + 64] > 0).unwrap();
        [(row, col), (row + 1, col), (row, col.saturating_sub(1))].iter().map(|&(y, x)| a[y * 128 + x]).max().unwrap()
    };
    let line = alpha("LineString");
    let polygon = alpha("Polygon");
    // A line string ends in two butt caps that leave the outer corner open, like the strip;
    // a polygon outline joins its last segment to its first.
    let top_right = |a: &[u8]| {
        let col = (0..128).rev().find(|&x| a[64 * 128 + x] > 0).unwrap();
        let row = (0..128).find(|&y| a[y * 128 + 64] > 0).unwrap();
        a[row * 128 + col]
    };
    assert!(top_right(&line) > 0 && top_right(&polygon) > 0);
    assert!(corner(&polygon) > corner(&line), "{} vs {}", corner(&polygon), corner(&line));
}

#[test]
fn degenerate_paths_do_not_poison_line_distances() {
    let mut b = Builder::default();
    b.clip = Some((0.25, 0.25));
    b.add_line(&[[1.0, 1.0]; 3], false, "miter", "round", 2.0, 1.0, 1.0);
    assert!(b.clips.is_empty() && b.line_scales.is_empty() && b.line_starts.is_empty());
    b.add_line(&[[1.0, 1.0], [8.0, 1.0]], false, "miter", "round", 2.0, 1.0, 1.0);
    assert_eq!(b.line_scales, [0.0]);
    assert_eq!(b.line_starts, [0]);
    assert!(!b.vertices.is_empty());
    assert_eq!(b.gradients.len(), b.vertices.len());
    assert!(b.gradients.iter().all(|&(uv_x, split)| uv_x == 0.0 && split == 1));
}

#[test]
fn consecutive_equal_clips_share_their_gradient_row() {
    let mut b = Builder::default();
    for (clip, split) in [((0., 1.), 1), ((0., 1.), 1), ((0.25, 0.75), 2), ((0.25, 0.75), 2), ((0., 1.), 3)] {
        let start = b.vertices.len();
        b.clip = Some(clip);
        b.add_line(&[[0., 0.], [120., 10.]], false, "miter", "butt", 2., 1., 1.);
        assert!(b.gradients[start..].iter().all(|&(_, row)| row == split));
        assert_eq!(b.clips[split as usize - 1], clip);
    }
    assert_eq!(b.clips.len(), 3);
    assert_eq!(b.line_scales.len(), 5);
}

#[test]
fn walked_distances_match_the_tessellated_strip() {
    let mut seed = 7u32;
    let mut random = move |n: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) % n
    };
    let (mut restarts, mut extra) = (0, 0);
    for round in 0..4000 {
        let polygon = round % 3 == 0;
        let size = [4, 40, 600, 4096, 40_000][round % 5];
        let mut path: Vec<P> = (0..2 + random(9)).map(|_| [random(size) as f64, random(size) as f64]).collect();
        if random(3) == 0 {
            let p = path[1];
            path.insert(1, p);
        }
        if polygon {
            path.push(path[0]);
        }
        let overscaling = [1.0, 2.0, 16.0, 32.0][random(4) as usize];
        let (join, cap) = (["miter", "bevel", "round"][random(3) as usize], ["butt", "round"][random(2) as usize]);
        let mut b = Builder::default();
        b.add_line(&path, polygon, join, cap, 2.0, 1.05, overscaling);
        let slice = b.as_slice();
        let mut expected: Vec<_> = (0..b.vertices.len()).map(|i| (b.vertices[i].pos, slice.linesofar(i))).collect();
        expected.dedup();
        let mut actual = Vec::new();
        tessellate::walk_distances(&path, polygon, overscaling, |p, distance| actual.push((p, distance)));
        actual.dedup();
        assert_eq!(actual, expected, "{path:?} {polygon} {join} {cap} {overscaling}");
        restarts += actual.array_windows().filter(|[a, b]| b.1 < a.1).count();
        extra += usize::from(actual.len() > path.len());
    }
    assert!(restarts > 100 && extra > 100, "{restarts} {extra}");
}

#[test]
fn large_line_metrics_linesofar_spills_to_exact_f64_table() {
    let mut b = Builder::default();
    // First path has small inline distances; second spills past the 29-bit inline half-distance.
    b.add_line(&[[0.0, 0.0], [100.0, 0.0]], false, "miter", "butt", 2.0, 1.0, 1.0);
    let first_len = b.vertices.len();
    assert!(b.linesofar_f64.is_empty());
    assert!(b.gradients.is_empty());
    b.clip = Some((0.5, 0.500_001));
    b.line_length = 4.0e9; // scaled_distance * line_length ~= 2e9 > 2^30
    b.add_line(&[[0.0, 10.0], [100.0, 10.0]], false, "miter", "butt", 2.0, 1.0, 1.0);
    assert_eq!(b.linesofar_f64.len(), b.vertices.len());
    assert_eq!(b.gradients.len(), b.vertices.len());
    let slice = b.as_slice();
    assert_eq!(slice.linesofar(0), 0.0);
    assert_eq!(slice.linesofar(first_len - 1), 100.0);
    assert_eq!(slice.gradient(0), (0.0, 0));
    assert_eq!(slice.linesofar(first_len), 2.0e9);
    assert_eq!(slice.gradient(first_len).1, 1);
}

#[test]
fn degenerate_gradient_coordinates_sample_the_clip_start() {
    for nearest in [false, true] {
        let gradient = Gradient { width: 2, rows: vec![vec![[255, 0, 0, 255], [0, 0, 255, 255]]], nearest };
        assert_eq!(gradient.sample(f32::NAN, 1), [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(gradient.sample(f32::MAX, 1), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(gradient.sample(0.5, 1), if nearest { [0.0, 0.0, 1.0, 1.0] } else { [0.5, 0.0, 0.5, 1.0] });
    }
}

#[cfg(simd)]
#[test]
fn four_lane_line_samples_match_clip_and_repeat_boundaries() {
    use crate::render::{v128::f32x4, x4};
    let k = x4::K::new();
    for nearest in [false, true] {
        let gradient = Gradient { width: 2, rows: vec![vec![[255, 0, 0, 255], [0, 0, 255, 255]]], nearest };
        for u in [f32x4(f32::NAN, -1., 0., f32::MAX), f32x4(0.5f32.next_down(), 0.5, 0.5f32.next_up(), 1.)] {
            for split in [0, 1, 2] {
                let actual = gradient.sample4(u, split, &k).map(x4::lanes);
                let expected = x4::lanes(u).map(|v| gradient.sample(v, split));
                for i in 0..4 {
                    assert_eq!(actual[i], expected.map(|c| c[i]));
                }
            }
        }
    }
    for round in [false, true] {
        let dash = make_dash(&[1.2, 2.8], round);
        let up = f32x4(-1.25, -0.23, 0.86, 1.0);
        for phase in [f32x4(-0.001, 0., 0.999, 1.001), f32x4(-1e12, 0.21, 4e6, 1e24)] {
            let actual = x4::lanes(dash.sample4(phase, up, &k));
            let expected =
                std::array::from_fn(|i| dash.sample(x4::lanes(phase)[i], dash.n as f32 * (1. - x4::lanes(up)[i])));
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn triangle_fans_reset_between_paths() {
    let mut b = Builder::default();
    for path in [&[false, true, true, true, false][..], &[], &[true, false, false]] {
        b.line_starts.push(b.vertices.len() as u32);
        for &up in path {
            b.add_half_vertex([0.0; 2], 0.0, 0.0, 0.0, 0.0, true, up);
        }
    }
    assert_eq!(b.as_slice().triangles().collect::<Vec<_>>(), [[0, 2, 1], [0, 3, 2], [0, 4, 3], [6, 7, 5]]);
}

fn projected_line_fixture(
    paths: Vec<Vec<[i32; 2]>>,
) -> (crate::style::Style, crate::mvt::Layer, crate::tile::Transform, crate::tile::RenderTile) {
    use crate::projection::test_crs::{WGS84, projected};
    use crate::reproject::{ProjectedView, Warp};
    use crate::tile::{RenderTile, TileId, Transform};
    let style = crate::style::Style::parse(serde_json::json!({
        "version":8, "sources":{"s":{"type":"vector"}},
        "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
            "paint":{"line-width":2,"line-opacity":0.5}}]
    }));
    let roads = crate::mvt::Layer {
        name: "roads".into(),
        extent: 8192,
        features: vec![crate::mvt::Feature {
            id: None,
            ty: GeomType::LineString,
            properties: crate::expression::Properties::Object(Default::default()),
            geometry: crate::mvt::Geometry::from_paths(paths),
        }],
    };
    let laea = projected(
        "Lambert Azimuthal Equal Area",
        WGS84,
        &[("Latitude of natural origin", 52.), ("Longitude of natural origin", 10.)],
    );
    let view = ProjectedView::fit(&laea, [-50_000., -50_000., 50_000., 50_000.], 512, 1., 0);
    let (warp, _) = Warp::new(&view).unwrap();
    let transform = Transform::new([10., 52.], 9., 0., 512., 512., 1.).reprojected(std::rc::Rc::new(warp));
    let tile = RenderTile { canonical: TileId { z: 9, x: 270, y: 169 }, overscaled_z: 9, wrap: 0 };
    (style, roads, transform, tile)
}

#[test]
fn projected_raw_line_preserves_curvature() {
    let (style, roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
    let images = crate::sprite::ImageMap::default();
    let ctx = Ctx::new(&transform, &images);
    assert!(ctx.smooth_tile(&tile) && !ctx.flat_tile(&tile));
    let q = ctx.tile_screen_quad(&tile).expect("certified quadratic");
    let buckets = Default::default();
    let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
    let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
    let mut target = Target::new(512, 512);
    draw(
        &mut target,
        &style.layers[0],
        &ctx,
        std::slice::from_ref(&tf),
        (9, 22.),
        None,
        None,
        #[cfg(feature = "scene-capture")]
        None,
    );
    let key = crate::render::BucketKey::geometry(&style.layers[0], &ctx, &tf.tile);
    let bucket = tf.cached_bucket::<LineBucket>(key).unwrap();
    let geom = bucket.geom.borrow();
    let LineGeom::Raw(raw) = &*geom else { panic!("expected fast path") };
    let [a, m, b] = [0., 4096., 8192.].map(|x| q.eval([x, 4096.]));
    assert!(target.px[m[1] as usize * 512 + m[0] as usize][3] > 0);
    assert!(((a[1] + b[1]) * 0.5 - m[1]).abs() > super::super::BEND_PX);
    assert!(raw.paths(raw.lines[0], &mut Vec::new()).any(|path| path.contains(&[4096., 4096.])));
}

#[test]
fn known_empty_lines_skip_setup_without_starting_a_filter_pass() {
    let (_, mut roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
    let class = crate::expression::Value::from_json(&serde_json::json!({"class":"road"}));
    let crate::expression::Value::Object(class) = class else { unreachable!() };
    roads.features[0].properties = crate::expression::Properties::Object(class);
    let layer = |id: &str, class: &str, opacity: f64| {
        serde_json::json!({"id":id,"type":"line","source":"s","source-layer":"roads",
            "filter":["==",["get","class"],class],"paint":{"line-width":2,"line-opacity":opacity}})
    };
    let style = crate::style::Style::parse(serde_json::json!({
        "version":8, "sources":{"s":{"type":"vector"}},
        "layers":[layer("rail", "rail", 0.), layer("road", "road", 1.), layer("path", "path", 1.)]
    }));
    let [rail, road, path] = &style.layers[..] else { unreachable!() };
    let images = crate::sprite::ImageMap::default();
    let ctx = Ctx::new(&transform, &images);
    let buckets = Default::default();
    let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
    let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
    let mut target = Target::new(512, 512);
    let mut draw = |layer| {
        draw(
            &mut target,
            layer,
            &ctx,
            std::slice::from_ref(&tf),
            (9, 22.),
            None,
            None,
            #[cfg(feature = "scene-capture")]
            None,
        )
    };
    let cached = |layer| tf.cached_geometry::<LineBucket>(layer, &ctx, 0.0, false);

    // Nothing is known yet, and a transparent layer does not find out.
    draw(rail);
    assert!(ctx.filter_matches.borrow().is_empty());
    assert!(!ctx.known_empty(rail, tf.tile) && cached(rail).is_none());

    // One pass answers for the whole group.
    draw(road);
    assert_eq!(ctx.filter_matches.borrow().len(), 1);
    assert!(!ctx.known_empty(road, tf.tile) && !cached(road).unwrap().is_empty());
    assert!(ctx.known_empty(rail, tf.tile) && ctx.known_empty(path, tf.tile));

    // An empty bucket for the transparent layer shows that it returned before reading paint.
    draw(rail);
    draw(path);
    assert!(cached(rail).unwrap().is_empty() && cached(path).unwrap().is_empty());
    assert_eq!(ctx.filter_matches.borrow().len(), 1);
}

#[test]
fn projected_dashes_restart_between_paths_and_features() {
    let a = vec![[0, 4096], [3200, 4096]];
    let b = vec![[3200, 4096], [8192, 4096]];
    let c = vec![[0, 5200], [4096, 5400], [8192, 5200]];
    let (_, roads, transform, tile) = projected_line_fixture(vec![a.clone(), b.clone()]);
    let style = crate::style::Style::parse(serde_json::json!({
        "version":8, "sources":{"s":{"type":"vector"}},
        "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
            "paint":{"line-width":5,"line-dasharray":[2,1]}}]
    }));
    let images = crate::sprite::ImageMap::default();
    let ctx = Ctx::new(&transform, &images);
    let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
    let draw = |target: &mut Target, roads: &crate::mvt::Layer| {
        let tiles = [TileFeatures { tile, layer: roads, mask: &mask, buckets: None }];
        draw(
            target,
            &style.layers[0],
            &ctx,
            &tiles,
            (9, 22.),
            None,
            None,
            #[cfg(feature = "scene-capture")]
            None,
        );
    };
    let mut combined = roads.clone();
    let mut single = roads;
    single.features[0].geometry = crate::mvt::Geometry::from_paths(vec![c.clone()]);
    combined.features.push(single.features[0].clone());
    let mut actual = Target::new(512, 512);
    draw(&mut actual, &combined);
    let mut expected = Target::new(512, 512);
    for path in [a, b, c] {
        single.features[0].geometry = crate::mvt::Geometry::from_paths(vec![path]);
        draw(&mut expected, &single);
    }
    assert!(expected.px.iter().any(|p| p[3] != 0));
    assert!(actual.px == expected.px);
}

#[test]
fn projected_thin_dashes_survive_bucket_tessellation() {
    let (_, roads, transform, tile) = projected_line_fixture(vec![
        vec![[-128, 4000], [3200, 4096], [3200, 4096], [8320, 4200]],
        vec![[1000, 4900], [4000, 4750], [6200, 4900]],
    ]);
    let images = crate::sprite::ImageMap::default();
    let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
    for dash in [[3, 2], [3, 0]] {
        let style = crate::style::Style::parse(serde_json::json!({
            "version":8, "sources":{"s":{"type":"vector"}},
            "layers":[{"id":"l","type":"line","source":"s","source-layer":"roads",
                "paint":{"line-width":2,"line-opacity":0.5,"line-dasharray":dash}}]
        }));
        let layer = &style.layers[0];
        let ctx = Ctx::new(&transform, &images);
        let buckets = Default::default();
        let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) };
        let draw = || {
            let mut target = Target::new(512, 512);
            draw(
                &mut target,
                layer,
                &ctx,
                std::slice::from_ref(&tf),
                (9, 22.),
                None,
                None,
                #[cfg(feature = "scene-capture")]
                None,
            );
            target.px
        };
        let raw = draw();
        assert!(raw.iter().any(|p| p[3] != 0));
        let bucket = cached_lines(layer, &ctx, &tf).unwrap();
        assert!(matches!(*bucket.geom.borrow(), LineGeom::Raw(_)));
        bucket.ensure_tessellated(layer, &ctx, &tile);
        assert!(draw() == raw, "dasharray {dash:?}");
    }
}

#[test]
fn projected_thin_dashes_fall_back_before_blending_any_path() {
    let (style, roads, transform, tile) = projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]]]);
    let images = crate::sprite::ImageMap::default();
    let ctx = Ctx::new(&transform, &images);
    let mut target = Target::new(512, 512);
    let style = LineStyle::new(&style.layers[0], &ctx, target.counting_fragments());
    let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
    let tf = TileFeatures { tile, layer: &roads, mask: &mask, buckets: None };
    let paint = style.paint(None, &tile).unwrap();
    let line = LineTile::new(&style, &tf, (target.clip, None), Some(paint), &mut vec![]);
    let painter = style.thin_painter(paint, line.thin_layout.unwrap(), false, &tile, target.clip).unwrap();
    let texture = make_dash(&[3., 2.], false);
    let dash = style.projected_dash(&texture, paint.width);
    assert!(dash.is_some());
    let mut scratch = LineScratch::default();
    let mut draw = |target: &mut Target, paths: &[[P; 2]]| {
        line.draw_quad_paths(
            &painter,
            target,
            |p| line.quad.unwrap().eval(p),
            paths.iter().map(|p| p.iter().copied()),
            false,
            dash,
            &mut scratch.segments,
            &mut scratch.vertices,
        )
    };
    let valid = [[0., 4096.], [8192., 4096.]];
    let outside = [[4096., 5200.], [EXTENT * 2., 5200.]];
    assert!(!draw(&mut target, &[outside]));
    assert!(!draw(&mut target, &[valid, outside]));
    assert!(target.px.iter().all(|p| p[3] == 0));
    assert!(draw(&mut target, &[valid]));
    assert!(target.px.iter().any(|p| p[3] != 0));
}

#[test]
fn projected_multipath_fallback_blends_only_once() {
    let (style, roads, transform, tile) =
        projected_line_fixture(vec![vec![[0, 4096], [8192, 4096]], vec![[0, 8192], [8192, 8192]]]);
    let images = crate::sprite::ImageMap::default();
    let mask = raster::Mask::from_quad(512, 512, [[0., 0.], [512., 0.], [512., 512.], [0., 512.]]);
    let draw = |quad: Option<super::super::TileScreenQuad>| {
        let ctx = Ctx::new(&transform, &images);
        ctx.smooth_tiles.borrow_mut().insert(tile, (super::super::TileSmooth::Smooth, quad));
        let buckets = Default::default();
        let tiles = [TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) }];
        let mut target = Target::new(512, 512);
        draw(
            &mut target,
            &style.layers[0],
            &ctx,
            &tiles,
            (9, 22.),
            None,
            None,
            #[cfg(feature = "scene-capture")]
            None,
        );
        target.px
    };
    // A quadratic whose second path overflows inside the buffer.
    let overflowing = super::super::TileScreenQuad {
        c0: [16., 16.],
        cu: [18., 0.],
        cv: [0., f64::MAX],
        cvv: [0., f64::MAX],
        cuu: [0.; 2],
        cuv: [0.; 2],
        linear: None,
        conformal: None,
    };
    let exact = draw(None);
    assert!(exact.iter().any(|p| (127..=128).contains(&p[3])));
    assert!(draw(Some(overflowing)) == exact);
}

/// An orthographic view of the whole earth from 0°, 0°, and the tile that covers it.
fn world_fixture(
    paths: Vec<Vec<[i32; 2]>>,
    paint: serde_json::Value,
) -> (crate::style::Style, crate::mvt::Layer, crate::tile::Transform, crate::tile::RenderTile) {
    let (_, roads, ..) = projected_line_fixture(paths);
    let style = crate::style::Style::parse(serde_json::json!({
        "version": 8,
        "sources": {"s": {"type": "vector"}},
        "layers": [{"id": "l", "type": "line", "source": "s", "source-layer": roads.name,
            "layout": {"line-cap": "round", "line-join": "round"}, "paint": paint}]
    }));
    let crs = crate::projection::test_crs::projected("Orthographic", crate::projection::test_crs::WGS84, &[]);
    let r = 6_378_137.0 * 1.02;
    let view = crate::reproject::ProjectedView::fit(&crs, [-r, -r, r, r], 256, 1., 0);
    let (warp, _) = crate::reproject::Warp::new(&view).unwrap();
    let transform = crate::tile::Transform::new([0., 0.], 0., 0., 256., 256., 1.).reprojected(std::rc::Rc::new(warp));
    (
        style,
        roads,
        transform,
        crate::tile::RenderTile { canonical: crate::tile::TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 },
    )
}

fn draw_world(paths: Vec<Vec<[i32; 2]>>, ty: GeomType, draws: usize) -> Vec<[u8; 4]> {
    let paint = serde_json::json!({"line-width": 3, "line-color": "#000", "line-opacity": 0.5});
    let (style, mut roads, transform, tile) = world_fixture(paths, paint);
    roads.features[0].ty = ty;
    let images = crate::sprite::ImageMap::default();
    let ctx = Ctx::new(&transform, &images);
    let mask = raster::Mask::from_quad(256, 256, [[0., 0.], [256., 0.], [256., 256.], [0., 256.]]);
    let buckets = Default::default();
    let tiles = [TileFeatures { tile, layer: &roads, mask: &mask, buckets: Some(&buckets) }];
    let mut px = Vec::new();
    for _ in 0..draws {
        let mut target = Target::new(256, 256);
        draw(
            &mut target,
            &style.layers[0],
            &ctx,
            &tiles,
            (0, 22.),
            None,
            None,
            #[cfg(feature = "scene-capture")]
            None,
        );
        px = target.px.data;
    }
    px
}

#[test]
fn projected_thin_lines_end_flat_at_the_horizon() {
    // The equator, all the way around: only its near half shows.
    let px = draw_world(vec![vec![[0, 4096], [8192, 4096]]], GeomType::LineString, 1);
    let alpha = |x: usize, y: usize| px[y * 256 + x][3];
    assert!((126..=129).contains(&alpha(128, 128)));
    // The earth's radius is 125.5 px. A round cap would reach past it.
    assert!(alpha(4, 128) > 0);
    assert_eq!([alpha(1, 128), alpha(254, 128)], [0, 0]);
    // Nothing is painted twice.
    assert!(px.iter().all(|p| p[3] <= 129));
}

#[test]
fn projected_thin_rings_cut_by_the_horizon_join_at_their_first_point() {
    // From 0° east past the horizon and back, starting and ending in view.
    let ring = vec![[4096, 3500], [7500, 3500], [7500, 4700], [4096, 4700], [4096, 3500]];
    let mut turned = ring[1..].to_vec();
    turned.push(ring[1]);
    let a = draw_world(vec![ring], GeomType::Polygon, 1);
    let b = draw_world(vec![turned], GeomType::Polygon, 1);
    assert!(a.iter().any(|p| p[3] > 0));
    assert!(a.iter().all(|p| p[3] <= 129));
    assert!(a.iter().zip(&b).all(|(p, q)| p[3].abs_diff(q[3]) <= 1));
}

#[test]
fn projected_thin_lines_draw_the_same_from_kept_coordinates() {
    let line = vec![vec![[3000, 2500], [5000, 3500], [4500, 5500], [8000, 5000]]];
    assert!(draw_world(line.clone(), GeomType::LineString, 1) == draw_world(line, GeomType::LineString, 3));
}

#[test]
fn filtered_lines_keep_the_first_drawable_row_and_each_paths_clip() {
    use crate::{expression as ex, mvt};
    use serde_json::json;
    let style = crate::style::Style::parse(json!({"layers":[
        {"id":"l","type":"line","source":"s","filter":["has","road"]}
    ]}));
    let layer = &style.layers[0];
    let groups = super::super::bucket_inputs(&style.layers);
    let images = crate::sprite::ImageMap::default();
    let transform = crate::tile::Transform::new([0., 0.], 0., 0., 512., 512., 1.);
    let ctx = Ctx::new(&transform, &images).with_bucket_inputs(&groups, false);
    for clipped in [false, true] {
        let features = (0..4)
            .map(|i| {
                let mut props = if i == 0 { json!({}) } else { json!({"road":true}) };
                // A rejected clip must not prevent raw storage. A later selected
                // clip must survive even when the first drawn path has none.
                if i == 0 || (clipped && i == 3) {
                    props[crate::geojson::CLIP_START] = json!(0.25);
                    props[crate::geojson::CLIP_END] = json!(0.75);
                }
                let ex::Value::Object(props) = ex::Value::from_json(&props) else { unreachable!() };
                let path = if i == 1 { vec![[0, 0]] } else { vec![[0, i], [1000, i]] };
                mvt::Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: ex::Properties::Object(props),
                    geometry: mvt::Geometry::from_paths(vec![path]),
                }
            })
            .collect();
        let roads = mvt::Layer { name: "roads".into(), extent: 4096, features };
        let mut tile = super::super::dummy_tile();
        tile.wrap = i32::from(clipped);
        let tf = TileFeatures { tile, layer: &roads, mask: &raster::Mask::empty(), buckets: None };
        for raw in [true, false] {
            let bucket = LineBucket::new(layer, &ctx, &tf, raw);
            assert_eq!(bucket.features.len(), 1);
            assert_eq!(bucket.features[0].index, 2);
            let geom = bucket.geom.borrow();
            assert_eq!(geom.lines().len(), 2);
            assert!(geom.lines().iter().all(|line| line.feature_index() == 0));
            assert_eq!(matches!(&*geom, LineGeom::Raw(_)), raw && !clipped);
            if clipped {
                let LineGeom::Tessellated(tess) = &*geom else { unreachable!() };
                assert_eq!(tess.clips, [(0.25, 0.75)]);
            }
        }
    }
}

#[test]
fn flat_line_bucket_keeps_per_feature_slices_and_skips_degenerate_lines() {
    let doc = crate::style::Style::parse(serde_json::json!({
        "version": 8,
        "sources": { "s": { "type": "vector" } },
        "layers": [{ "id": "l", "type": "line", "source": "s", "source-layer": "roads" }]
    }));
    let mvt_layer = crate::mvt::Layer {
        name: "roads".into(),
        extent: 4096,
        features: vec![
            crate::mvt::Feature {
                id: None,
                ty: GeomType::LineString,
                properties: crate::expression::Properties::Object(Default::default()),
                geometry: crate::mvt::Geometry::from_paths(vec![vec![[0, 0], [0, 0], [1000, 0], [1000, 0]]]),
            },
            crate::mvt::Feature {
                id: None,
                ty: GeomType::LineString,
                properties: crate::expression::Properties::Object(Default::default()),
                geometry: crate::mvt::Geometry::from_paths(vec![vec![[500, 500]]]),
            },
            crate::mvt::Feature {
                id: None,
                ty: GeomType::LineString,
                properties: crate::expression::Properties::Object(Default::default()),
                geometry: crate::mvt::Geometry::from_paths(vec![
                    vec![[0, 100], [1000, 100]],
                    vec![[0, 200], [1000, 200]],
                ]),
            },
        ],
    };
    let tile =
        crate::tile::RenderTile { canonical: crate::tile::TileId { z: 0, x: 0, y: 0 }, overscaled_z: 0, wrap: 0 };
    let transform = crate::tile::Transform::new([0.0, 0.0], 0.0, 0.0, 512.0, 512.0, 1.0);
    let images = crate::sprite::ImageMap::default();
    let ctx = Ctx::new(&transform, &images);
    let tf = TileFeatures { tile, layer: &mvt_layer, mask: &raster::Mask::empty(), buckets: None };
    let bucket = LineBucket::new(&doc.layers[0], &ctx, &tf, false);
    let geom = bucket.geom.borrow();
    let LineGeom::Tessellated(tess) = &*geom else { panic!("expected tessellated bucket") };
    assert_eq!(tess.lines.len(), 2);
    assert_eq!(tess.lines[0].feature, 0);
    assert_eq!(tess.lines[1].feature, 2);
    let first = tess.slice(tess.lines[0]);
    let second = tess.slice(tess.lines[1]);
    assert_eq!(first.line_starts, &[0]);
    assert_eq!(second.line_starts.len(), 2);
    assert_eq!(second.line_starts[0], 0);
    assert!(second.line_starts[1] > 0 && (second.line_starts[1] as usize) < second.vertices.len());
    assert_eq!(first.vertices.len() + second.vertices.len(), tess.vertices.len());
    assert_eq!(offset_distances(second, true).len(), second.vertices.len());

    // Verify lazy promotion from `Raw` produces identical tessellated geometry.
    let raw_bucket = LineBucket::new(&doc.layers[0], &ctx, &tf, true);
    assert!(matches!(&*raw_bucket.geom.borrow(), LineGeom::Raw(_)));
    raw_bucket.ensure_tessellated(&doc.layers[0], &ctx, &tf.tile);
    let raw_geom = raw_bucket.geom.borrow();
    let LineGeom::Tessellated(promoted) = &*raw_geom else { panic!("expected promoted tessellated bucket") };
    assert_eq!(promoted.lines.len(), tess.lines.len());
    assert_eq!(promoted.line_starts, tess.line_starts);
    assert_eq!(promoted.line_scales, tess.line_scales);
    assert_eq!(std::mem::size_of::<tessellate::Vertex>(), 24);
    assert!(tess.gradients.is_empty());
    assert!(tess.linesofar_f64.is_empty());
    assert_eq!(promoted.vertices.len(), tess.vertices.len());
    for (fl_p, fl_t) in promoted.lines.iter().zip(&tess.lines) {
        let sp = promoted.slice(*fl_p);
        let st = tess.slice(*fl_t);
        assert_eq!(sp.vertices.len(), st.vertices.len());
        for i in 0..sp.vertices.len() {
            let (a, b) = (sp.vertices[i], st.vertices[i]);
            assert_eq!(a.pos, b.pos);
            assert_eq!(a.extrude, b.extrude);
            assert_eq!(a.offset, b.offset);
            assert_eq!(a.round(), b.round());
            assert_eq!(a.up(), b.up());
            assert_eq!(sp.linesofar(i), st.linesofar(i));
        }
    }
}

#[test]
fn dashes_restart_at_tile_edges() {
    // A straight line through the tile, starting in either buffer: the tile edges (x = 0 and
    // x = EXTENT) are at whole repeats, up to interpolating across the edge between points.
    for start in [-100.0, -37.0] {
        let points: Vec<(P, P, f64)> =
            (0..=100).map(|i| start + i as f64 * 100.0).map(|x| ([x, 10.0], [x, 0.0], x - start)).collect();
        let out = edge_anchored(&points, &[0], 0.03);
        let at = |x: f64| {
            let i = points.iter().position(|p| p.0[0] >= x).unwrap();
            let (a, b) = (points[i - 1].0[0], points[i].0[0]);
            out[i - 1] + (out[i] - out[i - 1]) * (x - a) / (b - a)
        };
        for edge in [0.0, EXTENT] {
            let x = at(edge);
            assert!((x - x.round()).abs() < 1e-3, "{start} {edge} {x}");
        }
    }
}
#[test]
fn dash_neighbors_match_float_sampling_at_large_phases() {
    let mut dash = make_dash(&[2., 1.], false);
    // Compare with wrapping each texel separately after adding one in float space.
    dash.rows[0] = std::array::from_fn(|i| i as u8);
    let width = LINE_ATLAS_WIDTH as f32;
    let limit = (1 << f32::MANTISSA_DIGITS) as f32 / width;
    for u in [0.1, 1.25, limit.next_down(), limit, limit.next_up(), 2. * limit, 1e12, 1e24] {
        for phase in [u, -u] {
            let tx = phase * width - 0.5;
            let x = tx.floor();
            let f = tx - x;
            let texel = |x: f32| (x as i64).rem_euclid(LINE_ATLAS_WIDTH as i64) as f32;
            let expected = (texel(x) * (1. - f) + texel(x + 1.) * f) / 255.;
            assert_eq!(dash.sample(phase, 0.), expected);
        }
    }
}

#[test]
fn flat_dash_spans_match_stable_sampling_at_joins_and_restarts() {
    use crate::render::line_segment::{Cap, DashPaint, Join, PathPainter, Scratch, Shift, ThinLayout};

    // Axis-aligned steps are exact in f32. The stable pan path computes
    // both endpoint distances at every pixel and serves as a reference.
    let layout = ThinLayout { cap: Cap::Butt, join: Join::Miter, miter_limit: 2., round_limit: 1.05 };
    for round in [false, true] {
        let texture = make_dash(&[2., 1.], round);
        let dash = DashPaint { texture: &texture, gamma: 0.15, scale: 1. / 6. };
        let draw = |stable| {
            let mut target = Target::new(64, 32);
            let color = [0.5, 0., 0., 0.5];
            let painter = PathPainter::new([5, 0, 60, 32], layout, color, 1.5, 1., Shift::default(), stable);
            let mut scratch = Scratch::default();
            scratch.push_dash([1.5, 4.5], 0.);
            scratch.push_dash([49.5, 4.5], 48.);
            scratch.push_dash([49.5, 24.5], 68.);
            scratch.push_dash([49.5, 24.5], 0.);
            scratch.push_dash([1.5, 24.5], 48.);
            painter.draw_path(&mut target, None, false, &mut scratch, Some(dash));
            target.px
        };
        let expected = draw(true);
        assert!(expected.iter().any(|p| p[3] != 0));
        assert_eq!(draw(false), expected);
    }
}

#[test]
fn dash_first_row_interpolates_across_the_repeat_boundary() {
    for round in [false, true] {
        let dash = make_dash(&[2., 1.], round);
        let width = LINE_ATLAS_WIDTH as f32;
        let row = &dash.rows[0];
        let seam = (row[LINE_ATLAS_WIDTH - 1] as f32 + row[0] as f32) * 0.5 / 255.;
        assert!(dash.sample(0., f32::NAN).is_nan());
        assert_eq!(dash.sample(0., -1.), seam);
        if round {
            let mid = (row[0] as f32 + dash.rows[1][0] as f32) * 0.5 / 255.;
            assert_eq!(dash.sample(0.5 / width, 0.5), mid);
        }
        for period in [-1., 0., 1.] {
            assert_eq!(dash.sample(period, -0.), seam);
            assert_eq!(dash.sample(period + 0.5 / width, 0.), row[0] as f32 / 255.);
            assert_eq!(dash.sample(period - 0.5 / width, 0.), row[LINE_ATLAS_WIDTH - 1] as f32 / 255.);
        }
    }
}

#[test]
fn zero_length_gaps_and_dashes_coalesce_adjacent_runs() {
    let dash = make_dash(&[1., 0., 2., 1., 0., 2.], false);
    let merged = make_dash(&[3., 3.], false);
    assert_eq!(dash.length, merged.length);
    assert_eq!(dash.rows, merged.rows);
}

#[test]
fn gapless_dash_requires_full_coverage() {
    let dash = make_dash(&[2.0, 0.0], false);
    let gamma = 1.0 / dash.length as f32;
    assert!(dash.is_solid(gamma, 1.0));
    assert!(!dash.is_solid(gamma, 0.5));
    assert!(!dash.is_solid(gamma, 0.0));
    assert!(raster::smoothstep(-0.5, 1.5, dash.sample(0.25, 0.0)) < 1.0);
    assert!(!make_dash(&[2.0, 1.0], false).is_solid(gamma, 4.0));
    assert!(!make_dash(&[2.0, 0.0], true).is_solid(gamma, 4.0));
    assert!(!make_dash(&[0.0, 0.0], false).is_solid(gamma, 4.0));
}

#[test]
fn offscreen_endpoints_and_centerlines_can_still_cover_the_view() {
    use crate::{Renderer, View};
    use serde_json::json;

    // Keep both widths above the thin-line threshold to exercise the triangle path.
    let visible = |line: [[i32; 2]; 2], width: i32, shift: i32| {
        let style = json!({
            "version": 8,
            "sources": {"g": {"type": "geojson", "data": {
                "type": "Feature", "properties": {},
                "geometry": {"type": "LineString", "coordinates": line}
            }}},
            "layers": [{"id": "road", "source": "g", "type": "line", "paint": {
                "line-width": width, "line-translate": [shift, 0]
            }}]
        });
        let view = View { width: 64, height: 64, tiled: false, ..View::tile(0, 0, 0, 512) };
        let mut renderer = Renderer::new(&style.to_string(), view).unwrap();
        renderer.render().unwrap().as_chunks::<4>().0.iter().any(|p| p[3] != 0)
    };
    assert!(visible([[-60, 0], [60, 0]], 10, 0));
    // 28 degrees east is about eight pixels beyond the right edge.
    let east = [[28, -10], [28, 10]];
    assert!(!visible(east, 10, 0));
    assert!(visible(east, 20, 0));
    assert!(visible(east, 10, -12));
}

#[test]
fn line_plan_matches_scalar_paint_across_zooms_and_shared_layouts() {
    use crate::{Renderer, View};
    use serde_json::json;
    let features: Vec<_> = (0..16)
        .map(|i| {
            let y = 1.0 + f64::from(i);
            let w = if i == 3 { json!("bad") } else { json!(i % 3 + 1) };
            json!({"type":"Feature","properties":{"w":w,"kind":i%2},
            "geometry":{"type":"LineString","coordinates":[[1,y],[24,y]]}})
        })
        .collect();
    let style = json!({"version":8,
    "sources":{"g":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
    "layers":[
        {"id":"casing","source":"g","type":"line","paint":{
            "line-width":["interpolate",["linear"],["zoom"],2,["number",["get","w"]],3,6],
            "line-color":["match",["get","kind"],1,"red","blue"]
        }},
        {"id":"stroke","source":"g","type":"line","paint":{
            "line-width":["number",["get","w"]],
            "line-opacity":["match",["get","kind"],1,0.009,0.01],
            "line-color":"white"
        }},
        {"id":"ramp","source":"g","type":"line","paint":{
            "line-offset":["number",["get","w"]],
            "line-color":["interpolate",["linear"],["zoom"],2,"orange",3,"purple"]
        }}
    ]})
    .to_string();
    let view = |zoom| View { center: [12., 8.], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
    let mut optimized = Renderer::new(&style, view(2.)).unwrap();
    let mut at_z2 = None;
    for z in [2., 2.75, 2.25, 2.] {
        optimized.set_view(view(z));
        let actual = optimized.render().unwrap();
        assert!(actual.iter().any(|&v| v != 0));
        if z == 2. {
            if let Some(prev) = &at_z2 {
                assert_eq!(&actual, prev);
            } else {
                at_z2 = Some(actual);
            }
        }
        assert!((0..3).all(|i| optimized.style.layers[i].line_plan.get().is_some()));
    }
}

#[test]
fn shared_line_properties_match_per_feature_evaluation() {
    use crate::{Renderer, View};
    // Keep the same bucket across fractional zooms. The dash period uses the integer
    // zoom's width while the stroke itself uses the current camera zoom.
    let mut style = serde_json::json!({
        "version": 8,
        "sources": {"g": {"type": "geojson", "data": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"join": "round", "w": 3}, "geometry": {"type": "LineString", "coordinates": [[-9,1],[0,4],[9,1]]}},
            {"type": "Feature", "properties": {"join": "round", "w": 3}, "geometry": {"type": "LineString", "coordinates": [[-9,-4],[0,-1],[9,-4]]}}
        ]}}},
        "layers": [{"id": "l", "source": "g", "type": "line", "layout": {"line-join": "round"},
            "paint": {"line-color": "#0088ff", "line-dasharray": [3, 2],
                "line-width": ["interpolate", ["linear"], ["zoom"], 2, 3, 3, 11]}}]
    });
    let view = |zoom| View { center: [0.0, 0.0], zoom, tiled: false, ..View::tile(0, 0, 0, 256) };
    let mut shared = Renderer::new(&style.to_string(), view(2.0)).unwrap();
    style["layers"][0]["layout"]["line-join"] = serde_json::json!(["get", "join"]);
    style["layers"][0]["paint"]["line-width"][4] = serde_json::json!(["number", ["get", "w"]]);
    style["layers"][0]["paint"]["line-dasharray"] =
        serde_json::json!(["case", ["has", "w"], ["literal", [3, 2]], ["literal", [2, 3]]]);
    let dynamic = style.to_string();
    let mut previous = None;
    for zoom in [2.0, 2.75, 2.25, 2.0] {
        let mut reference = Renderer::new(&dynamic, view(zoom)).unwrap();
        assert!(!reference.style.layers[0].paint(crate::expression::style::Paint::LineWidth).is_feature_constant());
        assert!(!reference.style.layers[0].paint(crate::expression::style::Paint::LineDasharray).is_feature_constant());
        shared.set_view(view(zoom));
        let rgba = shared.render().unwrap();
        assert!(rgba.iter().any(|&v| v != 0));
        assert!(rgba == reference.render().unwrap(), "zoom {zoom}");
        assert!(previous.as_ref() != Some(&rgba));
        previous = Some(rgba);
    }
}

#[test]
fn packed_path_restores_nonzero_feature_ranges() {
    let mut points: Vec<P> = (0..128).map(|x| [x as f64, 27.]).collect();
    points[41][0] = -32768.;
    points[72][1] = 374.25;
    let raw = RawLines {
        points: TilePoints::new(points.clone(), Some(points.iter().copied().collect())),
        path_starts: vec![0, 0, 10, 41],
        ..Default::default()
    };
    let mut scratch = vec![[98., 192.]];
    for fl in [
        FeatureLines::new(1, false, 40..128, 1..4, UNBOUNDED_I16),
        FeatureLines::new(0, false, 0..40, 0..1, UNBOUNDED_I16),
    ] {
        let paths = raw.paths(fl, &mut scratch);
        assert_eq!(paths.clone().count(), raw.ranges(fl).count());
        for (path, range) in paths.zip(raw.ranges(fl)) {
            assert_eq!(path, &points[range]);
        }
    }
}

#[test]
fn edited_raw_lines_match_fresh_render_in_plain_and_packed_forms() {
    use crate::projection::test_crs::{WGS84, projected};
    use crate::reproject::ProjectedView;
    use crate::{Renderer, View};

    let laea = projected(
        "Lambert Azimuthal Equal Area",
        WGS84,
        &[("Latitude of natural origin", 52.), ("Longitude of natural origin", 10.)],
    );
    let projected_view = ProjectedView::fit(&laea, [-10_000., -10_000., 10_000., 10_000.], 128, 1., 0);
    let mercator_view = View {
        center: [10., 52.],
        zoom: 9.,
        bearing: 0.,
        width: 128,
        height: 128,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };

    // Build a line with `n` vertices spanning the viewport; `n >= 40` exercises packed `RawLines`
    // in projected views (with a few out-of-tile vertices to exercise exceptional coordinates),
    // while `n == 3` stays plain.
    let make_line = |id: u64, lat: f64, n: usize, extra_outside: bool| {
        let mut coords: Vec<[f64; 2]> = (0..n)
            .map(|i| {
                let t = i as f64 / (n - 1) as f64;
                let lng = 9.85 + 0.3 * t;
                let wobble = if i % 2 == 0 { 0.001 } else { -0.001 };
                [lng, lat + wobble]
            })
            .collect();
        if extra_outside {
            coords.push([12.5, lat]);
        }
        serde_json::json!({
            "type": "Feature",
            "id": id,
            "properties": { "name": format!("road-{id}") },
            "geometry": { "type": "LineString", "coordinates": coords }
        })
    };

    let make_style = |features: &[serde_json::Value]| {
        serde_json::json!({
            "version": 8,
            "sources": {
                "s": {
                    "type": "geojson",
                    "tolerance": 0,
                    "data": { "type": "FeatureCollection", "features": features }
                }
            },
            "layers": [{
                "id": "roads",
                "type": "line",
                "source": "s",
                "paint": { "line-color": "#d33", "line-width": 2.0 }
            }]
        })
        .to_string()
    };

    for (label, use_projected, n_vertices, extra_outside) in [
        ("mercator-plain", false, 3, false),
        ("mercator-dense", false, 48, true),
        ("projected-plain", true, 3, false),
        ("projected-packed", true, 48, true),
    ] {
        let initial = vec![make_line(1, 52.02, n_vertices, extra_outside), make_line(2, 51.98, n_vertices, false)];
        let edited_feature = make_line(1, 52.0, n_vertices, extra_outside);
        let final_features = vec![edited_feature.clone(), initial[1].clone()];

        let mut edited = Renderer::new(&make_style(&initial), mercator_view).unwrap();
        let mut fresh = Renderer::new(&make_style(&final_features), mercator_view).unwrap();
        if use_projected {
            edited.set_projected_view(&projected_view).unwrap();
            fresh.set_projected_view(&projected_view).unwrap();
        }
        edited.enable_feature_queries();
        fresh.enable_feature_queries();

        // Warm the tile and line bucket cache before editing.
        let before = edited.render().unwrap();
        assert!(before.iter().any(|&v| v != 0), "{label}: initial draw was empty");
        let _ = edited.take_feature_index();

        edited.update_geojson("s", &[edited_feature], &[]).unwrap();
        let actual_rgba = edited.render().unwrap();
        let expected_rgba = fresh.render().unwrap();
        assert_eq!(actual_rgba, expected_rgba, "{label}: edited pixels differ from fresh render");
        assert_ne!(actual_rgba, before, "{label}: edit did not change pixels");

        let actual_index = edited.take_feature_index().unwrap();
        let expected_index = fresh.take_feature_index().unwrap();
        for bounds in [[0., 0., 128., 128.], [56., 56., 72., 72.], [56., 20., 72., 36.], [56., 92., 72., 108.]] {
            let q = serde_json::json!({ "bounds": bounds }).to_string();
            assert_eq!(
                actual_index.query_json(&q).unwrap(),
                expected_index.query_json(&q).unwrap(),
                "{label}: query mismatch for {q}"
            );
        }
    }
}
