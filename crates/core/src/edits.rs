//! Layer edits use the same renderer and resource loop as the initial draw.
use super::{Error, J, PropertyKeys, Renderer, Source, expression, hash::HashSet, render, style};
use expression::style::{LayerType, Severity};
use serde_json::json;
use std::rc::Rc;

impl Source {
    // The decoder may already have discarded keys. Widen the selection only
    // when the edit needs them. The host can satisfy needs() from its tile cache.
    fn include_layer_inputs(&mut self, layer: &style::Layer) -> bool {
        let Some(name) = layer.source_layer() else { return false };
        let Some(old) = self.requirements.get(name) else { return false };
        if self.all_layers {
            return false;
        }
        let extra = PropertyKeys::for_layers([&layer.spec]);
        let more_keys = match (&old.keys, &extra) {
            (PropertyKeys::All, _) => false,
            (_, PropertyKeys::All) => true,
            (PropertyKeys::Known(keys), PropertyKeys::Known(extra)) => !extra.is_subset(keys),
        };
        if !more_keys && old.max_zoom >= layer.max_zoom() {
            return false;
        }
        let req = Rc::make_mut(&mut self.requirements).get_mut(name).unwrap();
        if more_keys {
            match (&mut req.keys, extra) {
                (PropertyKeys::Known(keys), PropertyKeys::Known(extra)) => keys.extend(extra),
                _ => req.keys = PropertyKeys::All,
            }
            self.tiles.clear();
            self.other_density.clear();
        }
        // A cached overzoom slice can omit entire layers beyond their old maximum.
        req.max_zoom = req.max_zoom.max(layer.max_zoom());
        self.vector_layers.get_mut().clear();
        self.slice_last_used.get_mut().clear();
        self.buckets.get_mut().clear();
        true
    }
}

// Keep declarations compact between edits. The fingerprint is only a
// prefilter. The VM still decides group membership even for hash collisions.
#[derive(Clone)]
pub(crate) struct Declaration {
    json: Rc<[u8]>,
    layout: u64,
}

impl Declaration {
    fn fingerprint(layer: &J) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = super::hash::FxHasher::default();
        for key in ["type", "source", "source-layer", "filter", "layout"] {
            layer.get(key).hash(&mut h);
        }
        h.finish()
    }

    fn new(raw: &J) -> Self {
        Self { json: serde_json::to_vec(raw).expect("serializing a JSON value").into(), layout: Self::fingerprint(raw) }
    }

    fn decode(&self) -> Result<J, Error> {
        serde_json::from_slice(&self.json).map_err(|e| Error::Style(e.to_string()))
    }

    pub(crate) fn collect(layers: &[J]) -> Vec<Self> {
        // Freeze legacy inheritance before a parent or child is edited.
        let mut out = Vec::with_capacity(layers.len());
        for layer in layers {
            if let Some(reference) = layer.get("ref") {
                let Some(parent) = layers.iter().find(|l| l.get("id") == Some(reference) && l.get("ref").is_none())
                else {
                    // Initial parsing is lenient. Disallow edits to ambiguous documents.
                    return Vec::new();
                };
                let mut raw = layer.clone();
                for key in ["type", "source", "source-layer", "filter", "layout", "minzoom", "maxzoom"] {
                    if let Some(value) = parent.get(key) {
                        raw[key] = value.clone();
                    }
                }
                raw.as_object_mut().unwrap().remove("ref");
                out.push(Self::new(&raw));
            } else {
                out.push(Self::new(layer));
            }
        }
        out
    }
}

fn set(obj: &mut J, name: &str, value: J) {
    if value.is_null() {
        if let Some(map) = obj.as_object_mut() {
            map.remove(name);
        }
    } else {
        obj[name] = value;
    }
}

impl Renderer {
    /// Set a layout property. Editing a renderer created with [Self::from_style]
    /// leaves the shared style and other renderers unchanged.
    /// JSON null restores the default. Check [Self::needs] after each edit.
    pub fn set_layout_property(&mut self, id: &str, name: &str, value: J) -> Result<(), Error> {
        self.edit_layer(id, |layer, raw| {
            if layer.layout_properties().get(name).is_none() {
                return Err(Error::Style(format!("unknown layout property {name} on {id}")));
            }
            if !raw["layout"].is_null() && !raw["layout"].is_object() {
                return Err(Error::Style(format!("invalid layout on {id}")));
            }
            if !value.is_null() || raw.get("layout").is_some() {
                set(&mut raw["layout"], name, value);
            }
            Ok(())
        })
    }

    /// Replace a layer's filter.
    /// JSON null removes the filter. Check [Self::needs] before drawing.
    pub fn set_filter(&mut self, id: &str, filter: J) -> Result<(), Error> {
        self.edit_layer(id, |_, raw| {
            set(raw, "filter", filter);
            Ok(())
        })
    }

    /// Set the inclusive minimum and exclusive maximum zoom. None removes a bound.
    /// Check [Self::needs] before drawing.
    pub fn set_layer_zoom_range(&mut self, id: &str, min: Option<f64>, max: Option<f64>) -> Result<(), Error> {
        if [min, max].into_iter().flatten().any(|z| !(0.0..=24.0).contains(&z)) {
            return Err(Error::Style("expected zoom bounds in 0..=24".into()));
        }
        self.edit_layer(id, |_, raw| {
            set(raw, "minzoom", json!(min));
            set(raw, "maxzoom", json!(max));
            Ok(())
        })
    }

    fn edit_layer(
        &mut self,
        id: &str,
        edit: impl FnOnce(&style::Layer, &mut J) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let style = &self.style;
        let mut matching = style.layers.iter().enumerate().filter(|(_, l)| l.id() == id);
        let (index, current) = matching.next().ok_or_else(|| Error::Style(format!("unknown layer {id}")))?;
        if matching.next().is_some() || style.layers.len() != style.declarations.len() {
            return Err(Error::Style(format!("ambiguous or incomplete layer declarations for {id}")));
        }
        let mut next = style.declarations[index].decode()?;
        edit(current, &mut next)?;

        // Only the old group can split. Only declarations with matching
        // layout inputs can join. Let the VM decide exact equality (including
        // nested object order and signed zeros) and zoom subgroups.
        let mut indices = Vec::new();
        let mut defs = Vec::new();
        let signature = Declaration::fingerprint(&next);
        for (i, declaration) in style.declarations.iter().enumerate() {
            if i == index {
                indices.push(i);
                defs.push(J::Null);
            } else if style.layers[i].layout_group == current.layout_group || declaration.layout == signature {
                indices.push(i);
                let mut peer = declaration.decode()?;
                if let Some(map) = peer.as_object_mut() {
                    map.remove("paint");
                }
                defs.push(peer);
            }
        }
        let local = indices.iter().position(|i| *i == index).unwrap();
        defs[local] = next;
        let mut doc = json!({"version": 8, "state": &*style.state});
        doc["layers"] = J::Array(defs);
        let revision = self.edit_compiler.get_or_insert_default().compile(&doc);
        // Sources and unrelated properties are intentionally absent.
        let path = format!("layers[{local}].");
        if let Some(d) = revision.diagnostics().iter().find(|d| {
            d.severity == Severity::Error
                && d.path
                    .strip_prefix(&path)
                    .is_some_and(|p| ["layout", "filter", "minzoom", "maxzoom"].iter().any(|k| p.starts_with(k)))
        }) {
            return Err(Error::Style(format!("layers[{index}].{}: {}", &d.path[path.len()..], d.message)));
        }
        let compiled = revision.into_parts().0.into_parts().layers;
        if compiled.len() != indices.len() {
            return Err(Error::Style(format!("incomplete layout group for {id}")));
        }

        // Commit only after validation. A single-layer filter must not share
        // the old filter group's selection or its tile cache key.
        let style = Rc::make_mut(&mut self.style);
        style.declarations[index] = Declaration::new(&doc["layers"][local]);
        let mut dirty = HashSet::default();
        for (i, spec) in indices.iter().copied().zip(compiled) {
            let layer = &mut style.layers[i];
            let layout = indices[spec.layout_group_index()];
            let zoom = indices[spec.layout_zoom_group_index()];
            if i == index || layer.layout_group != layout {
                dirty.extend([layer.layout_group, layout]);
            }
            if i == index {
                let promote_id = layer.promote_id.take();
                *layer = style::Layer::prepare(spec, None);
                layer.promote_id = promote_id;
            }
            layer.layout_group = layout;
            layer.zoom_group = zoom;
        }
        style.update_state_reader(index);
        let symbol = *style.layers[index].layer_type() == LayerType::Symbol;
        if symbol {
            for (i, group) in &mut style.symbols {
                *group = style.layers[*i].zoom_group;
            }
        }
        for &i in &dirty {
            self.feature_dependent[i] = false;
        }
        render::mark_feature_dependent_groups(&mut self.feature_dependent, indices.iter().map(|&i| &style.layers[i]));
        let layer = &style.layers[index];
        // Layout groups never span sources. A symbol edit can also change placement
        // leaders, so previous fade history and glyph discovery are no longer valid.
        let mut reloaded = false;
        if let Some(source) = layer.source().and_then(|id| self.sources.get_mut(id)) {
            reloaded = source.include_layer_inputs(layer);
            source.buckets.get_mut().retain(|_, tile| {
                let mut buckets = tile.borrow_mut();
                buckets.retain(|k, _| !dirty.contains(&k.layout_group()));
                !buckets.is_empty()
            });
        }
        if reloaded || symbol {
            self.fades = None;
            *self.glyph_plan.get_mut() = None;
        } else {
            self.invalidate_frame();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, View};

    fn example() -> J {
        json!({"version":8,"sources":{"s":{"type":"geojson","data":{
        "type":"Feature","properties":{},"geometry":{"type":"Polygon",
        "coordinates":[[[-25,-25],[25,-25],[25,25],[-25,25],[-25,-25]]]}}}},
        "layers":[
            {"id":"a","type":"fill","source":"s","paint":{"fill-color":"red"}},
            {"id":"b","ref":"a","paint":{"fill-color":"blue"}},
            {"id":"border","type":"line","source":"s","paint":{"line-width":2}}
        ]})
    }

    #[test]
    fn edits_split_and_merge_layouts_without_discarding_other_buckets() {
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(&example().to_string(), view).unwrap();
        let first = r.render().unwrap();
        let group = |r: &Renderer, i: usize| r.style.layers[i].layout_group_index();
        assert_eq!(group(&r, 0), group(&r, 1));
        let line = |r: &Renderer| {
            let cache = r.sources["s"].buckets.borrow();
            cache
                .values()
                .find_map(|b| {
                    b.borrow().iter().find_map(|(k, v)| (k.layout_group() == group(r, 2)).then(|| Rc::clone(v)))
                })
                .unwrap()
        };
        let retained = line(&r);
        let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[64 * 128 + 64];
        assert_eq!(center(&first), [0, 0, 255, 255]);
        r.set_filter("b", json!(false)).unwrap();
        assert_ne!(group(&r, 0), group(&r, 1));
        assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
        r.set_filter("b", J::Null).unwrap();
        assert_eq!(group(&r, 0), group(&r, 1));
        assert!(r.render().unwrap() == first);
        r.set_layout_property("b", "visibility", json!("none")).unwrap();
        assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
        r.set_layout_property("b", "visibility", J::Null).unwrap();
        r.set_layer_zoom_range("b", Some(1.), Some(3.)).unwrap();
        assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
        r.set_layer_zoom_range("b", None, None).unwrap();
        assert!(r.render().unwrap() == first);
        assert!(Rc::ptr_eq(&retained, &line(&r)));
    }

    #[test]
    fn edited_filters_follow_global_state_changes() {
        let mut doc = example();
        doc["state"] = json!({"show":{"default":true},"other":{"default":true}});
        doc["layers"][2]["filter"] = json!(["global-state", "other"]);
        let view = View::tile(0, 0, 0, 64);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        let readers = |r: &Renderer| r.style.state_readers.iter().map(|(i, _)| *i).collect::<Vec<_>>();
        assert_eq!(readers(&r), [2]);
        // Compare with an independently compiled, non-ref layer after each key change.
        doc["layers"][1] = json!({"id":"b","type":"fill","source":"s","paint":{"fill-color":"blue"}});
        for key in ["show", "other"] {
            r.set_global_state(None);
            let filter = json!(["global-state", key]);
            r.set_filter("b", filter.clone()).unwrap();
            assert_eq!(readers(&r), [1, 2]);
            assert!(r.render().unwrap() == original);
            assert!(r.set_filter("b", json!(["=="])).is_err());
            doc["layers"][1]["filter"] = filter;
            let mut fresh = Renderer::new(&doc.to_string(), view).unwrap();
            let state = json!({(key): false}).to_string();
            r.set_global_state_json(Some(&state)).unwrap();
            fresh.set_global_state_json(Some(&state)).unwrap();
            let expected = fresh.render().unwrap();
            assert!(expected != original);
            assert!(r.render().unwrap() == expected);
        }
        r.set_filter("b", J::Null).unwrap();
        assert_eq!(readers(&r), [2]);
        r.set_global_state(None);
        assert!(r.render().unwrap() == original);
    }

    #[test]
    fn first_successful_edit_detaches_only_its_renderer() {
        let view = View::tile(0, 0, 0, 64);
        let compiled = CompiledStyle::compile(&example().to_string()).unwrap();
        let mut a = Renderer::from_style(&compiled, view);
        let mut b = Renderer::from_style(&compiled, view);
        let original = b.render().unwrap();
        assert!(a.set_filter("b", json!(["=="])).is_err());
        assert!(Rc::ptr_eq(&a.style, &compiled.style));
        a.set_filter("b", json!(false)).unwrap();
        assert!(!Rc::ptr_eq(&a.style, &compiled.style));
        assert!(Rc::ptr_eq(&b.style, &compiled.style));
        assert!(a.render().unwrap() != original);
        assert!(b.render().unwrap() == original);
        assert!(Renderer::from_style(&compiled, view).render().unwrap() == original);
        drop(compiled);
        b.set_filter("a", json!(false)).unwrap();
        // The ref child keeps the original definition even when its parent is edited first.
        assert!(b.render().unwrap() == original);
        b.set_filter("b", json!(false)).unwrap();
        assert!(b.render().unwrap() != a.render().unwrap());
    }

    #[test]
    fn editing_group_leaders_matches_fresh_compilation() {
        let mut json = example();
        json["state"] = json!({"enabled":{"default":true}});
        json["layers"] = json!([
            {"id":"bg","type":"background"},
            {"id":"red","type":"fill","source":"s","filter":true,"paint":{"fill-color":"red"}},
            {"id":"edge","type":"line","source":"s","paint":{"line-width":1}},
            {"id":"blue","type":"fill","source":"s","filter":true,"paint":{"fill-color":"blue"}},
            {"id":"green","type":"fill","source":"s","filter":false,"paint":{"fill-color":"green"}}
        ]);
        let view = View::tile(0, 0, 0, 64);
        let mut r = Renderer::new(&json.to_string(), view).unwrap();
        r.render().unwrap();
        let groups = |r: &Renderer| {
            r.style.layers.iter().map(|l| (l.layout_group_index(), l.layout_zoom_group_index())).collect::<Vec<_>>()
        };
        for (i, value) in
            [(1, json!(false)), (3, json!(false)), (4, json!(["global-state", "enabled"])), (1, json!(true))]
        {
            r.set_filter(json["layers"][i]["id"].as_str().unwrap(), value.clone()).unwrap();
            json["layers"][i]["filter"] = value;
            let mut fresh = Renderer::new(&json.to_string(), view).unwrap();
            assert_eq!(groups(&r), groups(&fresh));
            assert!(r.render().unwrap() == fresh.render().unwrap());
        }
    }

    #[test]
    fn invalid_edits_are_atomic() {
        let view = View::tile(0, 0, 0, 64);
        let style = example().to_string();
        let mut r = Renderer::new(&style, view).unwrap();
        let first = r.render().unwrap();
        assert!(r.set_layout_property("b", "visibility", json!("bad")).is_err());
        assert!(r.set_layout_property("a", "icon-image", json!("star")).is_err());
        assert!(r.set_filter("b", json!(["=="])).is_err());
        assert!(r.set_filter("missing", json!(false)).is_err());
        assert!(r.set_layer_zoom_range("a", Some(f64::NAN), None).is_err());
        assert!(first == r.render().unwrap());
        r.set_filter("a", json!(false)).unwrap();
        assert!(first == r.render().unwrap());
    }
}
