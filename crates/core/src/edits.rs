//! Layer edits use the same renderer and resource loop as the initial draw.
use super::{
    Data, Error, J, LayerEdit, LayerType, Layout, Paint, PropertyKeys, PropertyName, Renderer, Source,
    expression::style::Key,
    hash::{HashMap, HashSet},
    style,
    transition::{PartialTransition, is_transitionable},
};
use std::rc::Rc;

fn resolve_property<'a, K: Key>(name: impl PropertyName<'a, K>) -> &'a str {
    match name.resolve() {
        Ok(key) => key.name(),
        Err(raw) => raw,
    }
}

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
        let edits: Vec<LayerEdit<'a>> = edits.into_iter().collect();
        // A failed or empty batch must leave the shared style attached.
        let mut detached = (Rc::strong_count(&self.style) > 1).then(|| (*self.style).clone());
        let style = detached.as_mut().unwrap_or_else(|| Rc::get_mut(&mut self.style).unwrap());
        let editor = style.editor.as_mut().ok_or_else(|| Error::Style("invalid layer declarations".into()))?;
        let changes = editor.apply_edits(edits.iter().cloned()).map_err(Error::StyleDiagnostics)?;
        // Apply per-property `*-transition` updates even when no paint values changed.
        let mut transition_edits = false;
        let mut paint_targets: Vec<(usize, Paint)> = Vec::new();
        let mut pending_transitions: Vec<(usize, Paint, Option<PartialTransition>)> = Vec::new();
        for edit in &edits {
            if let LayerEdit::Paint { id, property, value } = edit
                && let Some(i) = editor.layer_index(id)
            {
                if let Some(base) = property.strip_suffix("-transition") {
                    if let Some(key) = Paint::from_name(base) {
                        let parsed = (!value.is_null()).then(|| PartialTransition::parse(value)).flatten();
                        pending_transitions.push((i, key, parsed));
                        transition_edits = true;
                    }
                } else if let Some(key) = Paint::from_name(property)
                    && is_transitionable(key)
                    && !paint_targets.contains(&(i, key))
                {
                    paint_targets.push((i, key));
                }
            }
        }
        if changes.edited.is_empty() && !transition_edits {
            return Ok(());
        }

        let mut old_specs: HashMap<usize, crate::expression::style::Layer> = HashMap::default();
        for &(i, _) in &paint_targets {
            old_specs.entry(i).or_insert_with(|| style.layers[i].spec.clone());
        }

        let mut dirty = HashMap::default();
        let mut filter_dirty = Vec::new();
        for &i in &changes.affected {
            let layer = &mut style.layers[i];
            let spec = &editor.layers()[i];
            let old = layer.layout_group_index();
            let new = spec.layout_group_index();
            let paint_only = changes.is_paint_only(i);
            // Rounding changes the mesh even for a constant paint value. A layout
            // edit can also move an unchanged peer into or out of a group.
            let rounded = |layer: &crate::expression::style::Layer| {
                layer.paint_properties().is_set(crate::expression::style::Paint::FillRoundedCornerDistance)
            };
            let rebuild = !paint_only || (*spec.layer_type() == LayerType::Fill && (rounded(layer) || rounded(spec)));
            for group in [old, new] {
                let (_, force) = dirty.entry(group).or_insert((self.bucket_inputs[group], false));
                *force |= rebuild;
            }
            self.bucket_inputs[old].remove(layer);
            self.bucket_inputs[new].add(spec);
            if changes.edited.binary_search(&i).is_ok() {
                let promote_id = layer.promote_id.take();
                let paint_transitions = std::mem::take(&mut layer.paint_transitions);
                let filter_batch = if paint_only {
                    layer.filter_batch.take()
                } else {
                    filter_dirty.push(i);
                    None
                };
                *layer = style::Layer::prepare(i, spec.clone(), filter_batch);
                layer.promote_id = promote_id;
                layer.paint_transitions = paint_transitions;
            } else {
                // Peers keep their compiled plans. Only the group indices changed.
                layer.spec = spec.clone();
            }
        }
        for (i, key, parsed) in pending_transitions {
            match parsed {
                Some(tr) => {
                    style.layers[i].paint_transitions.insert(key, tr);
                }
                None => {
                    style.layers[i].paint_transitions.remove(&key);
                }
            }
        }
        let base_transition = style.transition;
        for (i, key) in paint_targets {
            if let Some(old_spec) = old_specs.get(&i)
                && changes.paint_edited.binary_search(&i).is_ok()
            {
                let timing = if !style.layers[i].paint(key).is_feature_constant() {
                    crate::transition::TransitionTiming { duration: 0.0, delay: 0.0 }
                } else {
                    style.layers[i].paint_transitions.get(&key).copied().unwrap_or_default().resolve(base_transition)
                };
                // GL JS keeps an unset `fill-outline-color` tied to `fill-color` until `now > end`.
                let old_prop = if key == Paint::FillOutlineColor && !old_spec.paint_properties().is_set(key) {
                    None
                } else {
                    Some(old_spec.paint(key).clone())
                };
                let target_unset = key == Paint::FillOutlineColor && !style.layers[i].paint_properties().is_set(key);
                self.paint_transitions.record(i, key, old_prop, target_unset, timing);
            }
        }
        if !filter_dirty.is_empty() {
            for (i, group) in editor.layers().filter_groups_for_layers(&filter_dirty) {
                style.layers[i].filter_batch = group.map(Rc::new);
            }
        }
        for &i in &changes.edited {
            style.update_state_reader(i);
        }

        // Reuse a constant mesh only if every member still needs the same inputs.
        dirty.retain(|&group, (before, force)| {
            *force
                || before.per_feature()
                || *before != self.bucket_inputs[group]
                || !matches!(style.layers[group].layer_type(), LayerType::Fill | LayerType::Line)
        });

        let mut sources = HashSet::default();
        let mut reset_symbols = false;
        for &i in &changes.edited {
            let layer = &style.layers[i];
            let paint_only = changes.is_paint_only(i);
            if !paint_only {
                reset_symbols |= *layer.layer_type() == LayerType::Symbol;
            }
            if let Some(id) = layer.source()
                && let Some(source) = self.sources.get_mut(id)
            {
                if !dirty.is_empty() {
                    sources.insert(id);
                }
                reset_symbols |= source.include_layer_inputs(layer);
            }
        }
        // All final requirements are known. Visit each source's bucket cache once.
        for id in sources {
            self.sources.get_mut(id).unwrap().buckets.get_mut().retain(|_, tile| {
                let mut buckets = tile.borrow_mut();
                buckets.retain(|k, _| !dirty.contains_key(&k.layout_group()));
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

    /// Set a layout property using a typed [`Layout`] key or JSON property name.
    /// Accepts plain Rust literals (`"none"`, `true`, `12.0`) or `serde_json::Value` expressions;
    /// JSON null restores the default.
    pub fn set_layout_property<'a>(
        &mut self,
        id: &str,
        name: impl PropertyName<'a, Layout>,
        value: impl Into<J>,
    ) -> Result<(), Error> {
        self.apply_layer_edits([LayerEdit::Layout { id, property: resolve_property(name), value: value.into() }])
    }

    /// Set a paint property using a typed [`Paint`] key or JSON property name.
    /// Accepts plain Rust literals (`"red"`, `3.0`) or `serde_json::Value` expressions;
    /// JSON null restores the default. Static `render()` applies the new value immediately,
    /// while `render_frame_ms()` interpolates transitionable properties using the style's
    /// `transition` and `<property>-transition` timings. Check `needs()` afterwards if the
    /// property reads new tile attributes.
    pub fn set_paint_property<'a>(
        &mut self,
        id: &str,
        name: impl PropertyName<'a, Paint>,
        value: impl Into<J>,
    ) -> Result<(), Error> {
        self.apply_layer_edits([LayerEdit::Paint { id, property: resolve_property(name), value: value.into() }])
    }

    /// Replace the filter. Accepts `serde_json::Value` expressions or plain booleans;
    /// JSON null removes the filter.
    pub fn set_filter(&mut self, id: &str, filter: impl Into<J>) -> Result<(), Error> {
        self.apply_layer_edits([LayerEdit::Filter { id, filter: filter.into() }])
    }

    /// Set the inclusive minimum and exclusive maximum zoom.
    /// Unlike MapLibre GL JS `setLayerZoomRange`, `None` removes that bound
    /// instead of preserving its previous value.
    pub fn set_layer_zoom_range(&mut self, id: &str, min: Option<f64>, max: Option<f64>) -> Result<(), Error> {
        self.apply_layer_edits([LayerEdit::ZoomRange { id, min, max }])
    }

    /// Update an inline GeoJSON FeatureCollection with stable string or safe integer IDs.
    /// Remove IDs first, replace existing features in place, then append new IDs in input order.
    /// Feature state stays attached to IDs until explicitly cleared or the source is retired.
    pub fn update_geojson(&mut self, id: &str, upsert: &[J], remove: &[J]) -> Result<(), Error> {
        let update = self.prepare_geojson(id, upsert, remove)?;
        self.commit_geojson(id, update);
        Ok(())
    }

    fn prepare_geojson(&self, id: &str, upsert: &[J], remove: &[J]) -> Result<super::geojson::Update, Error> {
        let Some(Data::GeoJson(index)) = self.sources.get(id).map(|s| &s.data) else {
            return Err(Error::Style(format!("Expected an inline GeoJSON source {id:?}")));
        };
        index.prepare_update(upsert, remove)
    }

    fn commit_geojson(&mut self, id: &str, update: super::geojson::Update) {
        let source = self.sources.get_mut(id).unwrap();
        let Data::GeoJson(index) = &mut source.data else { unreachable!() };
        let dirty = Rc::make_mut(index).commit_update(update);
        source.vector_layers.get_mut().retain(|&(_, t, _), _| !dirty.touches(t));
        source.buckets.get_mut().retain(|&(_, t, _), _| !dirty.touches(t));
        self.glyph_urls.get_mut().clear();
        *self.glyph_plan.get_mut() = None;
        // Refresh placement and pixels but retain cross-tile matching and
        // independent raster transitions during a stream of point updates.
        self.invalidate_frame();
    }

    /// Parse a JSON array of layer edits and apply them atomically.
    ///
    /// Each entry is an object with `"type"` set to `"paint"`, `"layout"`, `"filter"`,
    /// `"zoom-range"` or `"update-geojson"`. Supply at most one update per source.
    pub fn apply_layer_edits_json(&mut self, json: &str) -> Result<(), Error> {
        let root: J = serde_json::from_str(json).map_err(|e| Error::Style(format!("invalid layer edits JSON: {e}")))?;
        let items = root.as_array().ok_or_else(|| Error::Style("layer edits must be a JSON array".into()))?;
        let mut edits = Vec::with_capacity(items.len());
        let mut updates = HashMap::default();
        for (index, item) in items.iter().enumerate() {
            let obj =
                item.as_object().ok_or_else(|| Error::Style(format!("layer edit[{index}] must be a JSON object")))?;
            let kind = obj
                .get("type")
                .and_then(J::as_str)
                .ok_or_else(|| Error::Style(format!("layer edit[{index}] missing string 'type'")))?;
            let id = obj
                .get("id")
                .and_then(J::as_str)
                .ok_or_else(|| Error::Style(format!("layer edit[{index}] missing string 'id'")))?;
            let edit = match kind {
                "update-geojson" => {
                    let list = |name: &str| match obj.get(name) {
                        None => Ok(&[][..]),
                        Some(J::Array(values)) => Ok(values.as_slice()),
                        _ => Err(Error::Style(format!("Expected an array for {name}"))),
                    };
                    let update = self.prepare_geojson(id, list("upsert")?, list("remove")?)?;
                    if updates.insert(id, update).is_some() {
                        return Err(Error::Style(format!("More than one GeoJSON update for {id:?}")));
                    }
                    continue;
                }
                "paint" | "layout" => {
                    let property = obj
                        .get("property")
                        .and_then(J::as_str)
                        .ok_or_else(|| Error::Style(format!("layer edit[{index}] missing string 'property'")))?;
                    let value = obj.get("value").cloned().unwrap_or(J::Null);
                    if kind == "paint" {
                        LayerEdit::Paint { id, property, value }
                    } else {
                        LayerEdit::Layout { id, property, value }
                    }
                }
                "filter" => LayerEdit::Filter { id, filter: obj.get("filter").cloned().unwrap_or(J::Null) },
                "zoom-range" => {
                    let bound = |key: &str| -> Result<Option<f64>, Error> {
                        match obj.get(key) {
                            None | Some(J::Null) => Ok(None),
                            Some(v) => v.as_f64().map(Some).ok_or_else(|| {
                                Error::Style(format!("layer edit[{index}] '{key}' must be a number or null"))
                            }),
                        }
                    };
                    LayerEdit::ZoomRange { id, min: bound("min")?, max: bound("max")? }
                }
                other => return Err(Error::Style(format!("layer edit[{index}] unknown type '{other}'"))),
            };
            edits.push(edit);
        }
        if updates.is_empty() {
            return self.apply_layer_edits(edits);
        }
        // Validate and apply the style before installing any prepared data.
        if !edits.is_empty() {
            self.apply_layer_edits(edits)?;
        }
        for (id, update) in updates {
            self.commit_geojson(id, update);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, View};
    use serde_json::json;

    fn patch_style(features: Vec<J>) -> J {
        json!({"version":8,"sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
            "layers":[{"id":"areas","type":"fill","source":"s","paint":{"fill-color":"orange"}},
                {"id":"points","type":"circle","source":"s","paint":{"circle-color":["get","color"],"circle-radius":9}}]})
    }

    fn point(id: i32, x: f64, color: &str) -> J {
        json!({"type":"Feature","id":id,"properties":{"color":color},"geometry":{"type":"Point","coordinates":[x,20]}})
    }

    #[test]
    fn geojson_updates_invalidate_old_and_new_tiles_only_and_keep_shared_styles_immutable() {
        use crate::tile::TileId;
        let polygon = json!({"type":"Feature","id":2,"properties":{},"geometry":{"type":"Polygon",
            "coordinates":[[[105,15],[120,15],[120,25],[105,25],[105,15]]]}});
        let mut doc = patch_style(vec![point(1, -112.5, "red"), polygon]);
        let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
        let view = |x| View::tile(3, x, 3, 512);
        let id = |x| TileId { z: 3, x, y: 3 };
        let mut r = Renderer::from_style(&compiled, view(1));
        let first = r.render().unwrap();
        for x in [3, 6] {
            r.set_view(view(x));
            r.render().unwrap();
        }
        let unchanged = r.sources["s"].vector_layers.borrow()[&(id(6), id(6), false)].clone();
        let mesh = r.sources["s"].buckets.borrow().iter().find(|((_, t, _), _)| *t == id(6)).unwrap().1.clone();
        r.set_feature_states_json(Some(r#"[{"source":"s","id":1,"state":{"visible":true}}]"#)).unwrap();
        let rev = r.feature_state_revision;
        let replacement = point(1, -22.5, "blue");
        r.update_geojson("s", std::slice::from_ref(&replacement), &[]).unwrap();
        doc["sources"]["s"]["data"]["features"][0] = replacement;
        assert_eq!(rev, r.feature_state_revision);
        assert!(r.feature_states.contains_key("s"));
        assert!(Rc::ptr_eq(&r.style, &compiled.style));
        let src = &r.sources["s"];
        for x in [1, 3] {
            assert!(!src.vector_layers.borrow().contains_key(&(id(x), id(x), false)));
        }
        assert!(unchanged.shares_storage(&src.vector_layers.borrow()[&(id(6), id(6), false)]));
        assert!(src.buckets.borrow().values().any(|v| Rc::ptr_eq(&mesh, v)));
        for x in [1, 3, 6] {
            r.set_view(view(x));
            let image = r.render().unwrap();
            if x == 1 {
                assert!(image != first);
            }
            assert!(image == Renderer::new(&doc.to_string(), view(x)).unwrap().render().unwrap());
        }
        assert!(first == Renderer::from_style(&compiled, view(1)).render().unwrap());
    }

    #[test]
    fn geojson_empty_geometries_keep_their_slot_until_removal_and_reinsertion() {
        let mut hidden = point(2, 0., "blue");
        hidden["geometry"] = J::Null;
        let mut doc = patch_style(vec![point(1, 0., "red"), hidden, point(3, 0., "lime")]);
        let view = View::tile(0, 0, 0, 512);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        let inside = original.as_chunks::<4>().0.iter().position(|&pixel| pixel == [0, 255, 0, 255]).unwrap() * 4;
        for remove in [vec![], vec![json!("2")]] {
            let blue = point(2, 0., "blue");
            r.update_geojson("s", std::slice::from_ref(&blue), &remove).unwrap();
            let rows = doc["sources"]["s"]["data"]["features"].as_array_mut().unwrap();
            if remove.is_empty() {
                rows[1] = blue;
            } else {
                rows.remove(1);
                rows.push(blue);
            }
            let actual = r.render().unwrap();
            assert!(actual == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
            let Data::GeoJson(index) = &r.sources["s"].data else { panic!() };
            let ids: Vec<_> =
                index.tile(0, 0, 0).features.iter().map(|f| f.id.as_ref().unwrap().wire_id().unwrap()).collect();
            assert_eq!(ids, if remove.is_empty() { [1, 2, 3] } else { [1, 3, 2] });
            assert_eq!(actual[inside..inside + 4], if remove.is_empty() { [0, 255, 0, 255] } else { [0, 0, 255, 255] });
        }
    }

    #[test]
    fn geojson_batch_rejection_preserves_data_and_style() {
        let mut doc = patch_style(vec![point(1, 0., "red")]);
        let view = View::tile(0, 0, 0, 256);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let first = r.render().unwrap();
        let paint = json!({"type":"paint","id":"points","property":"circle-color","value":"blue"});
        let update = json!({"type":"update-geojson","id":"s","remove":[1]});
        for batch in [
            json!([update, {"type":"paint","id":"unknown","property":"circle-color","value":"red"}]),
            json!([paint, {"type":"update-geojson","id":"s","upsert":[{"type":"Feature","geometry":null}]}]),
            json!([paint, {"type":"update-geojson","id":"s","remove":[false]}]),
            json!([update, update]),
            json!([paint, {"type":"update-geojson","id":"s","upsert":[{"type":"Feature","id":1,"geometry":{}}]}]),
        ] {
            assert!(r.apply_layer_edits_json(&batch.to_string()).is_err());
            assert!(first == r.render().unwrap());
        }
        r.apply_layer_edits_json(
            &json!([paint,{"type":"update-geojson","id":"s","upsert":[point(1,30.,"red")]}]).to_string(),
        )
        .unwrap();
        doc["layers"][1]["paint"]["circle-color"] = json!("blue");
        doc["sources"]["s"]["data"]["features"][0] = point(1, 30., "red");
        let changed = r.render().unwrap();
        assert!(changed != first);
        assert!(changed == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
    }

    #[test]
    fn geojson_promoted_ids_and_wrapped_fragments_match_rebuilding_the_collection() {
        let mut doc = patch_style(vec![point(1, 178., "red"), point(2, -179., "blue")]);
        doc["sources"]["s"]["promoteId"] = json!("color");
        let mut r = Renderer::new(&doc.to_string(), View::tile(0, 0, 0, 128)).unwrap();
        let multi = json!({"type":"Feature","properties":{"color":"red"},"geometry":{"type":"GeometryCollection",
            "geometries":[{"type":"MultiPoint","coordinates":[[-179,20],[178,20]]},{"type":"Point","coordinates":[-175,20]}]}});
        let green = point(1, 179., "green");
        r.update_geojson("s", &[multi.clone(), green.clone()], &[json!("blue")]).unwrap();
        doc["sources"]["s"]["data"]["features"] = json!([multi, green]);
        for view in [View::tile(0, 0, 0, 256), View::tile(3, 0, 3, 512), View::tile(3, 7, 3, 512)] {
            r.set_view(view);
            assert!(r.render().unwrap() == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        }
        let mut duplicate = point(3, 178., "green");
        assert!(r.update_geojson("s", &[green, duplicate.clone()], &[]).is_err());
        duplicate["properties"] = json!({});
        assert!(r.update_geojson("s", &[duplicate], &[]).is_err());
    }

    #[test]
    fn geojson_computed_membership_and_ambiguous_ids_require_replacement() {
        let mut duplicate = point(2, 0., "blue");
        duplicate["id"] = json!("1");
        for extra in [
            json!({"cluster":true}),
            json!({"generateId":true}),
            json!({"filter":["has","color"]}),
            json!({"data":"test://points"}),
            json!({"data":{"type":"FeatureCollection","features":[point(1,0.,"red"),duplicate]}}),
        ] {
            let mut doc = patch_style(vec![point(1, 0., "red")]);
            doc["sources"]["s"].as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let mut r = Renderer::new(&doc.to_string(), View::tile(0, 0, 0, 32)).unwrap();
            assert!(r.update_geojson("s", &[], &[json!(1)]).is_err());
        }
    }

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
    fn mixed_batch_refreshes_filters_without_evicting_unrelated_constant_meshes() {
        let mut doc = example();
        doc["sources"]["t"] = doc["sources"]["s"].clone();
        doc["layers"][0]["filter"] = json!(true);
        doc["layers"][2]["source"] = json!("t");
        doc["layers"][2]["filter"] = json!(true);
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        let fill = |r: &Renderer| {
            r.sources["s"].buckets.borrow().values().find_map(|tile| tile.borrow().values().next().cloned()).unwrap()
        };
        let batch = |r: &Renderer, i: usize| r.style.layers[i].filter_batch.as_ref().unwrap().clone();
        let (mesh, fills, lines) = (fill(&r), batch(&r, 1), batch(&r, 2));
        r.apply_layer_edits([
            LayerEdit::Paint { id: "b", property: "fill-color", value: json!("lime") },
            LayerEdit::Filter { id: "border", filter: json!(false) },
        ])
        .unwrap();
        doc["layers"][1]["paint"]["fill-color"] = json!("lime");
        doc["layers"][2]["filter"] = json!(false);
        let actual = r.render().unwrap();
        assert!(actual != original);
        assert!(actual == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        assert!(Rc::ptr_eq(&mesh, &fill(&r)));
        assert!(Rc::ptr_eq(&fills, &batch(&r, 1)));
        assert!(!Rc::ptr_eq(&lines, &batch(&r, 2)));
        assert!(r.bucket_inputs == crate::render::bucket_inputs(&r.style.layers));
    }

    #[test]
    fn adding_and_clearing_rounding_rebuilds_the_fill_mesh() {
        let mut doc = example();
        doc["layers"].as_array_mut().unwrap().truncate(1);
        let view = View::tile(0, 0, 0, 256);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        let key = "fill-rounded-corner-distance";
        doc["layers"][0]["paint"][key] = json!(5000000);
        r.set_paint_property("a", key, json!(5000000)).unwrap();
        let rounded = r.render().unwrap();
        assert!(rounded != original);
        assert!(rounded == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        r.set_paint_property("a", key, J::Null).unwrap();
        assert!(r.render().unwrap() == original);
    }

    #[test]
    fn paint_edits_reuse_constant_meshes_and_rebuild_for_a_data_driven_peer() {
        let mut doc = example();
        doc["sources"]["s"]["data"]["properties"]["tone"] = json!("yellow");
        let view = View::tile(0, 0, 0, 128);
        let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
        let mut r = Renderer::from_style(&compiled, view);
        let original = r.render().unwrap();
        let mesh = |r: &Renderer, i: usize| {
            let group = r.style.layers[i].layout_group_index();
            let cache = r.sources["s"].buckets.borrow();
            cache
                .values()
                .find_map(|b| b.borrow().iter().find_map(|(k, v)| (k.layout_group() == group).then(|| Rc::clone(v))))
                .unwrap()
        };
        let (fill, line) = (mesh(&r, 0), mesh(&r, 2));
        for (color, same) in [(json!("lime"), true), (json!(["get", "tone"]), false), (J::Null, false)] {
            r.set_paint_property("b", "fill-color", color.clone()).unwrap();
            if color.is_null() {
                doc["layers"][1].as_object_mut().unwrap().remove("paint");
            } else {
                doc["layers"][1]["paint"]["fill-color"] = color;
            }
            let pixels = r.render().unwrap();
            assert!(pixels != original);
            assert!(pixels == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
            assert_eq!(Rc::ptr_eq(&fill, &mesh(&r, 1)), same);
            assert!(Rc::ptr_eq(&line, &mesh(&r, 2)));
        }
        assert!(Renderer::from_style(&compiled, view).render().unwrap() == original);
    }

    #[test]
    fn paint_edits_track_state_and_roll_back_an_invalid_mixed_batch() {
        let mut doc = example();
        doc["state"] = json!({"color":{"default":"blue"}});
        let view = View::tile(0, 0, 0, 64);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        r.set_paint_property("b", "fill-color", json!(["global-state", "color"])).unwrap();
        assert!(r.render().unwrap() == original);
        r.set_global_state_json(Some(r#"{"color":"lime"}"#)).unwrap();
        let green = r.render().unwrap();
        assert_eq!(green.as_chunks::<4>().0[32 * 64 + 32], [0, 255, 0, 255]);
        assert!(
            r.apply_layer_edits([
                LayerEdit::Layout { id: "b", property: "visibility", value: json!("none") },
                LayerEdit::Paint { id: "a", property: "fill-opacity", value: json!(-1) }
            ])
            .is_err()
        );
        assert!(r.render().unwrap() == green);
        r.set_global_state(None);
        assert!(r.render().unwrap() == original);
    }

    #[test]
    fn a_peer_populating_the_bucket_first_keeps_geometry_for_spatial_paint() {
        let mut doc = example();
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let first = r.render().unwrap();
        // The opaque red fill builds this bucket before the feature-dependent peer.
        let color = json!(["case",["<",["distance",{"type":"Point","coordinates":[0,0]}],1000],"lime","black"]);
        r.set_paint_property("b", "fill-color", color.clone()).unwrap();
        let actual = r.render().unwrap();
        assert_eq!(actual.as_chunks::<4>().0[64 * 128 + 64], [0, 255, 0, 255]);
        doc["layers"][1]["paint"]["fill-color"] = color;
        assert!(actual == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        r.set_paint_property("b", "fill-color", json!("blue")).unwrap();
        assert!(r.render().unwrap() == first);
    }

    #[test]
    fn paint_edits_keep_geometry_for_an_unedited_peer() {
        let mut doc = example();
        doc["layers"][1]["paint"]["fill-color"] =
            json!(["case",["<",["distance",{"type":"Point","coordinates":[0,0]}],1000],"lime","black"]);
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[64 * 128 + 64];
        assert_eq!(center(&r.render().unwrap()), [0, 255, 0, 255]);

        // Only the first fill changes. The second still reads the shared coordinates.
        r.set_paint_property("a", "fill-color", json!("yellow")).unwrap();
        doc["layers"][0]["paint"]["fill-color"] = json!("yellow");
        let actual = r.render().unwrap();
        assert_eq!(center(&actual), [0, 255, 0, 255]);
        assert!(actual == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());

        // Move the reader to its own group, then merge two readers and drop one.
        r.set_filter("b", json!(true)).unwrap();
        assert!(r.bucket_inputs == crate::render::bucket_inputs(&r.style.layers));
        r.apply_layer_edits([
            LayerEdit::Filter { id: "b", filter: J::Null },
            LayerEdit::Paint {
                id: "a",
                property: "fill-color",
                value: doc["layers"][1]["paint"]["fill-color"].clone(),
            },
        ])
        .unwrap();
        assert!(r.bucket_inputs == crate::render::bucket_inputs(&r.style.layers));
        r.set_paint_property("a", "fill-color", json!("yellow")).unwrap();
        assert!(r.render().unwrap() == actual);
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
            assert_eq!(
                r.style.layers.iter().map(|l| l.filter_batch.is_some()).collect::<Vec<_>>(),
                fresh.style.layers.iter().map(|l| l.filter_batch.is_some()).collect::<Vec<_>>(),
            );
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
        assert!(r.set_paint_property("b", "line-width", json!(2)).is_err());
        assert!(r.set_paint_property("b", "fill-opacity", json!("bad")).is_err());
        assert!(r.set_filter("b", json!(["=="])).is_err());
        assert!(r.set_filter("missing", json!(false)).is_err());
        assert!(r.set_layer_zoom_range("a", Some(f64::NAN), None).is_err());
        assert!(first == r.render().unwrap());
        r.set_filter("a", json!(false)).unwrap();
        assert!(first == r.render().unwrap());
    }

    #[test]
    fn json_layer_edits_apply_atomically_and_reject_invalid_payloads() {
        let view = View {
            center: [0.0, 0.0],
            zoom: 1.0,
            bearing: 0.0,
            width: 64,
            height: 64,
            pixel_ratio: 1.0,
            margin: 0,
            tiled: false,
        };
        let mut r = Renderer::new(&example().to_string(), view).unwrap();
        let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[32 * 64 + 32];
        assert_eq!(center(&r.render().unwrap()), [0, 0, 255, 255]);

        r.apply_layer_edits_json(
            &json!([
                {"type": "paint", "id": "b", "property": "fill-color", "value": "lime"},
                {"type": "layout", "id": "border", "property": "visibility", "value": "none"},
                {"type": "zoom-range", "id": "a", "min": 0, "max": null}
            ])
            .to_string(),
        )
        .unwrap();
        let green = r.render().unwrap();
        assert_eq!(center(&green), [0, 255, 0, 255]);

        assert!(r.apply_layer_edits_json("not json").is_err());
        assert!(r.apply_layer_edits_json(r#"[{"type":"unknown","id":"b"}]"#).is_err());
        // Atomic rollback on invalid edit in a batch.
        assert!(
            r.apply_layer_edits_json(
                &json!([
                    {"type": "filter", "id": "b", "filter": false},
                    {"type": "paint", "id": "a", "property": "fill-opacity", "value": -1}
                ])
                .to_string()
            )
            .is_err()
        );
        assert!(r.render().unwrap() == green);

        r.apply_layer_edits_json(&json!([{"type": "filter", "id": "b", "filter": false}]).to_string()).unwrap();
        assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
    }

    #[test]
    fn typed_keys_plain_literals_and_structured_diagnostics() {
        let view = View::tile(0, 0, 0, 64);
        let mut r = Renderer::new(&example().to_string(), view).unwrap();
        let center = |pixels: &[u8]| pixels.as_chunks::<4>().0[32 * 64 + 32];
        assert_eq!(center(&r.render().unwrap()), [0, 0, 255, 255]);

        // Plain literals and typed Paint/Layout keys work without wrapping in json!().
        r.set_paint_property("b", "fill-color", "lime").unwrap();
        assert_eq!(center(&r.render().unwrap()), [0, 255, 0, 255]);
        r.set_paint_property("b", Paint::FillColor, "cyan").unwrap();
        assert_eq!(center(&r.render().unwrap()), [0, 255, 255, 255]);
        r.set_paint_property("border", "line-width", 3.0).unwrap();
        r.set_paint_property("border", Paint::LineWidth, json!(["interpolate", ["linear"], ["zoom"], 0, 1, 10, 4]))
            .unwrap();
        r.set_layout_property("b", Layout::Visibility, "none").unwrap();
        assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
        r.set_layout_property("b", Layout::Visibility, J::Null).unwrap();
        assert_eq!(center(&r.render().unwrap()), [0, 255, 255, 255]);
        r.set_filter("b", false).unwrap();
        assert_eq!(center(&r.render().unwrap()), [255, 0, 0, 255]);
        r.set_filter("b", J::Null).unwrap();
        assert_eq!(center(&r.render().unwrap()), [0, 255, 255, 255]);

        // Validation errors preserve structured VM diagnostics (path, code, severity, message).
        let err = r.set_paint_property("b", Paint::FillOpacity, -1.0).unwrap_err();
        let diags = err.diagnostics().expect("structured diagnostics preserved");
        assert!(!diags.is_empty());
        assert_eq!(diags[0].path, "layers[1].paint[\"fill-opacity\"]");
        assert!(err.to_string().starts_with("style error: "));
    }
}
