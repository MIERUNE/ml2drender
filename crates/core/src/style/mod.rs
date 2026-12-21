//! Renderer-side layer metadata and tile filter sharing.

#[cfg(test)]
mod filter;
use crate::expression as ex;
use crate::render::raster::LayerBlend;
pub use ex::PropValue;
use serde_json::Value as J;
use std::rc::Rc;

pub struct Layer {
    pub blend: Option<LayerBlend>,
    pub promote_id: Option<String>,
    // Compile after filtering finds drawable features. Layers sharing layout can have different paint.
    pub line_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub fill_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub circle_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub text_paint_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub icon_paint_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub text_field_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub spec: ex::style::Layer,
    pub filter_batch: Option<Rc<ex::plan::FilterGroup>>,
}

impl Clone for Layer {
    // Detach a renderer from a shared CompiledStyle on the first successful edit.
    // Compiled expressions and filter batches are shared, plans are filled lazily.
    fn clone(&self) -> Self {
        let mut layer = Self::with_metadata(self.spec.clone(), self.filter_batch.clone(), self.blend);
        layer.promote_id = self.promote_id.clone();
        layer
    }
}

impl Layer {
    pub(crate) fn prepare(spec: ex::style::Layer, filter_batch: Option<Rc<ex::plan::FilterGroup>>) -> Self {
        // The opaque pass checks even hidden layers for a shader blend.
        let blend =
            spec.layer_type().layer_blend_key().is_none_or(|key| spec.paint(key).is_input_independent()).then(|| {
                blend_at(
                    &spec,
                    &ex::EvalContext::at_zoom(0.0).with_supported_script(&crate::symbol::is_supported_script),
                )
            });
        Self::with_metadata(spec, filter_batch, blend)
    }

    fn with_metadata(
        spec: ex::style::Layer,
        filter_batch: Option<Rc<ex::plan::FilterGroup>>,
        blend: Option<LayerBlend>,
    ) -> Self {
        Self {
            blend,
            promote_id: None,
            line_plan: Default::default(),
            fill_plan: Default::default(),
            circle_plan: Default::default(),
            text_paint_plan: Default::default(),
            icon_paint_plan: Default::default(),
            text_field_plan: Default::default(),
            filter_batch,
            spec,
        }
    }

    /// GL JS builds a bucket with the promoted ID after filtering and sorting
    /// against the original MVT feature. Keep the wire ID intact for export.
    pub fn promote_bucket_id(&self, feature: &mut ex::Feature) {
        let Some(key) = &self.promote_id else { return };
        let props = &feature.properties;
        feature.id = match props.get(key) {
            Some(value) => Some(crate::geojson::promoted_id(value.to_value())),
            None if props.get("cluster").is_some_and(|v| v.to_value().is_truthy()) => {
                props.get("cluster_id").map(|v| ex::Value::Number(v.to_value().to_js_number()))
            }
            None => None,
        };
    }
}

impl std::ops::Deref for Layer {
    type Target = ex::style::Layer;
    fn deref(&self) -> &Self::Target {
        &self.spec
    }
}

type StateReader = (usize, Option<ex::analysis::LayerGlobalStateKeys>);

fn state_reader(index: usize, layer: &Layer) -> Option<StateReader> {
    let keys = layer.global_state_keys();
    keys.as_ref().is_none_or(|k| !k.is_empty()).then_some((index, keys))
}

#[derive(Clone)]
pub struct Style {
    pub(crate) editor: Option<ex::style::LayerEditor>,
    pub sprites: Vec<crate::sprite::SpriteSpec>,
    pub glyphs: Option<String>,
    #[cfg(feature = "font-faces")]
    pub font_faces: Option<Rc<crate::symbol::opentype::FontFaces>>,
    pub layers: Vec<Layer>,
    // Only layers that read global state or could not be fully compiled.
    pub state_readers: Vec<StateReader>,
    // (layer index, placement group), in drawing order.
    pub symbols: Vec<(usize, usize)>,
    /// Compiled root `projection` section, if declared in the style.
    pub projection: Option<Rc<ex::style::RootProperties<ex::style::Projection>>>,
    pub(crate) atmosphere: Option<Rc<crate::render::atmosphere::Atmosphere>>,
    /// Global state keys read by `projection.type`.
    pub projection_state_keys: std::collections::BTreeSet<String>,
}

pub fn blend_at(layer: &ex::style::Layer, ctx: &ex::EvalContext) -> LayerBlend {
    layer
        .layer_type()
        .layer_blend_key()
        .and_then(|key| LayerBlend::parse(layer.paint(key).evaluate(ctx).as_str()?))
        .unwrap_or(LayerBlend::Normal)
}

impl Style {
    pub fn script_check(&self) -> &dyn Fn(&str) -> bool {
        #[cfg(feature = "font-faces")]
        if let Some(faces) = &self.font_faces {
            return &*faces.supported_script;
        }
        &crate::symbol::is_supported_script
    }

    pub fn parse(json: J) -> Self {
        // Keep lenient rendering of malformed styles without exposing ambiguous edits.
        let editor = ex::style::LayerEditor::new(&json).ok();
        let (layers, symbols) = match &editor {
            Some(editor) => Self::prepare_layers(editor.layers()),
            None => Self::prepare_layers(&ex::style::CompiledLayers::compile(&json).0),
        };
        let state_readers = layers.iter().enumerate().filter_map(|(i, layer)| state_reader(i, layer)).collect();
        let sprites = crate::sprite::SpriteSpec::parse(&json["sprite"]);
        let glyphs = json["glyphs"].as_str().map(str::to_owned);
        let projection = ex::style::RootProperties::from_style(&json).map(Rc::new);
        let projection_state_keys = projection
            .as_ref()
            .and_then(|root| root.get(ex::style::Projection::Type))
            .map(PropValue::global_state_keys)
            .unwrap_or_default();
        Style {
            sprites,
            glyphs,
            #[cfg(feature = "font-faces")]
            font_faces: crate::symbol::opentype::FontFaces::parse(&json["font-faces"]).map(Rc::new),
            layers,
            state_readers,
            symbols,
            projection,
            projection_state_keys,
            atmosphere: crate::render::atmosphere::Atmosphere::compile(&json).map(Rc::new),
            editor,
        }
    }

    // Only the edited layer can change its inputs. Peers keep their indices
    // even if the edit splits or joins a layout group.
    pub(crate) fn update_state_reader(&mut self, index: usize) {
        let at = self.state_readers.binary_search_by_key(&index, |(i, _)| *i);
        match (at, state_reader(index, &self.layers[index])) {
            (Ok(i), Some(entry)) => self.state_readers[i] = entry,
            (Ok(i), None) => {
                self.state_readers.remove(i);
            }
            (Err(i), Some(entry)) => self.state_readers.insert(i, entry),
            (Err(_), None) => {}
        }
    }

    fn prepare_layers(compiled: &ex::style::CompiledLayers) -> (Vec<Layer>, Vec<(usize, usize)>) {
        let mut layers: Vec<Layer> = Vec::with_capacity(compiled.len());
        let filter_groups = compiled.filter_groups();
        let mut symbols = Vec::new();
        for (spec, filter_batch) in compiled.iter().cloned().zip(filter_groups) {
            if spec.layer_type() == &ex::style::LayerType::Symbol {
                symbols.push((layers.len(), spec.layout_zoom_group_index()));
            }
            layers.push(Layer::prepare(spec, filter_batch.map(Rc::new)));
        }
        (layers, symbols)
    }

    pub fn is_identity_with_state(&self, zoom: f64, global_state: Option<&ex::GlobalState>) -> bool {
        let Some(root) = &self.projection else { return false };
        let mut env = ex::Environment::at_zoom(zoom).with_supported_script(self.script_check());
        if let Some(state) = global_state {
            env = env.with_global_state(state.clone());
        }
        root.evaluate(ex::style::Projection::Type, &env).as_ref().and_then(ex::Value::as_str) == Some("identity")
    }

    /// MapLibre GL JS's `globeness` (0 = flat Web Mercator, 1 = vertical-perspective globe,
    /// 0..1 = transition between them) for the style's `projection.type` at `zoom`.
    #[cfg(test)]
    pub fn globeness(&self, zoom: f64) -> f64 {
        self.globeness_with_state(zoom, None)
    }

    pub fn globeness_with_state(&self, zoom: f64, state: Option<&ex::GlobalState>) -> f64 {
        let mut env = ex::Environment::at_zoom(zoom).with_supported_script(self.script_check());
        if let Some(state) = state {
            env = env.with_global_state(state.clone());
        }
        let Some(val) = self.projection.as_ref().and_then(|p| p.evaluate(ex::style::Projection::Type, &env)) else {
            return 0.0;
        };
        let name_globeness = |name: &str| match name {
            "vertical-perspective" => 1.0,
            // MapLibre GL JS expands `"globe"` to `["interpolate", ["linear"], ["zoom"], 11, "vertical-perspective", 12, "mercator"]`.
            "globe" => (12.0 - zoom).clamp(0.0, 1.0),
            _ => 0.0,
        };
        match &val {
            ex::Value::String(name) => name_globeness(name),
            ex::Value::ProjectionDefinition(def) => {
                let from = name_globeness(&def.from);
                let to = name_globeness(&def.to);
                (from + (to - from) * def.transition).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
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
                assert_eq!(layer.blend, Some(blend_at(layer, &ex::EvalContext::at_zoom(zoom))));
            }
        }
    }

    #[test]
    fn symbol_placement_uses_resolved_layout_and_child_paint() {
        let style = Style::parse(serde_json::json!({"layers":[
            {"id":"skip"},
            {"id":"base","type":"fill","source":"s"},
            {"id":"a","type":"symbol","source":"s","layout":{"text-field":"{name}","text-overlap":"always"}},
            {"id":"b","type":"symbol","source":"s","layout":{"text-field":["literal","{name}"]}},
            {"id":"child-a","ref":"a","paint":{"text-color":"red"}},
            {"id":"child-b","ref":"b"},
            {"id":"later","type":"symbol","source":"s","minzoom":5,"layout":{"text-field":"{name}","text-overlap":"always"}}
        ]}));
        assert_eq!(style.symbols, [(1, 1), (2, 2), (3, 1), (4, 2), (5, 5)]);
        let child = &style.layers[3];
        assert!(child.layout_properties().is_set(crate::expression::style::Layout::TextOverlap));
        assert!(child.layout_properties().resolves_tokens(crate::expression::style::Layout::TextField));
        assert!(child.paint_properties().is_set(crate::expression::style::Paint::TextColor));
        assert!(!style.layers[4].layout_properties().resolves_tokens(crate::expression::style::Layout::TextField));
    }

    #[test]
    fn global_state_layout() {
        let s = Style::parse(serde_json::json!({
            "version": 8, "state": {"limit": {"default": 5}}, "sources": {},
            "layers": [{"id": "l", "type": "line", "source": "x", "layout": {"line-miter-limit": ["global-state", "limit"]}}]
        }));
        let v = s.layers[0]
            .layout(crate::expression::style::Layout::LineMiterLimit)
            .evaluate(&ex::EvalContext::at_zoom(5.0));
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
