//! Renderer-side layer metadata and tile filter sharing.

#[cfg(test)]
mod filter;
use crate::expression as ex;
use crate::hash::HashMap;
use crate::render::raster::LayerBlend;
use crate::source_filters::{SourceFilter, SourceFilters};
pub use ex::PropertyValue;
use ex::style::Transition;
use serde_json::Value as J;
use std::sync::{Arc, OnceLock};

// Detaching from a shared style clones only handles to initialized plans.
// An edited layer is prepared afresh, with empty slots.
type PlanSlot = OnceLock<Arc<ex::plan::PropertyPlan>>;

#[derive(Clone)]
pub struct Layer {
    // Stable slots in this renderer. Only the position in Style.layers denotes draw order.
    pub index: usize,
    pub bucket_id: usize,
    pub filter_id: usize,
    pub blend: Option<LayerBlend>,
    pub promote_id: Option<String>,
    /// Drawn by the host, whatever the type of `spec` says.
    #[cfg(feature = "custom-layers")]
    pub(crate) custom: bool,
    /// Property key when `layout["text-field"]` is `["get", key]` or `["to-string", ["get", key]]`.
    pub(crate) text_field_get: Option<std::sync::Arc<str>>,
    // Compile after filtering finds drawable features. Layers sharing layout can have different paint.
    pub line_plan: PlanSlot,
    pub fill_plan: PlanSlot,
    pub circle_plan: PlanSlot,
    pub text_paint_plan: PlanSlot,
    pub icon_paint_plan: PlanSlot,
    pub icon_sort_plan: PlanSlot,
    pub text_field_plan: PlanSlot,
    /// The plans of `render::gpu::channels`.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) gpu_plans: [PlanSlot; 4],
    pub spec: ex::style::Layer,
    pub(crate) source_filter: Option<Arc<SourceFilter>>,
    pub filter_batch: Option<Arc<ex::plan::FilterGroup>>,
}

impl Layer {
    /// Whether the host draws the layer. Nothing is known about how far it paints.
    #[inline]
    pub(crate) fn is_custom(&self) -> bool {
        cfg_select! {
            feature = "custom-layers" => self.custom,
            _ => false,
        }
    }

    /// Camera filters are evaluated at each placed symbol's anchor. A line
    /// feature may produce several labels at different depths.
    pub(crate) fn placement_filter(&self) -> Option<&ex::Expression> {
        use ex::analysis::Dependencies as D;
        if *self.layer_type() != ex::style::LayerType::Symbol {
            return None;
        }
        self.filter().map(AsRef::as_ref).filter(|f| f.dependencies().intersects(D::PITCH | D::DISTANCE_FROM_CAMERA))
    }

    pub(crate) fn prepare(
        index: usize,
        spec: ex::style::Layer,
        filter_batch: Option<Arc<ex::plan::FilterGroup>>,
        filters: &SourceFilters,
    ) -> Self {
        // The opaque pass checks even hidden layers for a shader blend.
        let blend = match spec.layer_type().layer_blend_key() {
            None => Some(LayerBlend::Normal),
            Some(key) => spec
                .paint(key)
                .input_independent_value()
                .map(|v| v.as_str().and_then(LayerBlend::parse).unwrap_or(LayerBlend::Normal)),
        };
        Self {
            index,
            bucket_id: spec.layout_group_index(),
            filter_id: filter_batch.as_ref().map_or(index, |group| group.index()),
            blend,
            promote_id: None,
            #[cfg(feature = "custom-layers")]
            custom: false,
            text_field_get: None,
            line_plan: Default::default(),
            fill_plan: Default::default(),
            circle_plan: Default::default(),
            text_paint_plan: Default::default(),
            icon_paint_plan: Default::default(),
            icon_sort_plan: Default::default(),
            text_field_plan: Default::default(),
            #[cfg(feature = "gpu-prototype")]
            gpu_plans: Default::default(),
            filter_batch,
            source_filter: spec.source().and_then(|id| filters.get(id)).cloned(),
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
    let mut keys = layer.global_state_keys();
    if let (Some(keys), Some(source)) = (&mut keys, &layer.source_filter) {
        keys.filter.extend(source.state_keys.iter().cloned());
    }
    keys.as_ref().is_none_or(|k| !k.is_empty()).then_some((index, keys))
}

#[derive(Clone)]
pub struct Style {
    /// `None` if the declarations are ambiguous or the style is compiled for drawing only.
    pub(crate) editor: Option<ex::style::LayerEditor>,
    pub sprites: Vec<crate::sprite::SpriteSpec>,
    pub glyphs: Option<String>,
    #[cfg(feature = "font-faces")]
    pub font_faces: Option<Arc<crate::symbol::opentype::FontFaces>>,
    pub layers: Vec<Layer>,
    // Monotonic within one style handle. Dead IDs never address a later layer.
    pub(crate) next_layer: usize,
    pub(crate) next_bucket: usize,
    pub(crate) promote_ids: Arc<HashMap<String, crate::PromoteId>>,
    pub(crate) identity_proj: bool,
    pub(crate) source_filters: SourceFilters,
    /// By layer ID.
    #[cfg(feature = "custom-layers")]
    pub(crate) custom_layers: crate::custom_layer::CustomLayers,
    // Only layers that read global state or could not be fully compiled.
    pub state_readers: Vec<StateReader>,
    // (layer index, placement group), in drawing order.
    pub symbols: Vec<(usize, usize)>,
    /// Compiled root `projection` section, if declared in the style.
    pub projection: Option<Arc<ex::style::RootProperties<ex::style::Projection>>>,
    /// Compiled root `light` section, if declared in the style.
    #[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
    pub(crate) light: Option<Arc<ex::style::RootProperties<ex::style::Light>>>,
    #[cfg(feature = "gpu-prototype")]
    pub(crate) terrain: Option<Arc<ex::style::RootProperties<ex::style::Terrain>>>,
    pub(crate) atmosphere: Option<Arc<crate::render::atmosphere::Atmosphere>>,
    /// Global state keys read by `projection.type`.
    pub projection_state_keys: std::collections::BTreeSet<String>,
    /// Root `transition` defaults (`{ duration: 300, delay: 0 }` when omitted).
    pub transition: Transition,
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

    #[cfg(test)]
    pub fn parse(json: J) -> Self {
        Self::parse_with_filters(json, Default::default()).expect("no source filters")
    }

    pub(crate) fn parse_with_filters(json: J, filters: serde_json::Map<String, J>) -> Result<Self, crate::Error> {
        Self::parse_using(json, filters, true)
    }

    /// Skip the declarations kept for later edits. Layers compile as in [`Self::parse_with_filters`].
    pub(crate) fn parse_fixed(json: J, filters: serde_json::Map<String, J>) -> Result<Self, crate::Error> {
        Self::parse_using(json, filters, false)
    }

    fn parse_using(json: J, filters: serde_json::Map<String, J>, editable: bool) -> Result<Self, crate::Error> {
        #[cfg(feature = "font-faces")]
        let font_faces = crate::symbol::opentype::FontFaces::parse(&json["font-faces"]).map(Arc::new);
        // The style VM reads the transitions of layer paint, but not those of `sky` and `light`.
        let atmosphere_timing = [
            "/sky/atmosphere-blend-transition",
            "/light/position-transition",
            "/sky/sky-color-transition",
            "/sky/horizon-color-transition",
            "/sky/fog-color-transition",
            "/sky/fog-ground-blend-transition",
            "/sky/horizon-fog-blend-transition",
            "/sky/sky-horizon-blend-transition",
        ]
        .map(|path| json.pointer(path).map(crate::render::atmosphere::parse_timing).unwrap_or_default());
        let mut text_field_gets = extract_text_field_gets(&json);
        // Keep lenient rendering of malformed styles without exposing ambiguous edits.
        let (parsed, editor) = if editable {
            ex::style::Style::parse_lenient_with_editor(json)
        } else {
            (ex::style::Style::parse_lenient(json), None)
        };
        let parts = parsed.into_parts();
        let source_filters = SourceFilters::compile(filters, parts.global_state)?;
        #[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
        let light = parts.light.clone().map(Arc::new);
        let atmosphere = parts
            .sky
            .map(|sky| Arc::new(crate::render::atmosphere::Atmosphere::new(sky, parts.light, atmosphere_timing)));
        let (layers, symbols) = Self::prepare_layers(&parts.layers, &source_filters, &mut text_field_gets);
        let transition = parts.transition.unwrap_or_default();
        let state_readers = layers.iter().enumerate().filter_map(|(i, layer)| state_reader(i, layer)).collect();
        let sprites = parts
            .sprites
            .into_iter()
            .filter(|s| !s.url.is_empty())
            .map(|s| crate::sprite::SpriteSpec { id: s.id, url: s.url })
            .collect();
        let glyphs = parts.glyphs;
        let projection = parts.projection.map(Arc::new);
        let projection_state_keys = projection
            .as_ref()
            .and_then(|root| root.get(ex::style::Projection::Type))
            .map(PropertyValue::global_state_keys)
            .unwrap_or_default();
        Ok(Style {
            sprites,
            glyphs,
            #[cfg(feature = "font-faces")]
            font_faces,
            next_layer: layers.len(),
            next_bucket: layers.len(),
            promote_ids: Default::default(),
            identity_proj: false,
            source_filters,
            #[cfg(feature = "custom-layers")]
            custom_layers: Default::default(),
            layers,
            state_readers,
            symbols,
            projection,
            #[cfg(any(feature = "cpu-extrusion", feature = "gpu-prototype"))]
            light,
            projection_state_keys,
            #[cfg(feature = "gpu-prototype")]
            terrain: parts.terrain.map(Arc::new),
            atmosphere,
            editor,
            transition,
        })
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
    pub(crate) fn prepare_order(&mut self, changes: &ex::style::LayerChanges) -> Vec<usize> {
        use ex::style::LayerType;
        let editor = self.editor.as_ref().unwrap();
        let n = editor.layers().len();
        let mut destination = vec![0; self.layers.len() + changes.inserted().len()];
        for (i, &old) in changes.removed().iter().enumerate() {
            destination[old] = n + i;
        }
        for i in 0..n {
            if let Some(old) = changes.previous_index(i) {
                destination[old] = i;
            }
        }
        for &i in changes.inserted() {
            let spec = &editor.layers()[i];
            let mut layer = Layer::prepare(self.next_layer, spec.clone(), None, &self.source_filters);
            self.next_layer += 1;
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
        crate::sort_cold_by(&mut self.state_readers, |a, b| a.0.cmp(&b.0));
        self.symbols.retain_mut(|(i, _)| {
            *i = destination[*i];
            *i < n
        });
        crate::sort_cold_by(&mut self.symbols, Ord::cmp);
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

    fn prepare_layers(
        compiled: &ex::style::CompiledLayers,
        filters: &SourceFilters,
        text_field_gets: &mut HashMap<String, std::sync::Arc<str>>,
    ) -> (Vec<Layer>, Vec<(usize, usize)>) {
        let mut layers: Vec<Layer> = Vec::with_capacity(compiled.len());
        let filter_groups = compiled.filter_groups();
        let mut symbols = Vec::new();
        for (index, (spec, filter_batch)) in compiled.iter().cloned().zip(filter_groups).enumerate() {
            if spec.layer_type() == &ex::style::LayerType::Symbol {
                symbols.push((index, spec.layout_zoom_group_index()));
            }
            let mut layer = Layer::prepare(index, spec, filter_batch.map(Arc::new), filters);
            if !text_field_gets.is_empty() {
                layer.text_field_get = text_field_gets.remove(layer.id());
            }
            layers.push(layer);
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

/// Extract `<key>` when `layout["text-field"]` is `["get", "<key>"]` or `["to-string", ["get", "<key>"]]`.
pub(crate) fn extract_direct_text_field_get(value: &J) -> Option<std::sync::Arc<str>> {
    let arr = value.as_array()?;
    match arr.as_slice() {
        [op, key] if op.as_str() == Some("get") => key.as_str().map(std::sync::Arc::from),
        [op, inner] if op.as_str() == Some("to-string") => {
            let [op2, key] = inner.as_array()?.as_slice() else { return None };
            (op2.as_str() == Some("get")).then(|| key.as_str()).flatten().map(std::sync::Arc::from)
        }
        _ => None,
    }
}

fn extract_text_field_gets(json: &J) -> HashMap<String, std::sync::Arc<str>> {
    let mut map = HashMap::default();
    let Some(layers) = json.get("layers").and_then(J::as_array) else { return map };
    for layer in layers {
        if let Some(id) = layer.get("id").and_then(J::as_str)
            && let Some(tf) = layer.pointer("/layout/text-field")
            && let Some(key) = extract_direct_text_field_get(tf)
        {
            map.insert(id.to_owned(), key);
        }
    }
    if !map.is_empty() {
        for layer in layers {
            if layer.get("layout").is_none()
                && let Some(id) = layer.get("id").and_then(J::as_str)
                && let Some(target) = layer.get("ref").and_then(J::as_str)
                && let Some(key) = map.get(target).cloned()
            {
                map.entry(id.to_owned()).or_insert(key);
            }
        }
    }
    map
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
        let rows = ["a", "b", "d"].map(|key| {
            ex::Properties::Object(std::sync::Arc::new([(key.into(), ex::Value::Null)].into_iter().collect()))
        });
        let env = ex::Environment::default();
        let roads = a.evaluate_many(&env, &rows, |p| (p, ex::GeometryType::LineString));
        assert_eq!(roads.features_for(a), [0]);
        assert_eq!(roads.features_for(b), [1]);
        assert_eq!(a.index(), f.filter_batch.as_ref().unwrap().index());
        assert_eq!(a.index(), g.filter_batch.as_ref().unwrap().index());
        assert_ne!(a.index(), c.filter_batch.as_ref().unwrap().index());
        assert_ne!(a.index(), d.filter_batch.as_ref().unwrap().index());
        let (d, e) = (d.filter_batch.as_ref().unwrap(), e.filter_batch.as_ref().unwrap());
        assert_eq!(d.index(), e.index());
        let water = d.evaluate_many(&env, &rows, |p| (p, ex::GeometryType::LineString));
        assert_eq!(water.features_for(d), [2]);
        assert_eq!(water.features_for(e), [2]);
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
        let rows: Vec<_> = (0..34)
            .map(|i| {
                ex::Properties::Object(std::sync::Arc::new(
                    [(format!("field{i}").into(), ex::Value::Null)].into_iter().collect(),
                ))
            })
            .collect();
        let group = style.layers[0].filter_batch.as_ref().unwrap();
        let hits = group.evaluate_many(&ex::Environment::default(), &rows, |p| (p, ex::GeometryType::Point));
        for (i, layer) in style.layers.iter().enumerate() {
            let batch = layer.filter_batch.as_ref().unwrap();
            assert_eq!(batch.index(), 0);
            assert_eq!(hits.features_for(batch), [i]);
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
            assert_eq!(hits.features_for(group).len(), usize::from(zoom < 10.));
            assert_eq!(
                hits.features_for(style.layers[1].filter_batch.as_ref().unwrap()).len(),
                usize::from(zoom >= 10.)
            );
            assert_eq!(hits.features_for(style.layers[2].filter_batch.as_ref().unwrap()), [0]);
        }
        assert!(style.layers[3].filter_batch.is_none());
    }
}
