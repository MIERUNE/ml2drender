//! Compare the stateful path with a renderer initialized at the destination.
use crate::{
    Renderer, View,
    expression::{GlobalState, Object, Value},
};
use serde_json::json;
use std::sync::Arc;

fn view() -> View {
    View { center: [0., 0.], zoom: 0., bearing: 0., width: 128, height: 128, pixel_ratio: 1., margin: 0, tiled: false }
}

fn compare(case: &str, a: &[u8], b: &[u8]) {
    assert_eq!(a.len(), 128 * 128 * 4);
    assert_eq!(a.len(), b.len());
    let n = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).filter(|(x, y)| x != y).count();
    assert_eq!(n, 0, "{case}: different pixels");
}

fn states(shared: bool) -> Object {
    let x = Value::from_json(&json!([1]));
    let y = if shared { x.clone() } else { Value::from_json(&json!([1])) };
    [("x".into(), x), ("y".into(), y)].into_iter().collect()
}
fn snapshot(shared: bool) -> GlobalState {
    GlobalState::from(Arc::new(states(shared)))
}

#[test]
fn global_identity() {
    let doc = json!({"version":8,"sources":{},"state":{"x":{"default":0},"y":{"default":0}},"layers":[
        {"id":"bg","type":"background","paint":{"background-color":
            ["case",["==",["global-state","x"],["global-state","y"]],"red","blue"]}}]});
    let make = || Renderer::new(&doc.to_string(), view()).unwrap();
    let mut reused = make();
    reused.set_global_state(Some(snapshot(true)));
    let initial = reused.render().unwrap();
    let mut fresh = make();
    fresh.set_global_state(Some(snapshot(false)));
    let reference = fresh.render().unwrap();
    assert_eq!(&initial[..4], &[255, 0, 0, 255]);
    assert_eq!(&reference[..4], &[0, 0, 255, 255]);
    reused.set_global_state(Some(snapshot(false)));
    compare("global identity", &reused.render().unwrap(), &reference);
}

#[test]
fn feature_identity() {
    let doc = json!({"version":8,"sources":{"g":{"type":"geojson","data":{"type":"Feature","id":1,
        "geometry":{"type":"Point","coordinates":[0,0]},"properties":{}}}},"layers":[
        {"id":"pt","type":"circle","source":"g","paint":{"circle-radius":10,"circle-color":
            ["case",["==",["feature-state","x"],["feature-state","y"]],"red","blue"]}}]});
    let make = || Renderer::new(&doc.to_string(), view()).unwrap();
    let mut reused = make();
    reused.set_feature_state("g", None, "1", &states(true));
    let initial = reused.render().unwrap();
    let mut fresh = make();
    fresh.set_feature_state("g", None, "1", &states(false));
    let reference = fresh.render().unwrap();
    let center = (64 * 128 + 64) * 4;
    assert_eq!(&initial[center..center + 4], &[255, 0, 0, 255]);
    assert_eq!(&reference[center..center + 4], &[0, 0, 255, 255]);
    reused.set_feature_state("g", None, "1", &states(false));
    compare("feature identity", &reused.render().unwrap(), &reference);
}

#[test]
fn projection_override() {
    let make = |name: &str| {
        Renderer::new(
            &json!({"version":8,"sources":{},"state":{"p":{"default":name}},
                "projection":{"type":["global-state","p"]},
                "layers":[{"id":"bg","type":"background","paint":{"background-color":"green"}}]
            })
            .to_string(),
            view(),
        )
        .unwrap()
    };
    let mut reused = make("mercator");
    let initial = reused.render().unwrap();
    let globe = make("globe").render().unwrap();
    assert_ne!(initial[..4], globe[..4]);
    reused.set_global_state_json(Some(r#"{"p":"globe"}"#)).unwrap();
    compare("projection", &reused.render().unwrap(), &globe);
    let warp = reused.active_warp().unwrap().clone();
    reused.set_global_state_json(Some(r#"{"p":"globe","unrelated":1}"#)).unwrap();
    assert!(std::rc::Rc::ptr_eq(&warp, reused.active_warp().unwrap()));
    reused.set_global_state(None);
    compare("projection restored", &reused.render().unwrap(), &initial);

    let explicit = crate::reproject::ProjectedView {
        projjson: crate::projection::test_crs::geographic(),
        bbox: [-10., -10., 10., 10.],
        bearing: 0.,
        width: 128,
        height: 128,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };
    reused.set_projected_view(&explicit).unwrap();
    let before = reused.render().unwrap();
    reused.set_global_state_json(Some(r#"{"p":"globe"}"#)).unwrap();
    compare("explicit CRS", &reused.render().unwrap(), &before);
    reused.set_view(view());
    compare("style camera", &reused.render().unwrap(), &globe);
}

#[test]
fn global_json_key_order() {
    let doc = json!({"version":8,"sources":{},"state":{"v":{"default":""}},"layers":[
        {"id":"bg","type":"background","paint":{"background-color":
            ["case",["==",["to-string",["global-state","v"]],r#"{"a":1,"b":2}"#],"red","blue"]}}]});
    let make = || Renderer::new(&doc.to_string(), view()).unwrap();
    let next = r#"{"v":{"b":2,"a":1}}"#;
    let mut reused = make();
    reused.set_global_state_json(Some(r#"{"v":{"a":1,"b":2}}"#)).unwrap();
    let initial = reused.render().unwrap();
    let mut fresh = make();
    fresh.set_global_state_json(Some(next)).unwrap();
    let reference = fresh.render().unwrap();
    assert_eq!(&initial[..4], &[255, 0, 0, 255]);
    assert_eq!(&reference[..4], &[0, 0, 255, 255]);
    reused.set_global_state_json(Some(next)).unwrap();
    compare("global JSON order", &reused.render().unwrap(), &reference);
}

#[test]
fn projection_requests_follow_the_new_state() {
    let doc = json!({"version":8,
        "state":{"p":{"default":"mercator"}},
        "projection":{"type":["global-state","p"]},
        "sources":{"tiles":{"type":"raster","tiles":["/tiles/{z}/{x}/{y}"]}},
        "layers":[{"id":"image","type":"raster","source":"tiles"}]
    });
    let make = || {
        Renderer::new(&doc.to_string(), View { zoom: 2., width: 800, height: 600, center: [20., 55.], ..view() })
            .unwrap()
    };
    let mut reused = make();
    let mut requests = Vec::new();
    for state in [None, Some(r#"{"p":"globe"}"#), None] {
        let mut fresh = make();
        let urls = |r: &mut Renderer| {
            r.set_global_state_json(state).unwrap();
            let mut out: Vec<_> = r.needs().into_iter().map(|q| q.url).collect();
            out.sort();
            out
        };
        let expected = urls(&mut fresh);
        assert!(!expected.is_empty());
        assert_eq!(urls(&mut reused), expected);
        requests.push(expected);
    }
    assert_ne!(requests[0], requests[1]);
    assert_eq!(requests[0], requests[2]);
}
