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
        json!({"id":"a","type":"circle","source":"s"}),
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
