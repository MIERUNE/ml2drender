//! Host filters run on tile features independently of the style's layer filters.
use crate::expression::{
    Expression, GlobalState,
    analysis::{Dependencies, PropertyKeys},
    compile_filter,
};
use crate::hash::HashMap;
use crate::{Error, J};
use serde_json::Map;
use std::collections::BTreeSet;
use std::sync::Arc;

/// Property of the style's root that hosts pass their source filters in. It is not part of the style specification.
pub(crate) const PROPERTY: &str = "ml2drender:source-filters";

type BySource = HashMap<String, Arc<SourceFilter>>;

#[derive(Clone)]
pub(crate) struct SourceFilters {
    by_id: Option<Arc<BySource>>,
    pub defaults: GlobalState,
}

pub(crate) struct SourceFilter {
    pub index: usize,
    pub expression: Expression,
    pub state_keys: BTreeSet<String>,
    properties: PropertyKeys,
}

impl SourceFilter {
    pub fn include_properties(&self, keys: &mut PropertyKeys) {
        if let PropertyKeys::Known(current) = keys {
            match &self.properties {
                PropertyKeys::Known(extra) => current.extend(extra.iter().cloned()),
                PropertyKeys::All => *keys = PropertyKeys::All,
            }
        }
    }
}

impl SourceFilters {
    pub fn get(&self, id: &str) -> Option<&Arc<SourceFilter>> {
        self.by_id.as_ref()?.get(id)
    }

    // Standalone VM filters either read the context or bind a fixed snapshot.
    // Supply defaults only where a non-null render override is absent.
    pub fn state(&self, overrides: Option<&GlobalState>) -> Option<GlobalState> {
        self.by_id.as_ref()?;
        let Some(overrides) = overrides else { return Some(self.defaults.clone()) };
        let mut state = overrides.clone();
        for (key, value) in self.defaults.values().iter() {
            if !value.is_null() && overrides.values().get(key).is_none_or(|v| v.is_null()) {
                state = state.with_value(key, value.clone());
            }
        }
        Some(state)
    }

    pub fn take(style: &mut J) -> Result<Map<String, J>, Error> {
        let filters = match style.as_object_mut().and_then(|root| root.shift_remove(PROPERTY)) {
            None | Some(J::Null) => return Ok(Map::new()),
            Some(J::Object(filters)) => filters,
            Some(_) => return Err(Error::Style("source filters must be an object of filters by source ID".into())),
        };
        for id in filters.keys() {
            if let Some(ty) = style["sources"][id]["type"].as_str()
                && !matches!(ty, "vector" | "geojson")
            {
                return Err(Error::Style(format!("filter of source {id:?}: a {ty} source has no features")));
            }
        }
        Ok(filters)
    }

    pub fn compile(filters: Map<String, J>, defaults: GlobalState) -> Result<Self, Error> {
        let filters = filters
            .into_iter()
            .enumerate()
            .map(|(index, (id, filter))| {
                let invalid = |reason: &str| Error::Style(format!("filter of source {id:?}: {reason}"));
                if !filter.is_boolean() && !filter.get(0).is_some_and(J::is_string) {
                    return Err(invalid("expected a boolean or a filter array"));
                }
                let compiled = compile_filter(&filter, None).map_err(|e| invalid(&e.to_string()))?;
                let camera = Dependencies::PITCH | Dependencies::BEARING | Dependencies::DISTANCE_FROM_CAMERA;
                if compiled.dependencies().intersects(camera | Dependencies::FEATURE_STATE) {
                    return Err(invalid("pitch, bearing, distance-from-center and feature-state are not available"));
                }
                Ok((
                    id,
                    Arc::new(SourceFilter {
                        index,
                        state_keys: compiled.global_state_keys(),
                        properties: compiled.property_keys(),
                        expression: compiled,
                    }),
                ))
            })
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(Self { by_id: (!filters.is_empty()).then(|| Arc::new(filters)), defaults })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, Data, LayerEdit, Renderer, View};
    use serde_json::json;

    const VIEW: View = View {
        center: [0., 0.],
        zoom: 0.,
        bearing: 0.,
        width: 256,
        height: 64,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };

    fn during_year() -> J {
        json!([
            "all",
            ["any", ["!", ["has", "start"]], ["<=", ["get", "start"], ["global-state", "year"]]],
            ["any", ["!", ["has", "end"]], [">", ["get", "end"], ["global-state", "year"]]]
        ])
    }

    fn point(x: i32, class: &str, years: [Option<i32>; 2]) -> J {
        let mut properties = json!({ "class": class });
        for (key, year) in ["start", "end"].into_iter().zip(years) {
            if let Some(year) = year {
                properties[key] = year.into();
            }
        }
        json!({"type":"Feature","properties":properties,"geometry":{"type":"Point","coordinates":[x, 0]}})
    }

    /// Points of two classes at longitudes from which `drawn` tells them apart.
    fn style(filters: J) -> J {
        let points = [
            point(-60, "a", [None, None]),
            point(-30, "a", [Some(1800), Some(1900)]),
            point(0, "b", [Some(1800), Some(1900)]),
            point(30, "a", [Some(1900), None]),
            point(60, "b", [None, Some(1850)]),
        ];
        let source = json!({"type":"geojson","data":{"type":"FeatureCollection","features":points}});
        let paint = json!({"circle-color":"red","circle-radius":4});
        json!({"version":8, "state":{"year":{"default":1870}}, PROPERTY:filters, "sources":{"s":source,"other":source},
        "layers":[
            {"id":"a","type":"circle","source":"s","filter":["==","class","a"],"paint":paint},
            {"id":"b","type":"circle","source":"s","filter":["==",["get","class"],"b"],"paint":paint}
        ]})
    }

    fn drawn(r: &mut Renderer) -> Vec<i32> {
        let image = r.render().unwrap();
        [-60, -30, 0, 30, 60]
            .into_iter()
            .filter(|lng| {
                let x = 128. + *lng as f64 * 512. / 360.;
                image[(32 * 256 + x as usize) * 4 + 1] == 0 && image[(32 * 256 + x as usize) * 4 + 3] != 0
            })
            .collect()
    }

    #[test]
    fn layers_draw_what_passes_their_own_filter_and_the_source_filter() {
        let mut r = Renderer::new(&style(J::Null).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0, 30, 60]);
        let mut r = Renderer::new(&style(json!({"s": during_year()})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        for (year, expected) in [(1800, &[-60, -30, 0, 60][..]), (1900, &[-60, 30]), (1700, &[-60, 60])] {
            r.set_global_state(Some(GlobalState::from_values(&json!({ "year": year })).unwrap()));
            assert_eq!(drawn(&mut r), expected, "{year}");
        }
        // Another source, and a filter in the older syntax.
        let mut r = Renderer::new(&style(json!({"other": false})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r).len(), 5);
        let mut r = Renderer::new(&style(json!({"s": ["!has", "start"]})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, 60]);
    }

    #[test]
    fn filter_state_changes_retain_only_the_current_view() {
        let style = style(json!({"s": during_year()})).to_string();
        let mut r = Renderer::new(&style, VIEW).unwrap();
        r.enable_feature_queries();
        let state = |year| Some(GlobalState::from_values(&json!({"year": year})).unwrap());
        let query =
            |r: &mut Renderer| r.take_feature_index().unwrap().query_json(r#"{"bounds":[0,0,256,64]}"#).unwrap();
        r.set_global_state(state(1800));
        assert_eq!(drawn(&mut r), [-60, -30, 0, 60]);
        assert!(r.kept.retained().is_none(), "the initial override can be a one-shot render");
        r.set_global_state_json(Some(r#"{"year":1800,"unused":true}"#)).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0, 60]);
        assert!(r.kept.retained().is_none(), "unrelated changes do not enable retention");
        for year in [1900, 1700, 1800] {
            r.set_global_state(state(year));
            assert!(r.kept.retained().is_none());
            let first = r.render_output(0).unwrap();
            let first_hits = query(&mut r);
            r.set_global_state(state(year));
            let next = r.render_output(0).unwrap();
            assert!(matches!(&next, crate::FrameOutput::Retained(_, Some(update)) if update.rects.is_empty()));
            assert_eq!(first.as_bytes(), next.as_bytes());
            assert_eq!(query(&mut r), first_hits);
            let mut fresh = Renderer::new(&style, VIEW).unwrap();
            fresh.enable_feature_queries();
            fresh.set_global_state(state(year));
            assert_eq!(next.as_bytes(), fresh.render().unwrap());
            assert_eq!(query(&mut fresh), first_hits);
        }
        r.set_view(View { zoom: 1., ..VIEW });
        r.render().unwrap();
        assert!(r.kept.retained().is_none());
    }

    #[test]
    fn checked_session_recolors_only_features_visible_in_the_current_year() {
        let mut doc = style(json!({"s": during_year()}));
        doc["transition"] = json!({"duration": 0});
        doc["layers"][0]["paint"]["circle-radius"] = json!(["case", ["has", "start"], 5, 4]);
        let mut r = Renderer::new_checked(&doc.to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        r.set_paint_property("a", "circle-color", "blue").unwrap();
        r.render().unwrap();
        for (year, visible) in [(1870, &[-60, -30, 0][..]), (1900, &[-60, 30][..])] {
            r.set_global_state_json(Some(&json!({"year":year}).to_string())).unwrap();
            assert_eq!(drawn(&mut r), visible);
            r.set_paint_property("a", "circle-color", "red").unwrap();
            let pixels = r.render_output(0).unwrap();
            assert!(matches!(&pixels, crate::FrameOutput::Retained(_, Some(update)) if !update.rects.is_empty()));
            r.invalidate_frame();
            assert!(pixels.as_bytes() == r.render().unwrap());
            r.set_paint_property("a", "circle-color", "blue").unwrap();
        }
    }

    #[test]
    fn edits_keep_the_source_filter() {
        let mut r = Renderer::new(&style(json!({"s": during_year()})).to_string(), VIEW).unwrap();
        r.set_filter("a", J::Null).unwrap();
        r.set_filter("b", false).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        r.set_filter("a", json!(["==", "class", "b"])).unwrap();
        assert_eq!(drawn(&mut r), [0]);
        let layer = |id| json!({"id":id,"type":"circle","source":"s","paint":{"circle-color":"red","circle-radius":4}});
        r.apply_layer_edits([LayerEdit::add_layer(layer("c"), None)]).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        let class = json!(["==", "class", "a"]);
        r.apply_layer_edits([
            LayerEdit::remove_layer("c"),
            LayerEdit::add_layer(layer("d"), None),
            LayerEdit::filter("d", class),
        ])
        .unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        r.set_filter("a", false).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30]);
        // The filters are the style's: another one has its own.
        r.set_style(&style(J::Null).to_string()).unwrap();
        assert_eq!(drawn(&mut r).len(), 5);
    }

    #[test]
    fn edits_to_defaults_survive_runtime_overrides() {
        let mut r = Renderer::new(&style(json!({"s": during_year()})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        r.apply_layer_edits([LayerEdit::set_state_default("year", 1900)]).unwrap();
        assert_eq!(drawn(&mut r), [-60, 30]);
        r.set_global_state_json(Some(r#"{"year":1800}"#)).unwrap();
        r.apply_layer_edits([LayerEdit::set_state_default("year", 1700)]).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0, 60]);
        r.set_global_state_json(Some(r#"{"year":null,"other":1}"#)).unwrap();
        assert_eq!(drawn(&mut r), [-60, 60]);
    }

    #[test]
    fn vector_tiles_keep_the_attributes_the_source_filter_reads() {
        let mut style = style(json!({"s": during_year()}));
        style["sources"]["s"] = json!({"type":"vector","tiles":["t"]});
        for layer in style["layers"].as_array_mut().unwrap() {
            layer["source-layer"] = json!("places");
        }
        let mut r = Renderer::new(&style.to_string(), VIEW).unwrap();
        assert!(matches!(r.sources["s"].data, Data::Tiled(_)));
        let keys = &r.sources["s"].requirements().unwrap()["places"].keys;
        assert!(["class", "start", "end"].iter().all(|key| keys.contains(key)));
        let layer = json!({"id":"water","type":"fill","source":"s","source-layer":"water"});
        r.apply_layer_edits([LayerEdit::add_layer(layer, None)]).unwrap();
        let keys = &r.sources["s"].requirements().unwrap()["water"].keys;
        assert!(keys.contains("start") && keys.contains("end"));
    }

    #[test]
    fn invalid_source_filters_are_rejected() {
        let error =
            |style: J| CompiledStyle::compile(&style.to_string()).err().map_or_else(String::new, |e| e.to_string());
        for filters in [
            json!([]),
            json!({"s": ["unknown"]}),
            json!({"s": []}),
            json!({"s": "bad"}),
            json!({"s": ["<", ["pitch"], 10]}),
            json!({"s": ["feature-state", "x"]}),
        ] {
            assert!(error(style(filters.clone())).contains("source"), "{filters}");
        }
        let mut raster = style(json!({"r": true}));
        raster["sources"]["r"] = json!({"type":"raster","tiles":["t"]});
        assert!(error(raster).contains("a raster source has no features"));
    }

    #[test]
    fn legacy_filters_keep_their_standalone_meaning() {
        let legacy = json!(["!=", "class", null]);
        let mut doc = style(json!({"s": during_year()}));
        doc["layers"][0]["filter"] = legacy.clone();
        let mut r = Renderer::new(&doc.to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        doc["layers"][0]["filter"] = json!(["==", "class", null]);
        let mut r = Renderer::new(&doc.to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [0]);
        let mut r = Renderer::new(&style(json!({"s": legacy})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0, 30, 60]);
    }
}
