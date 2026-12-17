//! Renderer-side layer metadata and tile filter sharing.

mod filter;
pub(crate) mod memo;
use crate::expression as ex;
use crate::hash::HashMap;
pub use ex::PropValue;
use serde_json::Value as J;

pub struct Layer {
    raw_index: Option<usize>,
    // Compile after filtering finds drawable lines. Layers sharing layout can have different paint.
    pub line_plan: std::sync::OnceLock<Option<Box<ex::plan::PropertyPlan>>>,
    pub spec: ex::style::Layer,
    pub filter_memo: Option<std::sync::Arc<memo::Group>>,
    pub filter_batch: Option<filter::BatchSlot>,
    pub filter_slot: Option<filter::FilterSlot>,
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
                filter_slot: None,
                filter_memo: None,
                filter_batch: None,
                spec,
            });
        }
        filter::group_equalities(&mut layers);
        memo::group(&mut layers);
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
    fn batch_filters_stay_within_one_source_layer_and_skip_shared_layouts() {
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
        assert!(std::rc::Rc::ptr_eq(&a.filters, &b.filters));
        assert_ne!(a.slot, b.slot);
        assert!([c, d, e, f, g].iter().all(|l| l.filter_batch.is_none()));
        assert!(f.filter_slot.is_some() && g.filter_slot.is_some());
    }

    #[test]
    fn filter_masks_split_at_word_boundaries() {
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
            assert_eq!(batch.id, i / 32 * 32);
            assert_eq!(batch.slot, i % 32);
            assert_eq!(batch.filters.filter_count(), if i < 32 { 32 } else { 2 });
        }
    }

    #[test]
    fn filters_share_only_across_layouts_of_one_source_layer_and_key() {
        let style = Style::parse(serde_json::json!({"version": 8, "layers": [
            {"id": "a", "type": "line", "source": "s", "source-layer": "roads", "filter": ["==", "class", 1]},
            {"id": "b", "type": "line", "source": "s", "source-layer": "roads", "filter": ["==", "class", 2]},
            {"id": "c", "type": "line", "source": "t", "source-layer": "roads", "filter": ["==", "class", 2]},
            {"id": "d", "type": "line", "source": "s", "source-layer": "water", "filter": ["==", "class", 2]},
            {"id": "e", "type": "line", "source": "s", "source-layer": "roads", "filter": ["==", "type", 2]},
            {"id": "f", "ref": "e", "paint": {"line-color": "red"}}
        ]}));
        let [a, b, rest @ ..] = style.layers.as_slice() else { unreachable!() };
        let (a, b) = (a.filter_slot.as_ref().unwrap(), b.filter_slot.as_ref().unwrap());
        assert!(std::rc::Rc::ptr_eq(&a.group, &b.group));
        assert_ne!(a.slot, b.slot);
        assert!(rest.iter().all(|layer| layer.filter_slot.is_none()));
    }
}
