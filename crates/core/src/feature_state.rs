//! Feature-state diffing, JSON parsing, and `Renderer` feature-state mutations.

use crate::hash::HashMap;
use crate::{Error, Renderer, expression, render};
use serde_json::Value as J;

/// Source, source layer and feature ID.
pub(crate) type FeatureStateKey = (String, Option<String>, String);

/// More changed features or separate dirty rectangles than this redraw the whole frame.
/// Each rectangle repeats per-layer work, so many small ones cost more than one full pass.
pub(crate) const MAX_DIRTY_CHANGES: usize = 24;

/// Runtime `["feature-state", ...]` values together with the deduplication cache for
/// `set_feature_states_json` and the local revision counter.
///
/// Keeping all three fields private guarantees that every mutation invalidates the cached
/// JSON snapshot and advances the revision within the signed Wasm `i32` boundary.
pub(crate) struct FeatureStateStore {
    states: render::FeatureStates,
    /// The `set_feature_states_json` input that produced `states`. Hosts resend the same
    /// selection on every render; equal input skips parsing it.
    json: Option<Box<str>>,
    /// Local to this renderer. Zero requests a full replacement from the host.
    revision: u32,
    /// Which features changed. A change of unknown extent starts a new log.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) log: render::changes::ChangeLog<FeatureStateKey>,
}

impl FeatureStateStore {
    pub(crate) fn new() -> Self {
        Self {
            states: HashMap::default(),
            json: None,
            revision: 1,
            #[cfg(feature = "gpu-prototype")]
            log: Default::default(),
        }
    }

    pub(crate) fn states(&self) -> &render::FeatureStates {
        &self.states
    }

    pub(crate) fn revision(&self) -> u32 {
        self.revision
    }

    pub(crate) fn matches_json(&self, json: &str) -> bool {
        self.json.as_deref() == Some(json)
    }

    pub(crate) fn advance(&mut self) {
        self.json = None;
        // Keep the revision positive across the signed Wasm i32 boundary.
        self.revision = self.revision % i32::MAX as u32 + 1;
    }

    pub(crate) fn commit_json(&mut self, json: &str) {
        self.advance();
        self.json = Some(json.into());
    }

    /// Change the states of the `changed` features, or of any without them.
    pub(crate) fn edit(
        &mut self,
        #[cfg_attr(not(feature = "gpu-prototype"), expect(unused_variables))] changed: Option<&[FeatureStateKey]>,
        f: impl FnOnce(&mut render::FeatureStates),
    ) {
        #[cfg(feature = "gpu-prototype")]
        match changed {
            Some(changed) => self.log.record(changed),
            None => self.log = Default::default(),
        }
        self.json = None;
        f(&mut self.states);
    }

    pub(crate) fn retain_sources(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.edit(None, |states| states.retain(|id, _| keep(id.as_str())));
        self.advance();
    }

    pub(crate) fn remove_sources<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        let mut any = false;
        for id in ids {
            any = true;
            self.edit(None, |states| {
                states.remove(id);
            });
        }
        if any {
            self.advance();
        }
    }
}

fn layer_feature_states_eq(
    a: &HashMap<String, std::sync::Arc<expression::Object>>,
    b: &HashMap<String, std::sync::Arc<expression::Object>>,
) -> bool {
    a.len() == b.len() && a.iter().all(|(id, obj)| b.get(id).is_some_and(|other| obj.cache_eq(other)))
}

pub(crate) fn feature_states_eq(a: &render::FeatureStates, b: &render::FeatureStates) -> bool {
    a.len() == b.len()
        && a.iter().all(|(src, sa)| {
            b.get(src).is_some_and(|sb| {
                layer_feature_states_eq(&sa.geojson, &sb.geojson)
                    && sa.layers.len() == sb.layers.len()
                    && sa
                        .layers
                        .iter()
                        .all(|(l, ma)| sb.layers.get(l).is_some_and(|mb| layer_feature_states_eq(ma, mb)))
            })
        })
}

/// Remove one property of a feature's state, or all of them without `key`, and what is then empty.
fn remove_feature_state_entry(
    states: &mut render::FeatureStates,
    source: &str,
    source_layer: Option<&str>,
    id: &str,
    key: Option<&str>,
) {
    let Some(src) = states.get_mut(source) else { return };
    let map = match source_layer {
        None => Some(&mut src.geojson),
        Some(layer) => src.layers.get_mut(layer),
    };
    if let Some(map) = map
        && let Some(obj) = map.get_mut(id)
    {
        if let Some(key) = key.filter(|_| obj.len() > 1) {
            std::sync::Arc::make_mut(obj).remove(key);
        } else if key.is_none_or(|key| obj.contains_key(key)) {
            map.remove(id);
        }
    }
    src.layers.retain(|_, m| !m.is_empty());
    if src.is_empty() {
        states.remove(source);
    }
}

fn diff_feature_states(
    a: &render::FeatureStates,
    b: &render::FeatureStates,
    limit: usize,
) -> Option<Vec<FeatureStateKey>> {
    let mut out = Vec::new();
    let mut push_map_diff = |src: &str,
                             layer: Option<&str>,
                             ma: Option<&HashMap<String, std::sync::Arc<expression::Object>>>,
                             mb: Option<&HashMap<String, std::sync::Arc<expression::Object>>>|
     -> bool {
        if let Some(ma) = ma {
            for (id, obj) in ma {
                if !mb.and_then(|m| m.get(id)).is_some_and(|other| obj.cache_eq(other)) {
                    if out.len() >= limit {
                        return false;
                    }
                    out.push((src.to_owned(), layer.map(str::to_owned), id.clone()));
                }
            }
        }
        if let Some(mb) = mb {
            for id in mb.keys() {
                if ma.is_none_or(|m| !m.contains_key(id)) {
                    if out.len() >= limit {
                        return false;
                    }
                    out.push((src.to_owned(), layer.map(str::to_owned), id.clone()));
                }
            }
        }
        true
    };
    for (src, sa) in a {
        let sb = b.get(src);
        if !push_map_diff(src, None, Some(&sa.geojson), sb.map(|s| &s.geojson)) {
            return None;
        }
        for (layer, ma) in &sa.layers {
            if !push_map_diff(src, Some(layer), Some(ma), sb.and_then(|s| s.layers.get(layer))) {
                return None;
            }
        }
        if let Some(sb) = sb {
            for (layer, mb) in &sb.layers {
                if !sa.layers.contains_key(layer) && !push_map_diff(src, Some(layer), None, Some(mb)) {
                    return None;
                }
            }
        }
    }
    for (src, sb) in b {
        if a.contains_key(src) {
            continue;
        }
        if !push_map_diff(src, None, None, Some(&sb.geojson)) {
            return None;
        }
        for (layer, mb) in &sb.layers {
            if !push_map_diff(src, Some(layer), None, Some(mb)) {
                return None;
            }
        }
    }
    Some(out)
}

fn json_feature_id_key(id: Option<&J>) -> Option<String> {
    match id? {
        J::String(s) => Some(s.clone()),
        J::Number(n) => n
            .as_u64()
            .map(|u| u.to_string())
            .or_else(|| n.as_i64().map(|i| i.to_string()))
            .or_else(|| n.as_f64().filter(|x| x.is_finite()).map(expression::js::number_to_string)),
        _ => None,
    }
}

fn parse_feature_states(json: &str) -> Result<Vec<J>, Error> {
    match serde_json::from_str(json).map_err(|e| Error::Style(format!("feature state: {e}")))? {
        J::Array(entries) => Ok(entries),
        _ => Err(Error::Style("feature state must be a JSON array".into())),
    }
}

struct FeatureStateEntry<'a> {
    source: &'a str,
    layer: Option<&'a str>,
    id: String,
    state: Option<std::sync::Arc<expression::Object>>,
}

impl<'a> FeatureStateEntry<'a> {
    fn parse(entry: &'a J) -> Result<Self, Error> {
        let source = entry["source"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Style("feature state entry requires a non-empty string source".into()))?;
        let layer = match entry.get("sourceLayer") {
            None | Some(J::Null) => None,
            Some(J::String(s)) => Some(s.as_str()),
            _ => return Err(Error::Style("feature state sourceLayer must be a string".into())),
        };
        let id = json_feature_id_key(entry.get("id"))
            .ok_or_else(|| Error::Style("feature state entry requires a string or finite number id".into()))?;
        let state = match entry.get("state") {
            Some(J::Null) => None,
            Some(value @ J::Object(_)) => {
                let expression::Value::Object(obj) = expression::Value::from_json(value) else { unreachable!() };
                Some(obj)
            }
            _ => return Err(Error::Style("feature state entry requires a state object".into())),
        };
        Ok(Self { source, layer, id, state })
    }
}

impl Renderer {
    /// Merge `state` properties into the `feature-state` of `(source, source_layer, id)`.
    /// Mirrors MapLibre GL JS's `setFeatureState`: existing keys not in `state` are preserved.
    pub fn set_feature_state(
        &mut self,
        source: &str,
        source_layer: Option<&str>,
        id: &str,
        state: &expression::Object,
    ) {
        if state.is_empty() {
            return;
        }
        let already_same = self
            .feature_state
            .states()
            .get(source)
            .and_then(|s| s.map_for(source_layer))
            .and_then(|m| m.get(id))
            .is_some_and(|prev| !state.iter().any(|(k, v)| !prev.get(k).is_some_and(|pv| pv.cache_eq(v))));
        if already_same {
            return;
        }
        self.feature_state.advance();
        let changed = [(source.to_owned(), source_layer.map(str::to_owned), id.to_owned())];
        self.edit_feature_states(Some(&changed), |states| {
            let entry = states
                .entry(source.to_owned())
                .or_default()
                .map_for_mut(source_layer)
                .entry(id.to_owned())
                .or_insert_with(|| std::sync::Arc::new(expression::Object::new()));
            let obj = std::sync::Arc::make_mut(entry);
            for (k, v) in state.iter() {
                obj.insert(k.to_owned(), v.clone());
            }
        });
    }

    /// Remove `feature-state` entries matching `(source, source_layer, id, key)`, mirroring
    /// MapLibre GL JS's `removeFeatureState`.
    pub fn remove_feature_state(
        &mut self,
        source: &str,
        source_layer: Option<&str>,
        id: Option<&str>,
        key: Option<&str>,
    ) {
        self.feature_state.advance();
        let Some(src) = self.feature_state.states().get(source) else { return };
        match (source_layer, id) {
            (None, None) => self.edit_feature_states(None, |states| {
                states.remove(source);
            }),
            (Some(layer), None) => {
                if src.layers.contains_key(layer) {
                    self.edit_feature_states(None, |states| {
                        let src = states.get_mut(source).unwrap();
                        src.layers.remove(layer);
                        if src.is_empty() {
                            states.remove(source);
                        }
                    });
                }
            }
            (layer, Some(id)) => {
                let state = src.map_for(layer).and_then(|m| m.get(id));
                if state.is_some_and(|obj| key.is_none_or(|k| obj.contains_key(k))) {
                    let changed = [(source.to_owned(), layer.map(str::to_owned), id.to_owned())];
                    self.edit_feature_states(Some(&changed), |states| {
                        remove_feature_state_entry(states, source, layer, id, key);
                    });
                }
            }
        }
    }

    /// Whether a later frame can use which features changed.
    fn follows_feature_states(&self) -> bool {
        #[cfg(feature = "gpu-prototype")]
        if self.gpu.holds_any() {
            return true;
        }
        self.kept.retained().is_some()
    }

    /// Clear all `feature-state` overrides.
    pub fn clear_feature_states(&mut self) {
        self.feature_state.advance();
        if !self.feature_state.states().is_empty() {
            let diff = self
                .follows_feature_states()
                .then(|| diff_feature_states(self.feature_state.states(), &HashMap::default(), MAX_DIRTY_CHANGES))
                .flatten();
            self.edit_feature_states(diff.as_deref(), |states| states.clear());
        }
    }

    /// Replace all `feature-state` overrides from a JSON array of
    /// `{ "source": string, "sourceLayer"?: string, "id": string | number, "state": object }`
    /// entries. `None` or empty string clears all feature states.
    pub fn set_feature_states_json(&mut self, json: Option<&str>) -> Result<(), Error> {
        let Some(json) = json.filter(|s| !s.is_empty()) else {
            self.clear_feature_states();
            return Ok(());
        };
        if self.feature_state.matches_json(json) {
            return Ok(());
        }
        let entries = parse_feature_states(json)?;
        let mut next: render::FeatureStates = HashMap::default();
        for entry in &entries {
            let FeatureStateEntry { source, layer, id, state } = FeatureStateEntry::parse(entry)?;
            let state = state.ok_or_else(|| Error::Style("feature state entry requires a state object".into()))?;
            next.entry(source.to_owned())
                .or_default()
                .map_for_mut(layer)
                .entry(id)
                .and_modify(|target| {
                    let obj = std::sync::Arc::make_mut(target);
                    for (k, v) in state.iter() {
                        obj.insert(k.clone(), v.clone());
                    }
                })
                .or_insert(state);
        }
        if self.follows_feature_states() {
            let diff = diff_feature_states(self.feature_state.states(), &next, MAX_DIRTY_CHANGES);
            if diff.as_ref().is_none_or(|changed| !changed.is_empty()) {
                self.edit_feature_states(diff.as_deref(), |states| *states = next);
            }
        } else if !feature_states_eq(self.feature_state.states(), &next) {
            self.edit_feature_states(None, |states| *states = next);
        }
        self.feature_state.commit_json(json);
        Ok(())
    }

    /// Synchronize feature state on one renderer. Base zero replaces the complete selection
    /// with the array accepted by [Self::set_feature_states_json]. Otherwise each entry replaces
    /// one feature's entire state, or removes it for an explicit `state: null`.
    /// Returns the next revision, or zero without making changes if the base is stale.
    pub fn sync_feature_states_json(&mut self, base: u32, json: &str) -> Result<u32, Error> {
        if base == 0 {
            self.set_feature_states_json(Some(json))?;
        } else if base != self.feature_state.revision() {
            return Ok(0);
        } else {
            // Parse the whole patch before touching any live entries.
            let entries = parse_feature_states(json)?;
            let changes = entries.iter().map(FeatureStateEntry::parse).collect::<Result<Vec<_>, _>>()?;
            if entries.is_empty() {
                return Ok(self.feature_state.revision());
            }
            let changed: Vec<FeatureStateKey> = changes
                .iter()
                .filter(|FeatureStateEntry { source, layer, id, state }| {
                    let prev = self
                        .feature_state
                        .states()
                        .get(*source)
                        .and_then(|s| s.map_for(*layer))
                        .and_then(|m| m.get(id));
                    match (prev, state) {
                        (Some(prev), Some(state)) => !prev.cache_eq(state),
                        (prev, state) => prev.is_some() != state.is_some(),
                    }
                })
                .map(|c| (c.source.to_owned(), c.layer.map(str::to_owned), c.id.clone()))
                .take(MAX_DIRTY_CHANGES + 1)
                .collect();
            self.feature_state.advance();
            if !changed.is_empty() {
                let few = (changed.len() <= MAX_DIRTY_CHANGES).then_some(&changed[..]);
                self.edit_feature_states(few, |states| {
                    for FeatureStateEntry { source, layer, id, state } in changes {
                        if let Some(state) = state {
                            states.entry(source.to_owned()).or_default().map_for_mut(layer).insert(id, state);
                        } else {
                            remove_feature_state_entry(states, source, layer, &id, None);
                        }
                    }
                });
            }
        }
        Ok(self.feature_state.revision())
    }
}
