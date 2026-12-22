use crate::{CompiledStyle, Data, Renderer, View, geojson::GeoJsonIndex};
use serde_json::{Value as J, json};
use std::rc::Rc;

fn view() -> View {
    View { tiled: false, ..View::tile(0, 0, 0, 128) }
}

fn style() -> J {
    let source = json!({"type":"geojson","data":{"type":"Polygon",
        "coordinates":[[[-40,-40],[40,-40],[40,40],[-40,40],[-40,-40]]]}});
    json!({"version":8,"sources":{"base":source,"tool":source},"layers":[
        {"id":"base","type":"fill","source":"base","paint":{"fill-color":"red"}},
        {"id":"marker","type":"fill","source":"tool","paint":{"fill-color":"blue"}}
    ]})
}

fn patch(base: u64, edits: J) -> String {
    json!({"baseRevision":base,"revision":base+1,"edits":edits}).to_string()
}

fn update(id: &str, data: J) -> J {
    json!({"type":"update-source-data","id":id,"data":data})
}

fn index<'a>(r: &'a Renderer, id: &str) -> &'a Rc<GeoJsonIndex> {
    let Data::GeoJson { index, .. } = &r.sources[id].data else { panic!() };
    index
}

#[test]
fn data_only_keeps_the_shared_style_and_unrelated_meshes() {
    let mut doc = style();
    let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
    let mut r = Renderer::from_style(&compiled, view());
    let mut sibling = Renderer::from_style(&compiled, view());
    let original = r.render().unwrap();
    let meshes = |id: &str, r: &Renderer| {
        let mut out = Vec::new();
        for buckets in r.sources[id].buckets.borrow().values() {
            out.extend(buckets.borrow().values().cloned());
        }
        out
    };
    let base = meshes("base", &r);
    assert!(!base.is_empty() && !meshes("tool", &r).is_empty());
    let empty = json!({"type":"FeatureCollection","features":[]});
    r.apply_layer_edits_json(&patch(0, json!([update("tool", empty.clone())]))).unwrap();
    assert!(Rc::ptr_eq(&r.style, &compiled.style));
    assert!(Rc::ptr_eq(index(&r, "base"), index(&sibling, "base")));
    assert!(!Rc::ptr_eq(index(&r, "tool"), index(&sibling, "tool")));
    assert!(r.sources["tool"].vector_layers.borrow().is_empty());
    assert!(r.sources["tool"].buckets.borrow().is_empty());
    let now = r.render().unwrap();
    doc["sources"]["tool"]["data"] = empty;
    assert!(now != original);
    assert!(now == Renderer::new(&doc.to_string(), view()).unwrap().render().unwrap());
    assert!(sibling.render().unwrap() == original);
    let current = meshes("base", &r);
    assert_eq!(base.len(), current.len());
    assert!(base.iter().all(|m| current.iter().any(|n| Rc::ptr_eq(m, n))));
}

#[test]
fn mixed_batches_reject_before_publishing_data_or_declarations() {
    let mut doc = style();
    doc["sources"]["url"] = json!({"type":"geojson","data":"test://points"});
    doc["sources"]["other"] = json!({"type":"vector","tiles":["test://{z}/{x}/{y}"]});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let before = r.render().unwrap();
    let old = index(&r, "tool").clone();
    let empty = json!({"type":"FeatureCollection","features":[]});
    let good = update("tool", empty.clone());
    let paint = json!({"type":"paint","id":"base","property":"fill-color","value":"green"});
    for bad in [
        update("base", J::Null),
        update("missing", empty.clone()),
        update("other", empty.clone()),
        update("url", empty.clone()),
        update("base", json!("test://points")),
        update("base", json!({"type":"FeatureCollection","features":{}})),
        update("base", json!({"type":"Point","coordinates":[0]})),
        json!({"type":"move-layer","id":"base","before":"missing"}),
        json!({"type":"paint","id":"base","property":"fill-color","value":"not-a-color"}),
    ] {
        assert!(r.apply_layer_edits_json(&patch(0, json!([good, paint, bad]))).is_err());
        assert_eq!(r.style_revision, 0);
        assert!(Rc::ptr_eq(&old, index(&r, "tool")));
        assert!(r.render().unwrap() == before);
    }
    let accepted = patch(0, json!([good,paint,{"type":"move-layer","id":"base"}]));
    r.apply_layer_edits_json(&accepted).unwrap();
    assert!(r.apply_layer_edits_json(&accepted).is_err());
    assert_eq!(r.style_revision, 1);
    doc["sources"]["tool"]["data"] = empty;
    doc["layers"][0]["paint"]["fill-color"] = json!("green");
    doc["layers"].as_array_mut().unwrap().reverse();
    assert!(r.render().unwrap() == Renderer::new(&doc.to_string(), view()).unwrap().render().unwrap());
}

#[test]
fn symbol_data_changes_refresh_glyph_requests() {
    let feature = |label: &str| json!({"type":"Feature","properties":{"label":label},"geometry":{"type":"Point","coordinates":[0,0]}});
    let doc = json!({
        "version":8, "glyphs":"/glyphs/{fontstack}/{range}",
        "sources":{"s":{"type":"geojson","data":feature("A")}},
        "layers":[{"id":"labels","source":"s","type":"symbol",
            "layout":{"text-field":["get","label"],"text-font":["Test Font"]}}]
    });
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
    assert_eq!(urls(&r), ["/glyphs/Test Font/0-255"]);
    r.apply_layer_edits_json(&patch(0, json!([update("s", feature("あ"))]))).unwrap();
    assert_eq!(urls(&r), ["/glyphs/Test Font/12288-12543"]);
    r.provide("/glyphs/Test Font/0-255", None);
    assert_eq!(urls(&r), ["/glyphs/Test Font/12288-12543"]);
    let empty = json!({"type":"FeatureCollection","features":[]});
    r.apply_layer_edits_json(&patch(1, json!([update("s", empty)]))).unwrap();
    assert!(urls(&r).is_empty());
}

#[test]
fn inline_replacement_reuses_filter_clustering_and_generated_ids() {
    let empty = json!({"type":"FeatureCollection","features":[]});
    let mut doc = style();
    doc["sources"]["base"] = json!({"type":"geojson","data":empty,
        "filter":["==",["get","keep"],true], "cluster":true,
        "clusterProperties":{"sum":["+",["get","n"]]}});
    doc["sources"]["tool"] = json!({"type":"geojson","data":empty,
        "filter":["==",["get","keep"],true],"generateId":true});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let point = |n: i32, keep: bool| {
        json!({"type":"Feature","id":n,"properties":{"keep":keep,"n":n},
        "geometry":{"type":"Point","coordinates":[0,0]}})
    };
    let data = json!({"type":"FeatureCollection","features":[point(17,false),point(3,true),point(5,true)]});
    r.apply_layer_edits_json(&patch(0, json!([update("base", data.clone()), update("tool", data)]))).unwrap();
    let cluster = index(&r, "base").tile(0, 0, 0);
    assert_eq!(cluster.features.len(), 1);
    assert_eq!(cluster.features[0].properties.get("sum").unwrap().as_f64(), Some(8.));
    let tile = index(&r, "tool").tile(0, 0, 0);
    assert_eq!(tile.features.len(), 2);
    assert_eq!(tile.features[0].id.as_ref().unwrap().wire_id(), Some(0));
    assert_eq!(tile.features[1].id.as_ref().unwrap().wire_id(), Some(1));
}
