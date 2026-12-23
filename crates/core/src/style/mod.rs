//! Renderer-side layer metadata and tile filter sharing.

#[cfg(test)]
mod filter;
use crate::expression as ex;
use crate::hash::HashMap;
use crate::render::raster::LayerBlend;
use crate::transition::{PartialTransition, TransitionTiming};
pub use ex::PropertyValue;
use serde_json::Value as J;
use std::rc::Rc;

pub struct Layer {
    // Stable slots in this renderer. Only the position in Style.layers denotes draw order.
    pub index: usize,
    pub bucket_id: usize,
    pub filter_id: usize,
    pub blend: Option<LayerBlend>,
    pub promote_id: Option<String>,
    pub paint_transitions: HashMap<ex::style::Paint, PartialTransition>,
    // Compile after filtering finds drawable features. Layers sharing layout can have different paint.
    pub line_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub fill_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub circle_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub text_paint_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub icon_paint_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub icon_sort_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub text_field_plan: std::sync::OnceLock<Box<ex::plan::PropertyPlan>>,
    pub spec: ex::style::Layer,
    pub filter_batch: Option<Rc<ex::plan::FilterGroup>>,
}

impl Clone for Layer {
    // Detach a renderer from a shared CompiledStyle on the first successful edit.
    // Compiled expressions and filter batches are shared, plans are filled lazily.
    fn clone(&self) -> Self {
        let mut layer = Self::with_metadata(self.index, self.spec.clone(), self.filter_batch.clone(), self.blend);
        layer.bucket_id = self.bucket_id;
        layer.filter_id = self.filter_id;
        layer.promote_id = self.promote_id.clone();
        layer.paint_transitions = self.paint_transitions.clone();
        layer
    }
}

impl Layer {
    pub(crate) fn transitions(raw: &J) -> HashMap<ex::style::Paint, PartialTransition> {
        let mut map = HashMap::default();
        if let Some(paint) = raw.get("paint").and_then(J::as_object) {
            for (k, v) in paint {
                if let Some(base) = k.strip_suffix("-transition")
                    && let Some(key) = <ex::style::Paint as ex::style::Key>::from_name(base)
                    && let Some(tr) = PartialTransition::parse(v)
                {
                    map.insert(key, tr);
                }
            }
        }
        map
    }

    pub(crate) fn prepare(
        index: usize,
        spec: ex::style::Layer,
        filter_batch: Option<Rc<ex::plan::FilterGroup>>,
    ) -> Self {
        // The opaque pass checks even hidden layers for a shader blend.
        let blend = match spec.layer_type().layer_blend_key() {
            None => Some(LayerBlend::Normal),
            Some(key) => spec
                .paint(key)
                .input_independent_value()
                .map(|v| v.as_str().and_then(LayerBlend::parse).unwrap_or(LayerBlend::Normal)),
        };
        Self::with_metadata(index, spec, filter_batch, blend)
    }

    fn with_metadata(
        index: usize,
        spec: ex::style::Layer,
        filter_batch: Option<Rc<ex::plan::FilterGroup>>,
        blend: Option<LayerBlend>,
    ) -> Self {
        Self {
            index,
            bucket_id: spec.layout_group_index(),
            filter_id: filter_batch.as_ref().map_or(index, |group| group.index()),
            blend,
            promote_id: None,
            paint_transitions: HashMap::default(),
            line_plan: Default::default(),
            fill_plan: Default::default(),
            circle_plan: Default::default(),
            text_paint_plan: Default::default(),
            icon_paint_plan: Default::default(),
            icon_sort_plan: Default::default(),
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
    // Monotonic within one style handle. Dead IDs never address a later layer.
    pub(crate) next_layer: usize,
    pub(crate) next_bucket: usize,
    pub(crate) promote_ids: Rc<HashMap<String, crate::PromoteId>>,
    pub(crate) identity_proj: bool,
    // Only layers that read global state or could not be fully compiled.
    pub state_readers: Vec<StateReader>,
    // (layer index, placement group), in drawing order.
    pub symbols: Vec<(usize, usize)>,
    /// Compiled root `projection` section, if declared in the style.
    pub projection: Option<Rc<ex::style::RootProperties<ex::style::Projection>>>,
    pub(crate) atmosphere: Option<Rc<crate::render::atmosphere::Atmosphere>>,
    /// Global state keys read by `projection.type`.
    pub projection_state_keys: std::collections::BTreeSet<String>,
    /// Root `transition` defaults (`{ duration: 300, delay: 0 }` when omitted).
    pub transition: TransitionTiming,
}

pub fn blend_at(layer: &ex::style::Layer, ctx: &ex::EvalContext) -> LayerBlend {
    layer
        .layer_type()
        .layer_blend_key()
        .and_then(|key| LayerBlend::parse(layer.paint(key).evaluate(ctx).as_str()?))
        .unwrap_or(LayerBlend::Normal)
}

impl Style {
    pub fn script_check(&self) -> &(dyn Fn(&str) -> bool + Sync) {
        #[cfg(feature = "font-faces")]
        if let Some(faces) = &self.font_faces {
            return &*faces.supported_script;
        }
        &crate::symbol::is_supported_script
    }

    pub fn parse(json: J) -> Self {
        #[cfg(feature = "font-faces")]
        let font_faces = crate::symbol::opentype::FontFaces::parse(&json["font-faces"]).map(Rc::new);
        // The compiled sky also contains defaults. Only an explicit blend opts in.
        let has_atmosphere = json.pointer("/sky/atmosphere-blend").is_some();
        let transition = TransitionTiming::from_root(json.get("transition"));
        let atmosphere_timing = ["/sky/atmosphere-blend-transition", "/light/position-transition"]
            .map(|path| json.pointer(path).and_then(PartialTransition::parse).unwrap_or_default());
        let layer_transitions: Vec<HashMap<ex::style::Paint, PartialTransition>> = json
            .get("layers")
            .and_then(J::as_array)
            .map(|layers| layers.iter().map(Layer::transitions).collect())
            .unwrap_or_default();
        // Keep lenient rendering of malformed styles without exposing ambiguous edits.
        let (parsed, editor) = ex::style::Style::parse_lenient_with_editor(json);
        let parts = parsed.into_parts();
        let atmosphere = parts
            .sky
            .filter(|_| has_atmosphere)
            .map(|sky| Rc::new(crate::render::atmosphere::Atmosphere::new(sky, parts.light, atmosphere_timing)));
        let (mut layers, symbols) = Self::prepare_layers(&parts.layers);
        for (layer, transitions) in layers.iter_mut().zip(layer_transitions) {
            layer.paint_transitions = transitions;
        }
        let state_readers = layers.iter().enumerate().filter_map(|(i, layer)| state_reader(i, layer)).collect();
        let sprites = parts
            .sprites
            .into_iter()
            .filter(|s| !s.url.is_empty())
            .map(|s| crate::sprite::SpriteSpec { id: s.id, url: s.url })
            .collect();
        let glyphs = parts.glyphs;
        let projection = parts.projection.map(Rc::new);
        let projection_state_keys = projection
            .as_ref()
            .and_then(|root| root.get(ex::style::Projection::Type))
            .map(PropertyValue::global_state_keys)
            .unwrap_or_default();
        Style {
            sprites,
            glyphs,
            #[cfg(feature = "font-faces")]
            font_faces,
            next_layer: layers.len(),
            next_bucket: layers.len(),
            promote_ids: Default::default(),
            identity_proj: false,
            layers,
            state_readers,
            symbols,
            projection,
            projection_state_keys,
            atmosphere,
            editor,
            transition,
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

    // The editor has committed its permutation. Keep plans and stable slots with
    // their layers, and translate the small lists that address draw positions.
    pub(crate) fn prepare_order(
        &mut self,
        changes: &ex::style::LayerChanges,
        additions: &HashMap<&str, (usize, &J)>,
    ) -> Vec<usize> {
        use ex::style::LayerType;
        let editor = self.editor.as_ref().unwrap();
        let n = editor.layers().len();
        let mut destination = vec![0; self.layers.len() + changes.inserted.len()];
        for (i, &old) in changes.removed.iter().enumerate() {
            destination[old] = n + i;
        }
        for i in 0..n {
            if let Some(old) = changes.previous_index(i) {
                destination[old] = i;
            }
        }
        for &i in &changes.inserted {
            let spec = &editor.layers()[i];
            let mut layer = Layer::prepare(self.next_layer, spec.clone(), None);
            self.next_layer += 1;
            layer.paint_transitions = Layer::transitions(additions[spec.id()].1);
            if let (Some(id), Some(name)) = (spec.source(), spec.source_layer()) {
                layer.promote_id = self.promote_ids.get(id).map(|p| crate::promoted_key(p, name));
            }
            let slot = self.layers.len();
            destination[slot] = i;
            if spec.layer_type() == &LayerType::Symbol {
                self.symbols.push((slot, spec.layout_zoom_group_index()));
            }
            if let Some(reader) = state_reader(slot, &layer) {
                self.state_readers.push(reader);
            }
            self.layers.push(layer);
        }
        self.state_readers.retain_mut(|(i, _)| {
            *i = destination[*i];
            *i < n
        });
        self.state_readers.sort_unstable_by_key(|e| e.0);
        self.symbols.retain_mut(|(i, _)| {
            *i = destination[*i];
            *i < n
        });
        self.symbols.sort_unstable_by_key(|e| e.0);
        destination
    }

    pub(crate) fn permute(&mut self, mut destination: Vec<usize>) {
        for i in 0..destination.len() {
            while destination[i] != i {
                let j = destination[i];
                self.layers.swap(i, j);
                destination.swap(i, j);
            }
        }
        self.layers.truncate(self.editor.as_ref().unwrap().layers().len());
    }

    fn prepare_layers(compiled: &ex::style::CompiledLayers) -> (Vec<Layer>, Vec<(usize, usize)>) {
        let mut layers: Vec<Layer> = Vec::with_capacity(compiled.len());
        let filter_groups = compiled.filter_groups();
        let mut symbols = Vec::new();
        for (index, (spec, filter_batch)) in compiled.iter().cloned().zip(filter_groups).enumerate() {
            if spec.layer_type() == &ex::style::LayerType::Symbol {
                symbols.push((index, spec.layout_zoom_group_index()));
            }
            layers.push(Layer::prepare(index, spec, filter_batch.map(Rc::new)));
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
        let Some(projection) = self.projection.as_ref() else {
            return 0.0;
        };
        let mut env = ex::Environment::at_zoom(zoom).with_supported_script(self.script_check());
        if let Some(state) = state {
            env = env.with_global_state(state.clone());
        }
        projection.globeness(&env)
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
