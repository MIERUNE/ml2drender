//! Renderer-side layer metadata and tile filter sharing.

#[cfg(test)]
mod filter;
use crate::expression as ex;
use crate::hash::HashMap;
use crate::render::raster::LayerBlend;
pub use ex::PropValue;
use serde_json::Value as J;

pub struct Layer {
    raw_index: Option<usize>,
    pub blend: Option<LayerBlend>,
    // Compile after filtering finds drawable lines. Layers sharing layout can have different paint.
    pub line_plan: std::sync::OnceLock<Option<Box<ex::plan::PropertyPlan>>>,
    pub spec: ex::style::Layer,
    pub filter_batch: Option<ex::plan::FilterGroup>,
}

impl std::ops::Deref for Layer {
    type Target = ex::style::Layer;
    fn deref(&self) -> &Self::Target {
        &self.spec
    }
}

pub struct Style {
    pub json: J,
    pub layers: Vec<Layer>,
    // (layer index, placement group), in drawing order.
    pub symbols: Vec<(usize, usize)>,
}

pub fn blend_at(layer: &ex::style::Layer, zoom: f64) -> LayerBlend {
    layer
        .layer_type()
        .layer_blend_key()
        .and_then(|key| LayerBlend::parse(layer.paint(key).evaluate(&ex::EvalContext::at_zoom(zoom)).as_str()?))
        .unwrap_or(LayerBlend::Normal)
}

impl Style {
    pub fn parse(json: J) -> Self {
        // Keep the first match, including for duplicate IDs and layers skipped below.
        let mut raw_by_id = HashMap::default();
        for (i, layer) in json["layers"].as_array().into_iter().flatten().enumerate() {
            if let Some(id) = layer["id"].as_str() {
                raw_by_id.entry(id).or_insert(i);
            }
        }

        // The renderer keeps styles fixed. Bind state defaults at compile time.
        let (compiled, _) = ex::style::CompiledLayers::compile(&json);
        let mut layers: Vec<Layer> = Vec::with_capacity(compiled.len());
        let filter_groups = compiled.filter_groups();
        // Group the original declarations once. Keep missing keys distinct from explicit
        // null and compare before resolving refs, just as symbol placement does.
        let mut groups = HashMap::default();
        let mut symbols = Vec::new();
        for (spec, filter_batch) in compiled.into_iter().zip(filter_groups) {
            let raw_index = raw_by_id.get(spec.id()).copied();
            if spec.layer_type() == &ex::style::LayerType::Symbol {
                let raw = raw_index.map_or(&J::Null, |i| &json["layers"][i]);
                let key = ["type", "source", "source-layer", "minzoom", "maxzoom", "filter", "layout"]
                    .map(|field| raw.get(field));
                let next = groups.len();
                symbols.push((layers.len(), *groups.entry(key).or_insert(next)));
            }
            // The opaque pass checks even hidden layers for a shader blend.
            let blend = spec
                .layer_type()
                .layer_blend_key()
                .is_none_or(|key| spec.paint(key).is_input_independent())
                .then(|| blend_at(&spec, 0.0));
            layers.push(Layer { raw_index, blend, line_plan: Default::default(), filter_batch, spec });
        }
        Style { json, layers, symbols }
    }

    /// Original declaration before resolving `ref`, for checks such as "was this property set".
    pub fn layer_json(&self, layer: &Layer) -> &J {
        layer.raw_index.map_or(&J::Null, |i| &self.json["layers"][i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_preparation_matches_direct_evaluation() {
        let style = Style::parse(serde_json::json!({"layers":[
            {"id":"fixed","type":"fill","source":"s","paint":{"fill-layer-blend":"multiply"}},
            {"id":"vary","type":"fill","source":"s","paint":{
                "fill-layer-blend":["step",["zoom"],"normal",10,"screen"]
            }}
        ]}));
        assert_eq!(style.layers[0].blend, Some(LayerBlend::Multiply));
        // Layer blend has no expression support in the current spec. Use the
        // compiled property (including its fallback), never the raw declaration.
        for zoom in [9.0, 10.0] {
            for layer in &style.layers {
                assert_eq!(layer.blend, Some(blend_at(layer, zoom)));
            }
        }
    }

    #[test]
    fn symbol_groups_match_original_placement_keys() {
        let style = Style::parse(serde_json::json!({"layers":[
            {"id":"a","type":"symbol","source":"s","layout":{"text-field":"x"}},
            {"id":"b","type":"symbol","source":"s","layout":{"text-field":"x"},"paint":{"text-color":"red"}},
            {"id":"c","type":"symbol","source":"s","layout":{"text-field":"y"}},
            {"id":"d","type":"symbol","source":"s","layout":{"text-field":"x"},"minzoom":0},
            {"id":"e","type":"symbol","source":"s","layout":{"text-field":"x"},"filter":["has","x"]},
            {"id":"f","type":"symbol","source":"s"},
            {"id":"g","type":"symbol","source":"s","layout":null},
            {"id":"h","ref":"a"},
            {"id":"i","ref":"b"}
        ]}));
        assert_eq!(style.layers.len(), 9);
        assert_eq!(style.symbols.len(), 9);
        for &(i, first) in &style.symbols {
            for &(j, second) in &style.symbols {
                let (a, b) = (&style.layers[i], &style.layers[j]);
                let same = ["type", "source", "source-layer", "minzoom", "maxzoom", "filter", "layout"]
                    .iter()
                    .all(|k| style.layer_json(a).get(*k) == style.layer_json(b).get(*k));
                assert_eq!(first == second, same, "{} vs {}", a.id(), b.id());
            }
        }
    }

    #[test]
    fn raw_declarations_keep_the_first_match_before_ref_resolution() {
        let style = Style::parse(serde_json::json!({"layers": [
            {"id":"skip"},
            {"id":"parent","type":"fill"},
            {"id":"child","ref":"parent"},
            {"id":"child","type":"line"},
            {"type":"circle"}
        ]}));
        assert_eq!(style.layer_json(&style.layers[0])["type"], "fill");
        for layer in &style.layers[1..3] {
            let raw = style.layer_json(layer);
            assert_eq!(raw["ref"], "parent");
            assert!(raw.get("type").is_none());
        }
        assert!(style.layer_json(&style.layers[3]).is_null());
    }

    #[test]
    fn global_state_layout() {
        let s = Style::parse(serde_json::json!({
            "version": 8, "state": {"limit": {"default": 5}}, "sources": {},
            "layers": [{"id": "l", "type": "line", "source": "x", "layout": {"line-miter-limit": ["global-state", "limit"]}}]
        }));
        let v = s.layers[0].layout("line-miter-limit").evaluate(&ex::EvalContext::at_zoom(5.0));
        assert_eq!(v.as_f64(), Some(5.0));
    }

    #[test]
    fn batch_filters_stay_within_one_source_layer_and_share_identical_layouts() {
        let style = Style::parse(serde_json::json!({"version":8,"layers":[
            {"id":"a","type":"line","source":"s","source-layer":"roads","filter":["has","a"]},
            {"id":"b","type":"line","source":"s","source-layer":"roads","filter":["has","b"]},
            {"id":"c","type":"line","source":"other","source-layer":"roads","filter":["has","c"]},
            {"id":"d","type":"line","source":"s","source-layer":"water","filter":["has","d"]},
            {"id":"e","ref":"d","paint":{"line-width":2}},
            {"id":"f","type":"line","source":"s","source-layer":"roads","filter":["==","kind",1]},
            {"id":"g","type":"line","source":"s","source-layer":"roads","filter":["==","kind",2]}
        ]}));
        let [a, b, c, d, e, f, g] = style.layers.as_slice() else { unreachable!() };
        let (a, b) = (a.filter_batch.as_ref().unwrap(), b.filter_batch.as_ref().unwrap());
        assert_eq!(a.index(), b.index());
        assert_ne!(a.slot(), b.slot());
        assert_eq!(a.index(), f.filter_batch.as_ref().unwrap().index());
        assert_eq!(a.index(), g.filter_batch.as_ref().unwrap().index());
        assert_ne!(a.index(), c.filter_batch.as_ref().unwrap().index());
        assert_ne!(a.index(), d.filter_batch.as_ref().unwrap().index());
        assert_eq!(d.filter_batch.as_ref().unwrap().slot(), e.filter_batch.as_ref().unwrap().slot());
    }

    #[test]
    fn matching_has_no_word_boundary() {
        let layers: Vec<_> = (0..34)
            .map(|i| {
                serde_json::json!({
                    "id": i.to_string(), "type": "circle", "source": "points",
                    "filter": ["has", format!("field{i}")]
                })
            })
            .collect();
        let style = Style::parse(serde_json::json!({"layers": layers}));
        for (i, layer) in style.layers.iter().enumerate() {
            let batch = layer.filter_batch.as_ref().unwrap();
            assert_eq!(batch.index(), 0);
            assert_eq!(batch.slot(), i);
        }
    }

    #[test]
    fn visible_selection_preserves_layer_positions_across_zoom_changes() {
        let style = Style::parse(serde_json::json!({"layers":[
            {"id":"low","type":"line","source":"s","maxzoom":10,"filter":["has","x"]},
            {"id":"high","type":"line","source":"s","minzoom":10,"filter":["has","x"]},
            {"id":"always","type":"line","source":"s","filter":["has","y"]},
            {"id":"id","type":"line","source":"s","filter":["==",["id"],1]}
        ]}));
        let group = style.layers[0].filter_batch.as_ref().unwrap();
        let props = ex::Properties::Object(std::sync::Arc::new(
            [("x".into(), ex::Value::Null), ("y".into(), ex::Value::Null)].into_iter().collect(),
        ));
        for zoom in [9., 9.5, 10., 9.] {
            let hits = group.evaluate_many(&ex::Environment::at_zoom(zoom), std::slice::from_ref(&props), |p| {
                (p, ex::GeometryType::Point)
            });
            assert_eq!(hits.features(0).len(), usize::from(zoom < 10.));
            assert_eq!(hits.features(1).len(), usize::from(zoom >= 10.));
            assert_eq!(hits.features(2), [0]);
        }
        assert!(style.layers[3].filter_batch.is_none());
    }
}
