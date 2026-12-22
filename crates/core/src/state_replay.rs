//! Projection state affects both the image and the set of requested tiles.
use crate::{Renderer, View};
use serde_json::json;

fn view() -> View {
    View { center: [0., 0.], zoom: 0., bearing: 0., width: 128, height: 128, pixel_ratio: 1., margin: 0, tiled: false }
}

#[test]
fn projection_and_atmosphere_refresh_when_defaults_change() {
    let mut doc = json!({"version":8,"sources":{},
        "state":{"p":{"default":"mercator"},"amount":{"default":0}},
        "projection":{"type":["global-state","p"]},
        "sky":{"atmosphere-blend":["global-state","amount"]},
        "light":{"anchor":"viewport","position":[1.5,0,180]},
        "layers":[{"id":"bg","type":"background","paint":{"background-color":"black"}}]
    });
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let flat = r.render().unwrap();
    r.set_global_state_json(Some(r#"{"p":"mercator"}"#)).unwrap();
    r.apply_layer_edits([crate::LayerEdit::set_state_default("p", "globe")]).unwrap();
    assert!(r.render().unwrap() == flat);
    doc["state"]["p"]["default"] = json!("globe");
    r.set_global_state(None);
    let globe = r.render().unwrap();
    assert!(r.active_warp().is_some());
    assert!(globe == Renderer::new(&doc.to_string(), view()).unwrap().render().unwrap());
    let warp = r.active_warp().unwrap().clone();
    r.apply_layer_edits([crate::LayerEdit::set_state_default("amount", 1)]).unwrap();
    doc["state"]["amount"]["default"] = json!(1);
    let lit = r.render().unwrap();
    assert!(std::rc::Rc::ptr_eq(r.active_warp().unwrap(), &warp));
    assert!(lit != globe && lit == Renderer::new(&doc.to_string(), view()).unwrap().render().unwrap());
    r.apply_layer_edits([crate::LayerEdit::remove_state_declaration("p")]).unwrap();
    assert!(r.active_warp().is_none());
}

#[test]
fn unrelated_state_preserves_globe_and_explicit_crs_takes_precedence() {
    let doc = json!({"version":8,"sources":{},"state":{"p":{"default":"mercator"}},
        "projection":{"type":["global-state","p"]},
        "layers":[{"id":"bg","type":"background","paint":{"background-color":"green"}}]
    });
    let mut reused = Renderer::new(&doc.to_string(), view()).unwrap();
    let state = Some(r#"{"p":"globe"}"#);
    reused.set_global_state_json(state).unwrap();
    let globe = reused.render().unwrap();
    let warp = reused.active_warp().unwrap().clone();
    reused.set_global_state_json(Some(r#"{"p":"globe","unrelated":1}"#)).unwrap();
    assert!(std::rc::Rc::ptr_eq(&warp, reused.active_warp().unwrap()));
    assert!(reused.render().unwrap() == globe);
    reused.set_global_state(None);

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
    assert!(before != globe);
    reused.set_global_state_json(state).unwrap();
    assert!(reused.render().unwrap() == before);
    reused.set_view(view());
    assert!(reused.render().unwrap() == globe);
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
