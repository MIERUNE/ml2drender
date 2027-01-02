use crate::{Error, FeatureIndex, Renderer, View, reproject::ProjectedView};
use serde_json::{Value as J, json};

const X: f64 = -7234.567;
const Y: f64 = -35421.321;

fn view(ratio: f64, bearing: f64) -> ProjectedView {
    let projjson = include_str!("../../../epsg/data/6677.json").to_string();
    ProjectedView {
        projjson,
        bbox: [X - 0.064, Y - 0.064, X + 0.064, Y + 0.064],
        width: 128,
        height: 128,
        pixel_ratio: ratio,
        margin: 8,
        bearing,
        tiled: false,
    }
}

fn parcel(dx: f64) -> J {
    let ring = |r: f64| {
        let x = X + dx;
        json!([[x - r, Y - r], [x + r, Y - r], [x + r, Y + r], [x - r, Y + r], [x - r, Y - r]])
    };
    json!({"type":"Feature","id":"parcel","properties":{"color":"#ff0000","width":4},
        "geometry":{"type":"Polygon","coordinates":[ring(0.04),ring(0.01)]}})
}
fn parcel_named(id: &str, dx: f64) -> J {
    let mut parcel = parcel(dx);
    parcel["id"] = json!(id);
    parcel
}
fn layers() -> J {
    json!([{"id":"land","source":"s","type":"fill","paint":{"fill-color":["get","color"]}},
        {"id":"edge","source":"s","type":"line","paint":{"line-color":"blue","line-width":["get","width"]}}])
}
fn start(view: &ProjectedView, layers: J) -> Renderer {
    let style = json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},"layers":layers});
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
    r.set_projected_view(view).unwrap();
    r
}
fn hits(index: &FeatureIndex, x: usize) -> Vec<J> {
    serde_json::from_str(&index.query_json(&json!({"bounds":[x,64,x+1,65]}).to_string()).unwrap()).unwrap()
}

#[test]
fn projected_parcel_stays_in_place_at_print_density() {
    for ratio in [1., 600. / 96.] {
        let v = view(ratio, 0.);
        let mut r = start(&v, layers());
        r.enable_feature_queries();
        let revision = r.set_batch("s", &v.projjson, &json!([parcel(0.)])).unwrap();
        let image = r.render().unwrap();
        let w = (128. * ratio) as usize;
        assert_eq!(image.len(), w * w * 4);
        let rgba = |x: f64| {
            let i = (w / 2 * w + (x * ratio) as usize) * 4;
            &image[i..i + 4]
        };
        assert_eq!(rgba(64.), [0; 4]);
        assert_eq!(rgba(40.), [255, 0, 0, 255]);
        assert_eq!(rgba(24.), [0, 0, 255, 255]);
        assert_eq!(rgba(4.), [0; 4]);
        let before = r.take_feature_index().unwrap();
        assert!(r.sources["s"].batch().unwrap().grid.get().is_none());
        let rev = r.edit_batch("s", revision, &json!([parcel(0.03)]), &json!([])).unwrap();
        let moved = r.render().unwrap();
        assert!(moved != image);
        let after = r.take_feature_index().unwrap();
        assert!(hits(&before, 64).is_empty());
        assert_eq!(
            hits(&before, 24).iter().map(|h| h["layer"].as_str().unwrap()).collect::<Vec<_>>(),
            ["edge", "land"]
        );
        assert_eq!(hits(&after, 64)[0]["id"], "parcel");
        assert!(hits(&after, 24).is_empty());
        r.edit_batch("s", rev, &json!([parcel(0.)]), &json!([])).unwrap();
        assert!(image == r.render().unwrap());
        assert_eq!(hits(&before, 24), hits(&r.take_feature_index().unwrap(), 24));
    }
}

#[test]
fn bands_of_rows_show_the_same_batch() {
    for (bearing, opacity) in [(0., 1.), (32., 1.), (32., 0.5)] {
        let v = view(2., bearing);
        let mut layers = layers();
        layers[0]["paint"]["fill-opacity"] = json!(opacity);
        layers[1]["paint"]["line-layer-opacity"] = json!(opacity);
        let mut r = start(&v, layers);
        r.set_batch("s", &v.projjson, &json!([parcel(0.), parcel_named("other", 0.02)])).unwrap();
        let whole = r.render().unwrap();
        for rows in [1, 7, 100] {
            let mut bands = Vec::new();
            let drawn = r.render_bands(0, rows, &mut |px| {
                bands.extend_from_slice(px.as_flattened());
                true
            });
            assert!(drawn.unwrap());
            assert!(bands == whole, "{bearing} {opacity} {rows}");
        }
    }
}

#[test]
fn cpu_batch_replacement_and_detach_invalidate_retained_pixels() {
    let v = view(1., 32.);
    let mut r = start(&v, layers());
    let empty = r.render().unwrap();
    let rev = r.set_batch("s", &v.projjson, &json!([parcel(0.)])).unwrap();
    assert_eq!(r.batch_revision("s"), rev);
    let first = r.render().unwrap();
    assert!(first != empty);
    let rows = json!([parcel(0.012)]);
    r.edit_batch("s", rev, &rows, &json!([])).unwrap();
    let mut fresh = start(&v, layers());
    fresh.set_batch("s", &v.projjson, &rows).unwrap();
    let edited = r.render().unwrap();
    assert!(edited != first && edited == fresh.render().unwrap());
    assert!(r.sources["s"].batch().unwrap().grid.get().is_none());
    r.remove_batch("s");
    assert!(r.render().unwrap() == empty);
    assert!(r.set_batch("s", &v.projjson, &rows).unwrap() > rev);
    assert!(r.edit_batch("s", rev, &rows, &json!([])).is_err());
}

#[test]
fn cpu_batches_reject_unsupported_layers_and_views() {
    let v = view(1., 0.);
    for layer in [
        json!({"id":"a","type":"heatmap","source":"s"}),
        json!({"id":"a","type":"symbol","source":"s","layout":{"symbol-placement":"line","icon-image":"marker"}}),
        json!({"id":"a","type":"circle","source":"s","layout":{"circle-sort-key":3}}),
        json!({"id":"a","type":"line","source":"s","paint":{"line-dasharray":[2,2]}}),
        json!({"id":"a","type":"fill","source":"s","layout":{"fill-sort-key":3}}),
    ] {
        let mut r = start(&v, json!([layer]));
        r.set_batch("s", &v.projjson, &json!([parcel(0.)])).unwrap();
        assert!(matches!(r.render(), Err(Error::Unsupported(_))));
        assert!(matches!(r.render_bands(0, 9, &mut |_| true), Err(Error::Unsupported(_))));
    }
    let mut r = start(&v, layers());
    r.set_batch("s", &v.projjson, &json!([parcel(0.)])).unwrap();
    r.set_view(View::tile(0, 0, 0, 128));
    assert!(matches!(r.render(), Err(Error::Unsupported(_))));
    let mut different = view(1., 0.);
    let mut crs: J = serde_json::from_str(&v.projjson).unwrap();
    crs["base_crs"]["datum"]["name"] = json!("different");
    different.projjson = crs.to_string();
    r.set_projected_view(&different).unwrap();
    assert!(matches!(r.render_frame(1, None), Err(Error::Unsupported(_))));
}

#[test]
fn feature_state_and_style_changes_keep_the_correct_batch_generation() {
    let v = view(1., 0.);
    let mut style = layers();
    style[0]["paint"]["fill-color"] = json!(["case", ["boolean", ["feature-state", "selected"], false], "blue", "red"]);
    let mut r = start(&v, style);
    let data = json!([parcel(0.)]);
    let rev = r.set_batch("s", &v.projjson, &data).unwrap();
    let at = (64 * 128 + 40) * 4;
    assert_eq!(r.render().unwrap()[at..at + 4], [255, 0, 0, 255]);
    r.set_feature_states_json(Some(r#"[{"source":"s","id":"parcel","state":{"selected":true}}]"#)).unwrap();
    assert_eq!(r.render().unwrap()[at..at + 4], [0, 0, 255, 255]);
    let style = json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},"layers":layers()});
    r.set_style(&style.to_string()).unwrap();
    assert_eq!(r.batch_revision("s"), rev);
    assert_eq!(r.render().unwrap()[at..at + 4], [255, 0, 0, 255]);
    r.set_style(r#"{"version":8,"sources":{},"layers":[]}"#).unwrap();
    r.set_style(&style.to_string()).unwrap();
    assert_eq!(r.render().unwrap()[at..at + 4], [0; 4]);
    assert!(r.set_batch("s", &v.projjson, &data).unwrap() > rev);
    assert!(r.edit_batch("s", rev, &data, &json!([])).is_err());
}

#[test]
fn moving_a_shared_vertex_and_undo_match_fresh_parcels() {
    let view = view(1., 0.);
    let parcels = |dx: f64| {
        let half = |id: usize, left: f64, right: f64, color: &str| {
            let moved = |x: f64| if x == 0. { X + dx } else { X + x };
            json!({"type":"Feature","id":id,"properties":{"color":color,"width":1},"geometry":{
                "type":"Polygon","coordinates":[[
                    [X+left,Y-0.05],[X+right,Y-0.05],[moved(right),Y+0.05],
                    [moved(left),Y+0.05],[X+left,Y-0.05]
                ]]
            }})
        };
        json!([half(1, -0.05, 0., "red"), half(2, 0., 0.05, "blue")])
    };
    let mut r = start(&view, layers());
    r.enable_feature_queries();
    let mut rev = r.set_batch("s", &view.projjson, &parcels(0.)).unwrap();
    let original = r.render().unwrap();
    let old = r.take_feature_index().unwrap();
    for (dx, id) in [(0.032, 1.), (0., 2.)] {
        let data = parcels(dx);
        rev = r.edit_batch("s", rev, &data, &json!([])).unwrap();
        let frame = r.render_frame(1, None).unwrap().0;
        let index = r.take_feature_index().unwrap();
        let mut fresh = start(&view, layers());
        fresh.enable_feature_queries();
        fresh.set_batch("s", &view.projjson, &data).unwrap();
        assert!(frame == fresh.render().unwrap());
        assert_eq!(frame == original, dx == 0.);
        assert_eq!(hits(&index, 72)[0]["id"], id);
        assert_eq!(hits(&index, 72), hits(&fresh.take_feature_index().unwrap(), 72));
        assert_eq!(hits(&old, 72)[0]["id"], 2.);
    }
}

#[test]
fn moved_vertices_equal_replaced_features() {
    // Any address of any kind of geometry, in one revision with other edits. Both the picture and the hits.
    let view = view(1., 20.);
    let mut random = 7u64;
    let mut below = |n: usize| {
        random = random.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (random >> 33) as usize % n
    };
    let at = |dx: f64, dy: f64| json!([X + dx * 0.01, Y + dy * 0.01]);
    let ring = |x: f64, y: f64, r: f64| {
        json!([at(x - r, y - r), at(x + r, y - r), at(x + r, y + r), at(x - r, y + r), at(x - r, y - r)])
    };
    let line = |y: f64| json!([at(-5., y), at(0., y + 1.), at(5., y)]);
    let geometries = [
        json!({"type":"Polygon","coordinates":[ring(-3., -3., 2.), ring(-3., -3., 1.)]}),
        json!({"type":"MultiPolygon","coordinates":[[ring(3., 3., 2.), ring(3., 3., 1.)], [ring(3., -3., 2.)]]}),
        json!({"type":"LineString","coordinates":line(0.)}),
        json!({"type":"MultiLineString","coordinates":[line(4.), line(-4.)]}),
        json!({"type":"Point","coordinates":at(1., 1.)}),
        json!({"type":"MultiPoint","coordinates":line(2.)}),
    ];
    let mut data: Vec<J> = geometries
        .iter()
        .enumerate()
        .map(|(id, g)| json!({"type":"Feature","id":id,"properties":{"color":"#ff0000","width":2},"geometry":g}))
        .collect();
    let mut layers = layers();
    layers.as_array_mut().unwrap().push(json!({"id":"dots","type":"circle","source":"s",
        "paint":{"circle-radius":["get","width"],"circle-color":"green"}}));
    let mut r = start(&view, layers.clone());
    r.enable_feature_queries();
    let mut rev = r.set_batch("s", &view.projjson, &json!(data)).unwrap();
    r.render().unwrap();
    for step in 0..40 {
        let before = r.take_feature_index().unwrap();
        let shown = hits(&before, 64);
        let mut moves = Vec::new();
        for _ in 0..=below(3) {
            let id = below(data.len());
            let g = &mut data[id]["geometry"];
            if id == 4 {
                let to = at(below(1200) as f64 / 100. - 6., below(1200) as f64 / 100. - 6.);
                moves.push(json!(["4", 0, 0, to[0], to[1]]));
                g["coordinates"] = to;
                continue;
            }
            let ring = id < 2;
            let paths: Vec<&mut J> = match g["type"].as_str().unwrap() {
                "LineString" | "MultiPoint" => vec![&mut g["coordinates"]],
                "MultiPolygon" => g["coordinates"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .flat_map(|p| p.as_array_mut().unwrap())
                    .collect(),
                _ => g["coordinates"].as_array_mut().unwrap().iter_mut().collect(),
            };
            let path = below(paths.len());
            let line = paths.into_iter().nth(path).unwrap().as_array_mut().unwrap();
            let last = line.len() - 1;
            let vertex = below(line.len() - usize::from(ring));
            let to = at(below(1200) as f64 / 100. - 6., below(1200) as f64 / 100. - 6.);
            line[vertex] = to.clone();
            if ring && vertex == 0 {
                line[last] = to.clone();
            }
            moves.push(json!([id.to_string(), path, vertex, to[0], to[1]]));
        }
        let extra = json!({"type":"Feature","id":"extra","properties":{"color":"#00ff00","width":1},
            "geometry":{"type":"LineString","coordinates":[at(-6., step as f64 / 10.), at(6., 0.)]}});
        let edit = json!({"source":"s","base":rev,"move":moves,"upsert":[extra]});
        rev = r.apply_batch_json(edit.to_string().as_bytes()).unwrap();
        let all: Vec<&J> = data.iter().chain([&extra]).collect();
        let mut fresh = start(&view, layers.clone());
        fresh.enable_feature_queries();
        fresh.set_batch("s", &view.projjson, &json!(all)).unwrap();
        assert!(r.render().unwrap() == fresh.render().unwrap(), "step {step}");
        assert_eq!(hits(&before, 64), shown, "a displayed frame keeps its features");
        let (index, expected) = (r.take_feature_index().unwrap(), fresh.take_feature_index().unwrap());
        for x in [20, 40, 64, 90, 110] {
            assert_eq!(hits(&index, x), hits(&expected, x), "step {step} at {x}");
        }
        r.render().unwrap();
    }
}

#[test]
fn invalid_vertex_moves_change_nothing() {
    let view = view(1., 0.);
    let mut r = start(&view, layers());
    let rev = r.set_batch("s", &view.projjson, &json!([parcel(0.)])).unwrap();
    let image = r.render().unwrap();
    let good = ("parcel", 0, 1, [X, Y]);
    for bad in [
        ("other", 0, 0, [X, Y]),
        ("parcel", 2, 0, [X, Y]),
        // The closing position.
        ("parcel", 0, 4, [X, Y]),
        ("parcel", 0, usize::MAX, [X, Y]),
        ("parcel", 1, 0, [f64::NAN, Y]),
        ("parcel", 1, 0, [X, f64::INFINITY]),
    ] {
        assert!(r.move_batch_vertices("s", rev, [good, bad]).is_err(), "{bad:?}");
    }
    assert!(r.move_batch_vertices("s", rev + 1, [good]).is_err());
    assert!(r.move_batch_vertices("t", rev, [good]).is_err());
    for edit in [
        json!({"source":"s","base":rev,"move":[["parcel",0,1,X,Y]],"remove":["parcel"]}),
        json!({"source":"s","base":rev,"move":[["parcel",0,1,X,Y]],"upsert":[parcel(0.)]}),
        json!({"source":"s","base":rev,"move":null,"upsert":[parcel(0.01)]}),
        json!({"source":"s","base":rev,"move":[["parcel",0,-1,X,Y]]}),
        json!({"source":"s","base":rev,"move":[["parcel",0,1,X,null]]}),
        json!({"source":"s","crs":view.projjson,"features":[],"move":[]}),
        json!({"source":"s","part":"abort","move":[]}),
    ] {
        assert!(r.apply_batch_json(edit.to_string().as_bytes()).is_err(), "{edit}");
    }
    assert_eq!(r.batch_revision("s"), rev);
    assert!(r.render().unwrap() == image);
    let next = r.move_batch_vertices("s", rev, [good]).unwrap();
    assert!(next > rev && r.render().unwrap() != image);
}

#[test]
fn point_and_multipoint_do_not_connect_or_fill() {
    let v = ProjectedView { margin: 0, ..view(1., 0.) };
    let mut layers = layers();
    layers.as_array_mut().unwrap().push(json!({"id":"dots","type":"circle","source":"s",
        "paint":{"circle-radius":["get","width"],"circle-color":["get","color"],"circle-stroke-width":1}}));
    let mut r = start(&v, layers);
    r.enable_feature_queries();
    let points = json!([
        {"type":"Feature","id":7,"properties":{"color":"blue","width":3},"geometry":{"type":"MultiPoint",
            "coordinates":[[X-0.04,Y],[X+0.04,Y],[X,Y+0.04]]}},
        {"type":"Feature","id":8,"properties":{"color":"red","width":5},"geometry":{"type":"Point","coordinates":[X-0.04,Y]}}
    ]);
    for (kind, coords) in [("Point", json!([X])), ("MultiPoint", json!([])), ("MultiPoint", json!([[X, Y], [0]]))] {
        let mut bad = points.clone();
        bad[0]["geometry"] = json!({"type":kind,"coordinates":coords});
        assert!(r.set_batch("s", &v.projjson, &bad).is_err());
    }
    let rev = r.set_batch("s", &v.projjson, &points).unwrap();
    let pixels = r.render().unwrap();
    let before = r.take_feature_index().unwrap();
    let at = |x| &pixels[(64 * 128 + x) * 4..][..4];
    assert_eq!(at(24usize), [255, 0, 0, 255]);
    assert_eq!(at(64), [0; 4]);
    assert_eq!(at(104), [0, 0, 255, 255]);
    assert!(hits(&before, 64).is_empty());
    let first = hits(&before, 24);
    assert_eq!(first.iter().map(|f| f["id"].as_f64().unwrap()).collect::<Vec<_>>(), [8., 7.]);
    assert_eq!(first[1]["geometry"], points[0]["geometry"]);
    assert_eq!(first[0]["geometry"], points[1]["geometry"]);
    #[cfg(feature = "gpu-prototype")]
    {
        r.gpu_frame().unwrap();
        assert_eq!(hits(&r.take_feature_index().unwrap(), 24), first);
    }
    r.edit_batch("s", rev, &json!([]), &json!([8])).unwrap();
    r.render().unwrap();
    assert_eq!(hits(&r.take_feature_index().unwrap(), 24).len(), 1);
    assert_eq!(hits(&before, 24), first);
}

#[test]
fn point_labels_request_glyphs_collide_and_keep_the_displayed_row() {
    let v = ProjectedView { margin: 0, ..view(1., 27.) };
    let style = json!({"version":8,"glyphs":"{fontstack}/{range}.pbf",
        "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[]}}},
        "layers":[{"id":"lots","type":"symbol","source":"s","layout":{"text-field":["get","name"],"text-font":["font"]}}]});
    let mut r = Renderer::new(&style.to_string(), View::tile(0, 0, 0, 128)).unwrap();
    r.set_projected_view(&v).unwrap();
    r.set_local_ideographs(true);
    r.enable_feature_queries();
    let point = |id, x, name: &str| json!({"type":"Feature","id":id,"properties":{"name":name},"geometry":{"type":"Point","coordinates":[x,Y]}});
    let rev = r.set_batch("s", &v.projjson, &json!([point(1, X, "あ"), point(2, X, "あ")])).unwrap();
    assert!(r.needs().is_empty());
    assert_eq!(r.local_glyph_needs(), [("font".into(), vec!['あ' as u32])]);
    let sdf = vec![255; 44 * 44];
    let glyph = |c: char| crate::LocalGlyph {
        codepoint: c as u32,
        width: 16.,
        height: 16.,
        left: 0.,
        top: -8.,
        advance: 24.,
        sdf: &sdf,
    };
    r.provide_local_glyphs("font", &[glyph('あ')]);
    let first = r.render().unwrap();
    assert!(first.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    let before = r.take_feature_index().unwrap();
    let labels = hits(&before, 64);
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[0]["geometry"], json!({"type":"Point","coordinates":[X,Y]}));
    #[cfg(feature = "gpu-prototype")]
    {
        r.gpu_frame().unwrap();
        assert_eq!(hits(&r.take_feature_index().unwrap(), 64), labels);
    }
    // A short pan while fades are active must not leave the old anchor on screen.
    let _ = r.render_frame_ms(0, Some(0.), 300.).unwrap();
    let panned = ProjectedView { bbox: [X - 0.024, Y - 0.064, X + 0.104, Y + 0.064], ..view(1., 0.) };
    r.set_projected_view(&panned).unwrap();
    let (during, _) = r.render_frame_ms(0, Some(16.), 300.).unwrap();
    let index = r.take_feature_index().unwrap();
    assert_eq!(hits(&index, 24), labels);
    assert!(hits(&index, 64).is_empty());
    assert!(during == r.render().unwrap());
    r.set_projected_view(&v).unwrap();
    r.edit_batch("s", rev, &json!([point(1, X + 0.04, "い")]), &json!([2])).unwrap();
    assert!(r.needs().is_empty());
    assert_eq!(r.local_glyph_needs(), [("font".into(), vec!['い' as u32])]);
    r.provide_local_glyphs("font", &[glyph('い')]);
    assert!(first != r.render().unwrap());
    assert!(hits(&r.take_feature_index().unwrap(), 64).is_empty());
    assert_eq!(hits(&before, 64), labels);
}
