//! Compare a long-lived source filter with independently prefiltered input.

use super::{cases, geojson};
use crate::{Renderer, View, mvt, source_filters::PROPERTY};
use proptest::prelude::*;
use serde_json::{Value, json};

fn open(features: &[Value], vector: bool, default_year: i32, filtered: bool) -> Renderer {
    let data = json!({"type":"FeatureCollection", "features":features});
    let mut style = json!({
        "version":8, "state":{"year":{"default":default_year}},
        "sources":{"s":{"type":"geojson","data":data}},
        "layers":[
            {"id":"a","type":"circle","source":"s","filter":["==","class",0],"paint":{"circle-color":"red"}},
            {"id":"b","type":"circle","source":"s","filter":["==",["get","class"],1],"paint":{"circle-color":"blue"}}
        ]
    });
    if filtered {
        style[PROPERTY] = json!({"s":["all",
            ["any",["!",["has","start"]],["<=",["get","start"],["global-state","year"]]],
            ["any",["!",["has","end"]],[">",["get","end"],["global-state","year"]]]
        ]});
    }
    if vector {
        style["sources"]["s"] = json!({"type":"vector","tiles":["tile"]});
        for layer in style["layers"].as_array_mut().unwrap() {
            layer["source-layer"] = json!("places");
        }
    }
    let view = View { center: [0., 0.], zoom: 0., width: 128, height: 32, tiled: false, ..View::tile(0, 0, 0, 512) };
    let mut r = Renderer::new(&style.to_string(), view).unwrap();
    r.enable_feature_queries();
    if vector {
        let mut layer = geojson::index(&data).tile(0, 0, 0);
        layer.name = "places".into();
        assert_eq!(r.needs()[0].url, "tile");
        r.provide("tile", Some(&mvt::encode(&[layer])));
    }
    assert!(r.needs().is_empty());
    r
}

fn hits(r: &mut Renderer) -> Vec<Value> {
    let result = r.take_feature_index().unwrap().query_json(r#"{"bounds":[0,0,128,32]}"#).unwrap();
    serde_json::from_str(&result).unwrap()
}

proptest! {
    #![proptest_config(cases(32))]

    #[test]
    fn source_filter_matches_prefiltered_data(
        vector in any::<bool>(),
        boundary in 1500..=2000i32,
        extra in prop::collection::vec((0..3, prop::option::of(-3..=3), prop::option::of(-3..=3)), 0..7),
        years in prop::collection::vec(-4..=4, 0..5),
    ) {
        // Always exercise an inclusive start and exclusive end, even after shrinking.
        let periods = [(0, Some(0), None), (1, None, Some(0))].into_iter().chain(extra);
        let features: Vec<_> = periods.enumerate().map(|(i, (class, start, end))| {
            let mut props = json!({"class":class});
            if let Some(delta) = start { props["start"] = json!(boundary + delta); }
            if let Some(delta) = end { props["end"] = json!(boundary + delta); }
            json!({"type":"Feature","id":i+1,"properties":props,
                   "geometry":{"type":"Point","coordinates":[i as i32 * 10 - 35,0]}})
        }).collect();
        let default = boundary - 1;
        let mut cached = open(&features, vector, default, true);
        let states = [None, Some(0), Some(0)].into_iter().chain(years.into_iter().map(Some)).chain([Some(-1), Some(0), None]);
        for delta in states {
            let year = delta.map_or(default, |d| boundary + d);
            let state = delta.map(|_| json!({"year":year}).to_string());
            cached.set_global_state_json(state.as_deref()).unwrap();
            let visible: Vec<_> = features.iter().filter(|f| {
                let p = &f["properties"];
                p["start"].as_i64().is_none_or(|s| s <= i64::from(year))
                    && p["end"].as_i64().is_none_or(|e| i64::from(year) < e)
            }).cloned().collect();
            let mut fresh = open(&visible, vector, default, false);
            prop_assert!(cached.render().unwrap() == fresh.render().unwrap(), "pixels at {year}");
            // The last occurrence component indexes the input tile. Undo the
            // reference tile's compaction using the original one-based IDs.
            let mut expected = hits(&mut fresh);
            for hit in &mut expected {
                let index = hit["occurrence"][4].as_u64().unwrap() as usize;
                hit["occurrence"][4] = json!(visible[index]["id"].as_u64().unwrap() - 1);
            }
            prop_assert_eq!(hits(&mut cached), expected, "hits at {}", year);
        }
    }
}
