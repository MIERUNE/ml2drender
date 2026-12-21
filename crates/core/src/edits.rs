//! Layer edits use the same renderer and resource loop as the initial draw.
use super::LayerType;
use super::{Error, J, LayerEdit, PropertyKeys, Renderer, Source, hash::HashSet, render, style};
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

impl Renderer {
    /// Apply a batch atomically and in order. Each edited layer compiles once.
    /// Other renderers sharing a CompiledStyle are unaffected. Check needs()
    /// after the batch for any newly required attributes or glyphs.
    pub fn apply_layer_edits<'a>(&mut self, edits: impl IntoIterator<Item = LayerEdit<'a>>) -> Result<(), Error> {
        // A failed or empty batch must leave the shared style attached.
        let mut detached = (Rc::strong_count(&self.style) > 1).then(|| (*self.style).clone());
        let style = detached.as_mut().unwrap_or_else(|| Rc::get_mut(&mut self.style).unwrap());
        let editor = style.editor.as_mut().ok_or_else(|| Error::Style("invalid layer declarations".into()))?;
        let edits: Vec<LayerEdit<'a>> = edits.into_iter().collect();
        let raw_snapshot: Vec<RawEdit<'a>> = edits
            .iter()
            .filter_map(|e| match e {
                LayerEdit::Layout { id, property, value } => {
                    Some(RawEdit::Layout { id, property, value: value.clone() })
                }
                LayerEdit::Filter { id, filter } => Some(RawEdit::Filter { id, filter: filter.clone() }),
                LayerEdit::ZoomRange { id, min, max } => Some(RawEdit::ZoomRange { id, min: *min, max: *max }),
                _ => None,
            })
            .collect();
        let changes = editor.apply_edits(edits).map_err(|e| Error::Style(e.to_string()))?;
        if changes.edited.is_empty() {
            return Ok(());
        }
        if let Some(raw_layers) = style.raw_layers.as_mut() {
            for edit in raw_snapshot {
                apply_raw_layer_edit(raw_layers, edit);
            }
        }

        let mut dirty = HashSet::default();
        for &i in &changes.affected {
            let layer = &mut style.layers[i];
            let spec = &editor.layers()[i];
            dirty.extend([layer.layout_group_index(), spec.layout_group_index()]);
            if changes.edited.binary_search(&i).is_ok() {
                // An edited filter must no longer use the old shared selection.
                let promote_id = layer.promote_id.take();
                *layer = style::Layer::prepare(spec.clone(), None);
                layer.promote_id = promote_id;
            } else {
                // Peers keep their compiled plans. Only the group indices changed.
                layer.spec = spec.clone();
            }
        }
        for &i in &changes.edited {
            style.update_state_reader(i);
        }
        for &i in &dirty {
            self.feature_dependent[i] = false;
        }
        render::mark_feature_dependent_groups(
            &mut self.feature_dependent,
            changes.affected.iter().map(|&i| &style.layers[i]),
        );

        let mut sources = HashSet::default();
        let mut reset_symbols = false;
        for i in changes.edited {
            let layer = &style.layers[i];
            reset_symbols |= *layer.layer_type() == LayerType::Symbol;
            if let Some(id) = layer.source()
                && let Some(source) = self.sources.get_mut(id)
            {
                sources.insert(id);
                reset_symbols |= source.include_layer_inputs(layer);
            }
        }
        // All final requirements are known. Visit each source's bucket cache once.
        for id in sources {
            self.sources.get_mut(id).unwrap().buckets.get_mut().retain(|_, tile| {
                let mut buckets = tile.borrow_mut();
                buckets.retain(|k, _| !dirty.contains(&k.layout_group()));
                !buckets.is_empty()
            });
        }
        if reset_symbols {
            for (i, group) in &mut style.symbols {
                *group = style.layers[*i].layout_zoom_group_index();
            }
            self.fades = None;
            *self.glyph_plan.get_mut() = None;
        } else {
            self.invalidate_frame();
        }
        if let Some(style) = detached {
            self.style = Rc::new(style);
        }
        Ok(())
    }

    /// Set a layout property. JSON null restores the default.
    pub fn set_layout_property(&mut self, id: &str, name: &str, value: J) -> Result<(), Error> {
        self.apply_layer_edits([LayerEdit::Layout { id, property: name, value }])
    }

    /// Replace the filter. JSON null removes it.
    pub fn set_filter(&mut self, id: &str, filter: J) -> Result<(), Error> {
        self.apply_layer_edits([LayerEdit::Filter { id, filter }])
    }

    /// Set the inclusive minimum and exclusive maximum zoom.
    /// Unlike MapLibre GL JS `setLayerZoomRange`, `None` removes that bound
    /// instead of preserving its previous value.
    pub fn set_layer_zoom_range(&mut self, id: &str, min: Option<f64>, max: Option<f64>) -> Result<(), Error> {
        self.apply_layer_edits([LayerEdit::ZoomRange { id, min, max }])
    }

    /// Set a paint property. JSON null restores the default.
    pub fn set_paint_property(&mut self, id: &str, name: &str, value: J) -> Result<(), Error> {
        let raw_layers =
            self.style.raw_layers.as_ref().ok_or_else(|| Error::Style("invalid layer declarations".into()))?;
        let index = raw_layers
            .iter()
            .position(|l| l["id"].as_str() == Some(id))
            .ok_or_else(|| Error::Style(format!("layer {id:?} not found")))?;
        let mut next_layers = raw_layers.clone();
        let obj =
            next_layers[index].as_object_mut().ok_or_else(|| Error::Style(format!("layer {id:?} is not an object")))?;
        if value.is_null() {
            if let Some(paint) = obj.get_mut("paint").and_then(J::as_object_mut) {
                paint.shift_remove(name);
            }
        } else {
            let paint = obj.entry("paint").or_insert_with(|| J::Object(Default::default()));
            let paint =
                paint.as_object_mut().ok_or_else(|| Error::Style(format!("layer {id:?} paint is not an object")))?;
            paint.insert(name.to_owned(), value);
        }
        let mut doc = serde_json::json!({ "version": 8, "layers": next_layers });
        if let Some(state) = &self.style.raw_state {
            doc["state"] = state.clone();
        }
        let editor = ex_layer_editor(&doc)?;
        let spec = editor.layers()[index].clone();

        let mut detached = (Rc::strong_count(&self.style) > 1).then(|| (*self.style).clone());
        let style = detached.as_mut().unwrap_or_else(|| Rc::get_mut(&mut self.style).unwrap());
        let layer = &mut style.layers[index];
        let dirty_group = layer.layout_group_index();
        let promote_id = layer.promote_id.take();
        *layer = style::Layer::prepare(spec, layer.filter_batch.clone());
        layer.promote_id = promote_id;
        style.editor = Some(editor);
        style.raw_layers = Some(doc["layers"].as_array().cloned().unwrap_or_default());
        style.update_state_reader(index);

        let mut reset_symbols = *style.layers[index].layer_type() == LayerType::Symbol;
        let source_id = style.layers[index].source().map(str::to_owned);
        self.feature_dependent[dirty_group] = false;
        let peers: Vec<_> = style.layers.iter().filter(|l| l.layout_group_index() == dirty_group).collect();
        render::mark_feature_dependent_groups(&mut self.feature_dependent, peers);
        if let Some(src_id) = source_id.as_deref()
            && let Some(source) = self.sources.get_mut(src_id)
        {
            reset_symbols |= source.include_layer_inputs(&style.layers[index]);
            source.buckets.get_mut().retain(|_, tile| {
                let mut buckets = tile.borrow_mut();
                buckets.retain(|k, _| k.layout_group() != dirty_group);
                !buckets.is_empty()
            });
        }
        if reset_symbols {
            self.fades = None;
            *self.glyph_plan.get_mut() = None;
        } else {
            self.invalidate_frame();
        }
        if let Some(style) = detached {
            self.style = Rc::new(style);
        }
        Ok(())
    }
}

fn ex_layer_editor(doc: &J) -> Result<crate::expression::style::LayerEditor, Error> {
    crate::expression::style::LayerEditor::new(doc).map_err(|e| Error::Style(e.to_string()))
}

enum RawEdit<'a> {
    Layout { id: &'a str, property: &'a str, value: J },
    Filter { id: &'a str, filter: J },
    ZoomRange { id: &'a str, min: Option<f64>, max: Option<f64> },
}

fn apply_raw_layer_edit(raw_layers: &mut [J], edit: RawEdit<'_>) {
    let id = match &edit {
        RawEdit::Layout { id, .. } | RawEdit::Filter { id, .. } | RawEdit::ZoomRange { id, .. } => *id,
    };
    let Some(layer) = raw_layers.iter_mut().find(|l| l["id"].as_str() == Some(id)) else { return };
    let Some(obj) = layer.as_object_mut() else { return };
    match edit {
        RawEdit::Layout { property, value, .. } => {
            if value.is_null() {
                if let Some(layout) = obj.get_mut("layout").and_then(J::as_object_mut) {
                    layout.shift_remove(property);
                }
            } else {
                let layout = obj.entry("layout").or_insert_with(|| J::Object(Default::default()));
                if let Some(layout) = layout.as_object_mut() {
                    layout.insert(property.to_owned(), value);
                }
            }
        }
        RawEdit::Filter { filter, .. } => {
            if filter.is_null() {
                obj.shift_remove("filter");
            } else {
                obj.insert("filter".to_owned(), filter);
            }
        }
        RawEdit::ZoomRange { min, max, .. } => {
            match min {
                Some(v) => {
                    obj.insert("minzoom".to_owned(), J::from(v));
                }
                None => {
                    obj.shift_remove("minzoom");
                }
            }
            match max {
                Some(v) => {
                    obj.insert("maxzoom".to_owned(), J::from(v));
                }
                None => {
                    obj.shift_remove("maxzoom");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, View};
    use serde_json::json;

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
        assert_eq!(group(&r, 0), group(&r, 1));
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

        // Move the dependency to another layer in the same revision.
        r.apply_layer_edits([
            LayerEdit::Filter { id: "border", filter: J::Null },
            LayerEdit::Filter { id: "b", filter: json!(["global-state", "show"]) },
        ])
        .unwrap();
        assert_eq!(readers(&r), [1]);
        assert!(r.render().unwrap() == original);
        r.set_global_state_json(Some(r#"{"show":false}"#)).unwrap();
        assert!(r.render().unwrap() != original);
    }

    #[test]
    fn batch_commits_final_groups_once_and_detaches_only_on_success() {
        let view = View::tile(0, 0, 0, 64);
        let compiled = CompiledStyle::compile(&example().to_string()).unwrap();
        let mut r = Renderer::from_style(&compiled, view);
        let initial = r.render().unwrap();
        r.apply_layer_edits([]).unwrap();
        let failed = r.apply_layer_edits([
            LayerEdit::Filter { id: "b", filter: json!(false) },
            LayerEdit::Layout { id: "border", property: "visibility", value: json!("invalid") },
        ]);
        assert!(failed.is_err());
        assert!(Rc::ptr_eq(&r.style, &compiled.style));
        assert!(initial == r.render().unwrap());
        let mut other = Renderer::from_style(&compiled, view);
        r.apply_layer_edits([
            LayerEdit::Filter { id: "b", filter: json!(false) },
            LayerEdit::ZoomRange { id: "a", min: Some(0.), max: None },
            LayerEdit::Layout { id: "border", property: "visibility", value: json!("none") },
            LayerEdit::Filter { id: "b", filter: json!(true) },
        ])
        .unwrap();
        other.set_filter("b", json!(true)).unwrap();
        other.set_layer_zoom_range("a", Some(0.), None).unwrap();
        other.set_layout_property("border", "visibility", json!("none")).unwrap();
        let updated = r.render().unwrap();
        assert!(updated != initial);
        assert!(updated == other.render().unwrap());
        assert!(initial == Renderer::from_style(&compiled, view).render().unwrap());
    }

    #[test]
    fn batch_updates_state_readers_only_on_success() {
        let mut doc = example();
        doc["state"] = json!({"red":{"default":true},"blue":{"default":true}});
        doc["layers"][1] = json!({"id":"b","type":"fill","source":"s","paint":{"fill-color":"blue"}});
        doc["layers"][2]["filter"] = json!(["global-state", "red"]);
        let view = View::tile(0, 0, 0, 64);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        let edits = |filter| {
            [
                LayerEdit::Filter { id: "border", filter: J::Null },
                LayerEdit::Filter { id: "b", filter: json!(["global-state", "blue"]) },
                LayerEdit::Filter { id: "a", filter },
            ]
        };
        let readers = |r: &Renderer| r.style.state_readers.iter().map(|(i, _)| *i).collect::<Vec<_>>();
        assert!(r.apply_layer_edits(edits(json!(["=="]))).is_err());
        assert_eq!(readers(&r), [2]);
        assert!(r.render().unwrap() == original);

        let red = json!(["global-state", "red"]);
        r.apply_layer_edits(edits(red.clone())).unwrap();
        assert_eq!(readers(&r), [0, 1]);
        doc["layers"][0]["filter"] = red;
        doc["layers"][1]["filter"] = json!(["global-state", "blue"]);
        doc["layers"][2].as_object_mut().unwrap().remove("filter");
        for state in [json!({}), json!({"blue": false}), json!({"blue": false, "red": false})] {
            let mut fresh = Renderer::new(&doc.to_string(), view).unwrap();
            let state = state.to_string();
            r.set_global_state_json(Some(&state)).unwrap();
            fresh.set_global_state_json(Some(&state)).unwrap();
            assert!(r.render().unwrap() == fresh.render().unwrap());
        }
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

    #[test]
    fn set_paint_property_updates_rendering_state_and_stays_in_sync_with_layout_edits() {
        let mut doc = example();
        doc["state"] = json!({"accent":{"default":"green"}});
        let view = View::tile(0, 0, 0, 64);
        let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
        let mut r = Renderer::from_style(&compiled, view);
        let initial = r.render().unwrap();
        let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[32 * 64 + 32];
        assert_eq!(center(&initial), [0, 0, 255, 255]);

        // Missing layer is an error and leaves the shared style attached.
        assert!(r.set_paint_property("missing", "fill-color", json!("green")).is_err());
        assert!(Rc::ptr_eq(&r.style, &compiled.style));

        // Update paint to read global-state, verify state reader tracking and rendering.
        r.set_paint_property("b", "fill-color", json!(["global-state", "accent"])).unwrap();
        assert!(!Rc::ptr_eq(&r.style, &compiled.style));
        assert_eq!(center(&r.render().unwrap()), [0, 128, 0, 255]);
        r.set_global_state_json(Some(r#"{"accent":"yellow"}"#)).unwrap();
        assert_eq!(center(&r.render().unwrap()), [255, 255, 0, 255]);

        // Interleave with layout edit and make sure the paint change is preserved.
        r.set_layout_property("border", "visibility", json!("none")).unwrap();
        assert_eq!(center(&r.render().unwrap()), [255, 255, 0, 255]);

        // Null restores the default paint (black fill).
        r.set_paint_property("b", "fill-color", J::Null).unwrap();
        assert_eq!(center(&r.render().unwrap()), [0, 0, 0, 255]);
        assert!(r.style.state_readers.is_empty());

        // Original compiled style and sibling renderers remain untouched.
        assert_eq!(center(&Renderer::from_style(&compiled, view).render().unwrap()), [0, 0, 255, 255]);
    }
}
