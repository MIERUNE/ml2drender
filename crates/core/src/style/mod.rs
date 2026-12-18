//! Renderer-side layer metadata and tile filter sharing.

mod filter;
use crate::expression as ex;
use crate::hash::HashMap;
pub use ex::PropValue;
pub(crate) use filter::Selection;
use serde_json::Value as J;
use std::rc::Rc;

pub struct Layer {
    raw_index: Option<usize>,
    // Compile after filtering finds drawable lines. Layers sharing layout can have different paint.
    pub line_plan: std::sync::OnceLock<Option<Box<ex::plan::PropertyPlan>>>,
    pub spec: Rc<ex::style::Layer>,
    pub filter_batch: Option<filter::BatchSlot>,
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
        for spec in compiled {
            layers.push(Layer {
                raw_index: raw_by_id.get(spec.id()).copied(),
                line_plan: Default::default(),
                filter_batch: None,
                spec: Rc::new(spec),
            });
        }
        filter::group_compiled(&mut layers);
        Style { json, layers }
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
        assert!(Rc::ptr_eq(&a.group, &b.group));
        assert_ne!(a.slot, b.slot);
        assert!(Rc::ptr_eq(&a.group, &f.filter_batch.as_ref().unwrap().group));
        assert!(Rc::ptr_eq(&a.group, &g.filter_batch.as_ref().unwrap().group));
        assert!(!Rc::ptr_eq(&a.group, &c.filter_batch.as_ref().unwrap().group));
        assert!(!Rc::ptr_eq(&a.group, &d.filter_batch.as_ref().unwrap().group));
        assert_eq!(d.filter_batch.as_ref().unwrap().slot, e.filter_batch.as_ref().unwrap().slot);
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
            assert_eq!(batch.id, 0);
            assert_eq!(batch.slot, i);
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
        let group = &style.layers[0].filter_batch.as_ref().unwrap().group;
        let low = group.visible(9.);
        assert!(Rc::ptr_eq(&low, &group.visible(9.5)));
        let high = group.visible(10.);
        assert_eq!(low.position(0), Some(0));
        assert_eq!(high.position(0), None);
        assert_eq!(low.position(1), None);
        assert_eq!(high.position(1), Some(0));
        assert_eq!(high.position(2), Some(1));
        assert!(style.layers[3].filter_batch.is_none());
    }
}
