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
        json!({"id":"a","type":"circle","source":"s"}),
        json!({"id":"a","type":"line","source":"s","paint":{"line-dasharray":[2,2]}}),
        json!({"id":"a","type":"fill","source":"s","layout":{"fill-sort-key":3}}),
    ] {
        let mut r = start(&v, json!([layer]));
        r.set_batch("s", &v.projjson, &json!([parcel(0.)])).unwrap();
        assert!(matches!(r.render(), Err(Error::Unsupported(_))));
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
    ];
    let mut data: Vec<J> = geometries
        .iter()
        .enumerate()
        .map(|(id, g)| json!({"type":"Feature","id":id,"properties":{"color":"#ff0000","width":2},"geometry":g}))
        .collect();
    let mut r = start(&view, layers());
    r.enable_feature_queries();
    let mut rev = r.set_batch("s", &view.projjson, &json!(data)).unwrap();
    r.render().unwrap();
    for step in 0..40 {
        let before = r.take_feature_index().unwrap();
        let shown = hits(&before, 64);
        let mut moves = Vec::new();
        for _ in 0..=below(3) {
            let id = below(4);
            let g = &mut data[id]["geometry"];
            let ring = id < 2;
            let paths: Vec<&mut J> = match g["type"].as_str().unwrap() {
                "LineString" => vec![&mut g["coordinates"]],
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
        let mut fresh = start(&view, layers());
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
