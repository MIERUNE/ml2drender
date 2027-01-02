use crate::{CompiledStyle, Data, Renderer, View, geojson::GeoJsonIndex};
use serde_json::{Value as J, json};
use std::rc::Rc;
use std::sync::Arc;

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

fn index<'a>(r: &'a Renderer, id: &str) -> &'a Arc<GeoJsonIndex> {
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
        for buckets in r.sources[id].buckets().unwrap().borrow().values() {
            out.extend(buckets.borrow().values().cloned());
        }
        out
    };
    let base = meshes("base", &r);
    assert!(!base.is_empty() && !meshes("tool", &r).is_empty());
    let empty = json!({"type":"FeatureCollection","features":[]});
    r.apply_layer_edits_json(&patch(0, json!([update("tool", empty.clone())]))).unwrap();
    assert!(Arc::ptr_eq(&r.style, &compiled.style));
    assert!(Arc::ptr_eq(index(&r, "base"), index(&sibling, "base")));
    assert!(!Arc::ptr_eq(index(&r, "tool"), index(&sibling, "tool")));
    assert!(r.sources["tool"].vector_layers().unwrap().borrow().is_empty());
    assert!(r.sources["tool"].buckets().unwrap().borrow().is_empty());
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
        assert!(Arc::ptr_eq(&old, index(&r, "tool")));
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
fn feature_updates_recompute_glyph_requests_only_for_labelled_sources() {
    let feature = |label: &str| json!({"type":"Feature","id":1,"properties":{"label":label},"geometry":{"type":"Point","coordinates":[0,0]}});
    let data = |label: &str| json!({"type":"geojson","data":{"type":"FeatureCollection","features":[feature(label)]}});
    let doc = json!({
        "version":8, "glyphs":"/glyphs/{fontstack}/{range}",
        "sources":{"labels":data("A"),"dots":data("A")},
        "layers":[
            {"id":"labels","source":"labels","type":"symbol",
                "layout":{"text-field":["get","label"],"text-font":["Test Font"]}},
            {"id":"dots","source":"dots","type":"circle"}
        ]
    });
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let urls = |r: &Renderer| r.needs().into_iter().map(|n| n.url).collect::<Vec<_>>();
    assert_eq!(urls(&r), ["/glyphs/Test Font/0-255"]);
    r.update_geojson("dots", &[feature("あ")], &[]).unwrap();
    assert!(r.glyphs.plan().is_some());
    assert_eq!(urls(&r), ["/glyphs/Test Font/0-255"]);
    r.update_geojson("labels", &[feature("あ")], &[]).unwrap();
    assert_eq!(urls(&r), ["/glyphs/Test Font/12288-12543"]);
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

fn meshes(r: &Renderer, id: &str) -> Vec<Rc<dyn std::any::Any>> {
    let mut out = Vec::new();
    for tile in r.sources[id].buckets().unwrap().borrow().values() {
        out.extend(tile.borrow().values().cloned());
    }
    out
}

#[test]
fn mount_and_unmount_retain_all_384_unrelated_groups() {
    let mut doc = style();
    let overlay = doc["sources"].as_object_mut().unwrap().shift_remove("tool").unwrap();
    let mut layer = doc["layers"][1].clone();
    layer["paint"]["fill-color"] = json!(["global-state", "ink"]);
    // Distinct true filters give 384 real meshes in one tile. Translucent
    // paint keeps the layers visible through the opaque pass.
    doc["layers"] = J::Array(
        (0..384)
            .map(|i| {
                json!({
                    "id":format!("base{i}"),"type":"fill","source":"base","filter":["!",["has",format!("absent{i}")]],
                    "paint":{"fill-color":"red","fill-opacity":0.01}
                })
            })
            .collect(),
    );
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let pixels = r.render().unwrap();
    assert_eq!(r.style.layers.iter().filter(|l| l.has_uncompiled_inputs()).count(), 0);
    assert_eq!(r.style.state_readers.len(), 0);
    let original = meshes(&r, "base");
    assert_eq!(original.len(), 384);
    let before: Vec<_> = r.style.layers.iter().map(|l| (l.index, l.bucket_id)).collect();
    let original_index = index(&r, "base").clone();
    let mut full = doc.clone();
    full["sources"]["tool"] = overlay.clone();
    full["layers"].as_array_mut().unwrap().insert(8, layer.clone());
    full["state"] = json!({"ink":{"default":"blue"}});
    let mounted = Renderer::new(&full.to_string(), view()).unwrap().render().unwrap();
    assert!(mounted != pixels);
    let mut last = None;
    for step in 0..4 {
        let edits = if step % 2 == 0 {
            json!([
                {"type":"add-layer","id":"marker","before":"base8","layer":layer},
                {"type":"add-source","id":"tool","source":overlay},
                {"type":"set-state-default","key":"ink","value":"blue"}
            ])
        } else {
            json!([
                {"type":"remove-source","id":"tool"},
                {"type":"remove-state-declaration","key":"ink"},
                {"type":"remove-layer","id":"marker"}
            ])
        };
        r.apply_layer_edits_json(&patch(step, edits)).unwrap();
        let frame = r.render().unwrap();
        if step % 2 == 0 {
            assert!(frame == mounted);
            assert_eq!(r.style.layers[8].id(), "marker");
            let new = (r.style.layers[8].index, r.style.layers[8].bucket_id);
            if let Some((id, group)) = last {
                assert!(new.0 > id && new.1 > group);
            }
            last = Some(new);
        } else {
            assert!(frame == pixels);
            assert!(!r.sources.contains_key("tool"));
        }
        assert_eq!(r.bucket_inputs.len(), r.style.layers.len());
        assert!(r.bucket_inputs == crate::render::bucket_inputs(&r.style.layers));
        assert!(Arc::ptr_eq(&original_index, index(&r, "base")));
        assert!(
            r.style
                .layers
                .iter()
                .filter(|l| l.id() != "marker")
                .map(|l| (l.index, l.bucket_id))
                .eq(before.iter().copied())
        );
        let live = meshes(&r, "base");
        assert_eq!(live.len(), original.len());
        assert!(original.iter().all(|m| live.iter().any(|n| Rc::ptr_eq(m, n))));
    }
}

#[test]
fn surviving_peer_keeps_its_mesh_and_replacements_drop_transitions() {
    use crate::LayerEdit;
    let mut doc = style();
    doc["layers"][1]["source"] = json!("base");
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let original = r.render().unwrap();
    let mesh = meshes(&r, "base").pop().unwrap();
    let old = r.style.layers[0].index;
    let peer = r.style.layers[1].index;
    let group = r.style.layers[1].bucket_id;
    r.set_paint_property("base", "fill-color", json!("black")).unwrap();
    r.set_paint_property("marker", "fill-opacity", json!(0.5)).unwrap();
    assert!(r.paint_transitions.has_layer(old) && r.paint_transitions.has_layer(peer));
    r.apply_layer_edits([LayerEdit::remove_layer("base")]).unwrap();
    assert!(!r.paint_transitions.has_layer(old) && r.paint_transitions.has_layer(peer));
    assert_eq!(r.style.layers[0].index, peer);
    assert_eq!(r.style.layers[0].bucket_id, group);
    assert_eq!(r.style.layers[0].layout_group_index(), 0);
    r.render().unwrap();
    assert!(Rc::ptr_eq(&mesh, &meshes(&r, "base")[0]));
    r.apply_layer_edits([
        LayerEdit::add_layer(doc["layers"][0].clone(), Some("marker")),
        LayerEdit::paint("marker", "fill-opacity", J::Null),
    ])
    .unwrap();
    assert!(r.render().unwrap() == original);
    assert_ne!(r.style.layers[0].index, old);
    assert_eq!(r.style.layers[0].bucket_id, group);
    assert!(Rc::ptr_eq(&mesh, &meshes(&r, "base")[0]));
    let old_id = r.style.layers[0].index;
    r.apply_layer_edits([
        LayerEdit::remove_layer("base"),
        LayerEdit::remove_layer("marker"),
        LayerEdit::add_layer(doc["layers"][0].clone(), None),
    ])
    .unwrap();
    assert_ne!(r.style.layers[0].index, old_id);
    assert_ne!(r.style.layers[0].bucket_id, group);
    assert!(meshes(&r, "base").is_empty());
    r.render().unwrap();
    assert!(!Rc::ptr_eq(&mesh, &meshes(&r, "base")[0]));
    r.apply_layer_edits([LayerEdit::remove_layer("base")]).unwrap();
    assert!(r.style.layers.is_empty() && r.bucket_inputs.is_empty() && meshes(&r, "base").is_empty());
}

#[test]
fn rejected_membership_patches_preserve_revision_generations_and_data() {
    let doc = style();
    let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
    let mut r = Renderer::from_style(&compiled, view());
    let before = r.render().unwrap();
    let old_index = index(&r, "base").clone();
    let source = json!({"type":"add-source","id":"new","source":doc["sources"]["tool"]});
    let add = json!({"type":"add-layer","id":"new","layer":{"id":"new","type":"fill","source":"new"}});
    for bad in [
        json!({"type":"remove-source","id":"base"}),
        json!({"type":"remove-layer","id":"missing"}),
        json!({"type":"add-source","id":"new","source":{"type":"geojson","data":{}}}),
        json!({"type":"add-layer","id":"bad","layer":{"id":"another","type":"background"}}),
        json!({"type":"add-layer","id":"bad","layer":{"id":"bad","type":"circle","source":"x"}}),
        json!({"type":"paint","id":"new","property":"fill-opacity","value":3}),
        json!({"type":"remove-source","id":"tool"}),
        json!({"type":"add-layer","id":"new","layer":{"id":"new","type":"background"}}),
    ] {
        let edits = json!([source, add, update("base", json!({"type":"FeatureCollection","features":[]})), bad]);
        assert!(r.apply_layer_edits_json(&patch(0, edits)).is_err());
        assert_eq!(r.style_revision, 0);
        assert!(Arc::ptr_eq(&r.style, &compiled.style));
        assert!(Arc::ptr_eq(&old_index, index(&r, "base")));
        assert!(!r.sources.contains_key("new"));
        assert!(r.render().unwrap() == before);
    }
    r.apply_layer_edits_json(&patch(0, json!([source, add]))).unwrap();
    assert_eq!(r.style.layers[2].index, 2);
}

#[test]
fn new_vector_layer_widens_decode_inputs_and_keeps_promoted_ids() {
    let doc = json!({"version":8,"sources":{"v":{"type":"vector","tiles":["tile"],"promoteId":{"towns":"code"}}},"layers":[]});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    let town = json!({"id":"town","type":"circle","source":"v","source-layer":"towns"});
    r.apply_layer_edits([crate::LayerEdit::add_layer(town, None)]).unwrap();
    assert_eq!(r.style.layers[0].promote_id.as_deref(), Some("code"));
    assert!(r.sources["v"].requirements().unwrap()["towns"].keys.contains("code"));
    r.enable_feature_queries();
    std::assert_matches!(r.sources["v"].requirements().unwrap()["towns"].keys, crate::PropertyKeys::All);
}

#[test]
fn added_line_and_symbol_layers_keep_query_attributes_across_reordering() {
    let doc = json!({"version":8,"sources":{"v":{"type":"vector","tiles":["tile"]}},"layers":[]});
    let mut r = Renderer::new(&doc.to_string(), view()).unwrap();
    r.enable_feature_queries();
    for (id, ty) in [("roads", "line"), ("labels", "symbol")] {
        let layer = json!({"id":id,"type":ty,"source":"v","source-layer":id});
        r.apply_layer_edits([crate::LayerEdit::add_layer(layer, None)]).unwrap();
        let inputs = &r.sources["v"].requirements().unwrap()[id];
        assert!(inputs.queryable);
        std::assert_matches!(inputs.keys, crate::PropertyKeys::All);
    }
    assert_eq!(r.style.symbols, [(1, 1)]);
    let label_id = r.style.layers[1].index;
    r.apply_layer_edits([crate::LayerEdit::remove_layer("roads")]).unwrap();
    assert_eq!(r.style.symbols, [(0, 0)]);
    assert_eq!(r.style.layers[0].index, label_id);
    r.apply_layer_edits([crate::LayerEdit::remove_layer("labels")]).unwrap();
    assert!(r.style.symbols.is_empty());
}

#[test]
fn staged_tile_sources_publish_with_their_consumers_and_retire_together() {
    let mut r = Renderer::new(&style().to_string(), view()).unwrap();
    let original = r.render().unwrap();
    let base = index(&r, "base").clone();
    let town = json!({"type":"add-layer","id":"town","layer":{"id":"town","type":"circle","source":"v","source-layer":"towns"}});
    let add = json!({"type":"add-source","id":"v","source":{"type":"vector","url":"test://metadata","promoteId":{"towns":"code"}}});
    let remove = json!({"type":"remove-source","id":"v"});
    let remove_layer = json!({"type":"remove-layer","id":"town"});
    r.apply_layer_edits_json(&patch(0, json!([town, add]))).unwrap();
    assert_eq!(r.style.layers[2].promote_id.as_deref(), Some("code"));
    assert!(r.sources["v"].requirements().unwrap()["towns"].keys.contains("code"));
    assert!(r.needs().iter().any(|req| req.url == "test://metadata"));
    r.provide("test://metadata", Some(br#"{"tiles":["test://tiles/{z}/{x}/{y}"]}"#));
    assert!(r.needs().iter().any(|req| req.url.starts_with("test://tiles/")));
    assert!(r.apply_layer_edits_json(&patch(1, json!([remove]))).is_err());
    assert_eq!(r.style_revision, 1);
    assert!(r.style.promote_ids.contains_key("v"));
    r.apply_layer_edits_json(&patch(1, json!([remove, remove_layer]))).unwrap();
    assert!(r.needs().is_empty() && !r.sources.contains_key("v") && !r.style.promote_ids.contains_key("v"));
    r.apply_layer_edits_json(&patch(
        2,
        json!([
            {"type":"add-source","id":"v","source":{"type":"raster","tiles":["test://raster/{z}/{x}/{y}"]}},
            {"type":"add-layer","id":"tile","layer":{"id":"tile","type":"raster","source":"v"}}
        ]),
    ))
    .unwrap();
    assert!(r.needs().iter().any(|req| req.url.starts_with("test://raster/")));
    r.apply_layer_edits_json(&patch(3, json!([remove,{"type":"remove-layer","id":"tile"}]))).unwrap();
    assert!(r.needs().is_empty());
    assert!(Arc::ptr_eq(&base, index(&r, "base")));
    assert!(r.render().unwrap() == original);
}

#[test]
fn added_geojson_sources_use_loader_filter_and_cluster_options() {
    let mut r = Renderer::new(&style().to_string(), view()).unwrap();
    let add = |id: &str, source: J| json!({"type":"add-source","id":id,"source":source});
    let remote = add("remote", json!({"type":"geojson","data":"test://points"}));
    for invalid in [
        json!({"type":"vector","tiles":[false]}),
        json!({"type":"raster","url":1}),
        json!({"type":"image","coordinates":[]}),
        json!({"type":"video","urls":["movie"],"coordinates":[[0,1],[1,1],[1,0],[0,0]]}),
        json!({"type":"custom"}),
        json!({"type":"geojson","data":"test://points","cluster":true,"clusterProperties":{"bad":["+",["get"]]}}),
        json!({"type":"geojson","data":"test://points","filter":["=="]}),
    ] {
        assert!(r.apply_layer_edits_json(&patch(0, json!([remote, add("bad", invalid)]))).is_err());
        assert!(r.needs().is_empty());
        assert_eq!(r.style_revision, 0);
    }
    let point = |n: i32| {
        json!({"type":"Feature","id":n,"properties":{"n":n},
        "geometry":{"type":"Point","coordinates":[0,0]}})
    };
    let data = json!({"type":"FeatureCollection","features":[point(1),point(2),point(3)]});
    let cluster = add(
        "cluster",
        json!({"type":"geojson","data":data,"filter":[">",["get","n"],1],
        "cluster":true,"clusterProperties":{"sum":["+",["get","n"]]}}),
    );
    r.apply_layer_edits_json(&patch(0, json!([remote, cluster]))).unwrap();
    assert!(r.needs().is_empty());
    r.apply_layer_edits_json(&patch(
        1,
        json!([
            {"type":"add-layer","id":"points","layer":{"id":"points","type":"circle","source":"remote"}}
        ]),
    ))
    .unwrap();
    assert!(r.needs().iter().any(|req| req.url == "test://points"));
    r.provide("test://points", Some(data.to_string().as_bytes()));
    assert_eq!(index(&r, "remote").tile(0, 0, 0).features.len(), 3);
    let tile = index(&r, "cluster").tile(0, 0, 0);
    assert_eq!(tile.features.len(), 1);
    assert_eq!(tile.features[0].properties.get("sum").unwrap().as_f64(), Some(5.));
    r.apply_layer_edits_json(&patch(
        2,
        json!([
            {"type":"remove-layer","id":"points"},
            {"type":"remove-source","id":"remote"},{"type":"remove-source","id":"cluster"}
        ]),
    ))
    .unwrap();
    assert!(!r.sources.contains_key("remote") && !r.sources.contains_key("cluster"));
}

#[test]
fn staged_and_initial_vector_sources_agree_on_promotion_and_tile_overrides() {
    let layer = json!({"id":"roads","type":"line","source":"v","source-layer":"roads"});
    for (promote, expected) in
        [(json!({"roads":"fid"}), Some("fid")), (json!({"towns":"id"}), Some("undefined")), (json!(""), None)]
    {
        let source = json!({"type":"vector","url":"test://tilejson","tiles":["test://inline/{z}/{x}/{y}"],
                            "maxzoom":3.75,"promoteId":promote});
        let style = json!({"version":8,"sources":{"v":source},"layers":[layer]});
        let view = View::tile(4, 2, 2, 512);
        let mut direct = Renderer::new(&style.to_string(), view).unwrap();
        let mut edited = Renderer::new(r#"{"version":8,"sources":{},"layers":[]}"#, view).unwrap();
        edited
            .apply_layer_edits_json(&patch(
                0,
                json!([
                    {"type":"add-layer","id":"roads","layer":layer},
                    {"type":"add-source","id":"v","source":source}
                ]),
            ))
            .unwrap();
        for r in [&mut direct, &mut edited] {
            assert_eq!(r.style.layers[0].promote_id.as_deref(), expected);
            assert_eq!(r.needs()[0].url, "test://tilejson");
            r.provide("test://tilejson", Some(br#"{"tiles":["remote"],"maxzoom":12,"scheme":"tms"}"#));
            assert_eq!(r.needs()[0].url, "test://inline/3/1/6");
        }
        assert_eq!(direct.needs(), edited.needs());
    }
}

#[test]
fn malformed_promote_map_keeps_valid_entries_only_for_lenient_styles() {
    let source = json!({"type":"vector","tiles":["tile"],"promoteId":{"towns":"code","other":1}});
    let layer = json!({"id":"towns","type":"circle","source":"v","source-layer":"towns"});
    let doc = json!({"version":8,"sources":{"v":source},"layers":[layer]});
    let r = Renderer::new(&doc.to_string(), view()).unwrap();
    assert_eq!(r.style.layers[0].promote_id.as_deref(), Some("code"));
    assert!(matches!(r.stage_source("v", source), Err(crate::Error::StyleDiagnostics(_))));
}

/// Replaces a source in place, without IDs, and compares pixels and queries with a new renderer.
#[test]
fn replacing_a_small_source_redraws_only_its_surroundings() {
    let mut seed = 7u32;
    let mut random = move |n: u32| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) % n
    };
    let layers = json!([
        {"id":"base","type":"fill","source":"base","paint":{"fill-color":"#fd8","fill-outline-color":"#333"}},
        {"id":"area","type":"fill","source":"tool","filter":["==",["geometry-type"],"Polygon"],
            "paint":{"fill-color":"rgba(0,80,255,0.4)"}},
        {"id":"line","type":"line","source":"tool","filter":["!=",["geometry-type"],"Point"],
            "paint":{"line-width":5,"line-color":"#063"}},
        {"id":"dot","type":"circle","source":"tool","filter":["==",["geometry-type"],"Point"],
            "paint":{"circle-radius":6,"circle-color":"red","circle-stroke-width":1.5}},
        {"id":"top","type":"line","source":"base","paint":{"line-width":2,"line-opacity":0.5}}
    ]);
    let cases = std::env::var("REPLACE_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(12);
    let (mut steps, mut partial) = (0, 0);
    for case in 0..cases {
        let queries = case % 2 == 1;
        let lng = [0., 179.5, -100.][case % 3];
        let view = View {
            center: [lng, 10.],
            zoom: 3. + random(30) as f64 / 10.,
            bearing: [0., 33.][case / 3 % 2],
            width: 256,
            height: 200,
            pixel_ratio: 1.,
            margin: 0,
            tiled: false,
        };
        let span = 200. / view.zoom.exp2();
        let mut geometry = || {
            let (x, y) =
                (lng + (random(200) as f64 / 100. - 1.) * span, 10. + (random(100) as f64 / 100. - 0.5) * span);
            let mut at = || {
                json!([
                    x + (random(100) as f64 / 100. - 0.5) * span / 6.,
                    y + (random(100) as f64 / 100. - 0.5) * span / 6.
                ])
            };
            let (a, b, c) = (at(), at(), at());
            match random(4) {
                0 | 1 => json!({"type":"Point","coordinates":a}),
                2 => json!({"type":"LineString","coordinates":[a,b,c]}),
                _ => json!({"type":"Polygon","coordinates":[[a,b,c,a]]}),
            }
        };
        let mut data = |step: usize| {
            let feature = |g: J| json!({"type":"Feature","properties":{},"geometry":g});
            match step % 6 {
                4 => geometry(),
                5 => json!({"type":"FeatureCollection","features":[feature(geometry()),feature(geometry())]}),
                _ => feature(geometry()),
            }
        };
        let open = |data: &J| {
            let mut doc = style();
            doc["sources"]["base"]["data"]["coordinates"] =
                json!([[[lng - 9., 2.], [lng + 9., 4.], [lng + 5., 17.], [lng - 9., 2.]]]);
            doc["sources"]["tool"]["data"] = data.clone();
            doc["layers"] = layers.clone();
            let mut r = Renderer::new(&doc.to_string(), view).unwrap();
            if queries {
                r.enable_feature_queries();
            }
            r
        };
        let mut r = open(&data(0));
        r.render().unwrap();
        assert!(r.kept.retained().is_none());
        for step in 0..10 {
            let next = data(step);
            r.apply_layer_edits_json(&patch(step as u64, json!([update("tool", next.clone())]))).unwrap();
            // Views across the antimeridian and the first edit of a renderer redraw everything.
            if case % 3 == 1 || step == 0 {
                assert!(r.kept.retained().is_none());
            } else {
                steps += 1;
            }
            partial += usize::from(r.kept.retained().is_some_and(|f| f.dirty.is_some()));
            let mut fresh = open(&next);
            assert!(r.render().unwrap() == fresh.render().unwrap(), "case {case} step {step}: {view:?} {next}");
            if queries {
                let all = r#"{"bounds":[0,0,256,200]}"#;
                let hits = |r: &mut Renderer| r.take_feature_index().unwrap().query_json(all).unwrap();
                assert_eq!(hits(&mut r), hits(&mut fresh), "case {case} step {step}: {next}");
            }
        }
    }
    assert!(partial * 10 > steps * 9, "{partial} of {steps} edits used the retained frame");
}

#[test]
fn replacing_a_large_clustered_or_labelled_source_redraws_the_frame() {
    let points = |n: usize, x: f64| {
        let features: Vec<_> = (0..n)
            .map(|i| json!({"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[x, i as f64 / 9.]}}))
            .collect();
        json!({"type":"FeatureCollection","features":features})
    };
    let circle = json!({"id":"dot","type":"circle","source":"tool"});
    let symbol = json!({"id":"dot","type":"symbol","source":"tool","minzoom":9,"layout":{"icon-image":"x"}});
    for (n, cluster, layer, expected) in [
        (super::MAX_REPLACED_FEATURES, false, &circle, true),
        (super::MAX_REPLACED_FEATURES + 1, false, &circle, false),
        (3, true, &circle, false),
        (3, false, &symbol, false),
    ] {
        let open = |x| {
            let mut doc = style();
            doc["sources"]["tool"] = json!({"type":"geojson","data":points(n, x),"cluster":cluster});
            doc["layers"][1] = layer.clone();
            let view = View { zoom: 3., center: [10., 1.], ..view() };
            Renderer::new(&doc.to_string(), view).unwrap()
        };
        let mut r = open(0.);
        // Any earlier interactive edit starts retaining frames.
        r.retained_policy.seen_interactive_edit = true;
        r.render().unwrap();
        assert!(r.kept.retained().is_some());
        r.apply_layer_edits_json(&patch(r.style_revision, json!([update("tool", points(n, 20.))]))).unwrap();
        assert_eq!(r.kept.retained().is_some(), expected, "{n} {cluster} {layer}");
        assert!(r.render().unwrap() == open(20.).render().unwrap());
    }
}

/// The patch lists only the moved polygon, but the state change makes the other one pickable.
#[test]
fn a_state_change_and_a_patch_in_one_frame_refresh_every_query_box() {
    let square = |id: u32, x: f64| {
        json!({"type":"Feature","id":id,"properties":{},"geometry":{"type":"Polygon",
            "coordinates":[[[x, 9.], [x + 1., 9.], [x + 1., 10.], [x, 10.], [x, 9.]]]}})
    };
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.write_header().unwrap().write_image_data(&[90, 90, 90, 255].repeat(4)).unwrap();
    }
    let open = |x: f64| {
        let mut doc = style();
        // Only tiles with more than 256 features are patched in place.
        let features: Vec<_> =
            [square(1, 7.), square(2, x)].into_iter().chain((3..303).map(|i| square(i, 12.))).collect();
        doc["sources"]["tool"]["data"] = json!({"type":"FeatureCollection","features":features});
        doc["layers"][1] = json!({"id":"area","type":"fill","source":"tool","paint":{
            "fill-pattern":["case",["boolean",["feature-state","on"],false],"dots",["==",["id"],2],"dots",""]}});
        let view = View { zoom: 4., center: [10., 10.], width: 200, height: 200, ..view() };
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        r.add_image("dots", &png, 1., false).unwrap();
        r.enable_feature_queries();
        r
    };
    let on = Some(r#"[{"source":"tool","id":1,"state":{"on":true}}]"#);
    let query = |r: &mut Renderer| r.take_feature_index().unwrap().query_json(r#"{"bounds":[0,0,200,200]}"#).unwrap();
    for patch_first in [true, false] {
        let mut r = open(8.);
        for x in [8.5, 9.] {
            r.update_geojson("tool", &[square(2, x)], &[]).unwrap();
            r.render().unwrap();
        }
        if patch_first {
            r.update_geojson("tool", &[square(2, 10.)], &[]).unwrap();
        }
        r.set_feature_states_json(on).unwrap();
        if !patch_first {
            r.update_geojson("tool", &[square(2, 10.)], &[]).unwrap();
        }
        let frame = r.kept.retained().unwrap();
        assert!(matches!(frame.dirty_sources["tool"], crate::retained::DirtyFeatures::Patched(_)));
        let mut fresh = open(10.);
        fresh.set_feature_states_json(on).unwrap();
        assert!(r.render().unwrap() == fresh.render().unwrap());
        assert_eq!(query(&mut r), query(&mut fresh), "patch_first = {patch_first}");
    }
}

// A kept frame reuses its elevation tiles until a new one arrives.
#[test]
fn partial_redraws_reuse_dem_tiles_until_they_change() {
    let tile = |step: usize| {
        let (rows, size) = (0..256, 256);
        let rgba: Vec<u8> =
            rows.flat_map(|y| (0..256).flat_map(move |x| [128, (x * step + y * 5) as u8, 0, 255])).collect();
        crate::encode_png(&rgba, size, size).unwrap()
    };
    let point =
        |x: f64| json!({"type":"Feature","id":1,"properties":{},"geometry":{"type":"Point","coordinates":[x,0]}});
    let style = |x: f64| {
        json!({"version":8,"sources":{
            "d":{"type":"raster-dem","encoding":"terrarium","tileSize":256,"tiles":["dem://{z}/{x}/{y}"]},
            "s":{"type":"geojson","data":{"type":"FeatureCollection","features":[point(x)]}}},
            "layers":[{"id":"shade","type":"hillshade","source":"d"},
                {"id":"relief","type":"color-relief","source":"d","paint":{"color-relief-opacity":0.5,
                    "color-relief-color":["interpolate",["linear"],["elevation"],0,"green",250,"white"]}},
                {"id":"p","type":"circle","source":"s","paint":{"circle-radius":9}}]})
    };
    let view = View { center: [0.0, 0.0], zoom: 1.2, tiled: false, ..View::tile(0, 0, 0, 256) };
    let load = |r: &mut Renderer, png: &[u8]| {
        while let needs = r.needs()
            && !needs.is_empty()
        {
            for need in needs {
                r.provide(&need.url, Some(png));
            }
        }
    };
    let (first, second) = (tile(3), tile(11));
    let mut r = Renderer::new(&style(0.0).to_string(), view).unwrap();
    load(&mut r, &first);
    r.render().unwrap();
    let mut kept = None;
    for (i, x) in [1.0, 3.0, 5.0, 7.0, 9.0, 11.0].into_iter().enumerate() {
        r.update_geojson("s", &[point(x)], &[]).unwrap();
        if i == 3 {
            r.expire();
            for need in r.stale() {
                r.provide(&need.url, Some(&second));
            }
        }
        let partial = r.kept.retained().is_some_and(|f| f.dirty.is_some());
        assert_eq!(partial, ![0, 3].contains(&i), "{i}");
        let mut fresh = Renderer::new(&style(x).to_string(), view).unwrap();
        load(&mut fresh, if i < 3 { &first } else { &second });
        assert!(r.render().unwrap() == fresh.render().unwrap(), "{i}");
        let tiles = r.kept.retained().unwrap().dems["d"].clone();
        let same = kept.replace(tiles.clone()).is_some_and(|before| Rc::ptr_eq(&before, &tiles));
        assert_eq!(same, partial, "{i}");
    }
}

#[test]
fn dem_tiles_cache_reuses_backfilled_tiles_across_pans_and_zooms() {
    let make_tile = |step: usize| {
        let size = 128;
        let rgba: Vec<u8> = (0..size)
            .flat_map(|y| (0..size).flat_map(move |x| [128, ((x * step + y * 3) & 255) as u8, 0, 255]))
            .collect();
        crate::encode_png(&rgba, size as u32, size as u32).unwrap()
    };
    let style = json!({
        "version": 8,
        "sources": {
            "d": {"type": "raster-dem", "encoding": "terrarium", "tileSize": 128, "tiles": ["dem://{z}/{x}/{y}"]}
        },
        "layers": [
            {"id": "shade", "type": "hillshade", "source": "d"},
            {"id": "relief", "type": "color-relief", "source": "d", "paint": {
                "color-relief-opacity": 0.4,
                "color-relief-color": ["interpolate", ["linear"], ["elevation"], 0, "green", 250, "white"]
            }}
        ]
    })
    .to_string();
    let load = |r: &mut Renderer, png: &[u8]| {
        while let needs = r.needs()
            && !needs.is_empty()
        {
            for need in needs {
                r.provide(&need.url, Some(png));
            }
        }
    };
    let (first, second) = (make_tile(3), make_tile(9));
    let v0 = View { center: [0.0, 0.0], zoom: 1.2, tiled: false, ..View::tile(0, 0, 0, 128) };
    let v1 = View { center: [2.0, 1.0], zoom: 1.25, ..v0 };
    let mut r = Renderer::new(&style, v0).unwrap();
    load(&mut r, &first);
    let _ = r.render().unwrap();
    let before: Vec<_> =
        r.sources["d"].dem_tiles().unwrap().borrow().iter().map(|(&k, (_, tile))| (k, Rc::clone(tile))).collect();
    assert!(!before.is_empty());

    // Pan and fractional zoom within the same integer DEM tile zoom reuses cached `Rc<DemTile>`.
    r.set_view(v1);
    load(&mut r, &first);
    let panned = r.render().unwrap();
    let mut fresh = Renderer::new(&style, v1).unwrap();
    load(&mut fresh, &first);
    assert_eq!(panned, fresh.render().unwrap());
    let after = r.sources["d"].dem_tiles().unwrap().borrow();
    for (k, tile) in &before {
        if let Some((_, current)) = after.get(k) {
            assert!(Rc::ptr_eq(tile, current), "expected cached DemTile reuse for {k:?}");
        }
    }
    drop(after);

    // Expiring and replacing tiles invalidates the cached `DemTile`s and matches a fresh render.
    r.expire();
    for need in r.stale() {
        r.provide(&need.url, Some(&second));
    }
    let updated = r.render().unwrap();
    let mut fresh2 = Renderer::new(&style, v1).unwrap();
    load(&mut fresh2, &second);
    assert_eq!(updated, fresh2.render().unwrap());
    let after2 = r.sources["d"].dem_tiles().unwrap().borrow();
    for (k, tile) in &before {
        if let Some((_, current)) = after2.get(k) {
            assert!(!Rc::ptr_eq(tile, current), "expected invalidated DemTile for {k:?}");
        }
    }
}
