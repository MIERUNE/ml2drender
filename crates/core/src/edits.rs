//! Layer edits use the same renderer and resource loop as the initial draw.
use super::{
    Data, Error, J, LayerEdit, LayerType, Layout, Paint, PropertyKeys, PropertyName, RasterFades, Renderer, Source,
    SourceKind,
    expression::{
        GlobalState,
        style::{Key, LayerChanges},
    },
    hash::{HashMap, HashSet},
    render::{BucketInputs, atmosphere::Atmosphere, fill},
    style,
    transition::{self, PaintChange, PaintTransitions, is_transitionable},
};
use std::sync::Arc;

fn resolve_property<'a, K: Key>(name: impl PropertyName<'a, K>) -> &'a str {
    match name.resolve() {
        Ok(key) => key.name(),
        Err(raw) => raw,
    }
}

/// A replaced source with more features than this redraws the frame. Its rectangles rarely stay
/// within the dirty-region budget.
const MAX_REPLACED_FEATURES: usize = 32;

impl Source {
    // The decoder may already have discarded keys. Widen the selection only
    // when the edit needs them. The host can satisfy needs() from its tile cache.
    fn include_layer_inputs(&mut self, layer: &style::Layer, queries: bool) -> bool {
        let Some(name) = layer.source_layer() else { return false };
        if self.all_layers() || !crate::layer_traits::traits(layer.layer_type()).drawn {
            return false;
        }
        let Some(requirements) = self.requirements_mut() else { return false };
        let queryable = crate::query::needs_properties(layer.layer_type());
        let mut extra = if queries && queryable { PropertyKeys::All } else { PropertyKeys::for_layers([&layer.spec]) };
        if let Some(filter) = &layer.source_filter {
            filter.include_properties(&mut extra);
        }
        if let (PropertyKeys::Known(keys), Some(id)) = (&mut extra, &layer.promote_id) {
            keys.extend([id.clone(), "cluster".into(), "cluster_id".into()]);
        }
        let old = requirements.get(name);
        let more_keys = old.is_none_or(|req| !crate::property_keys_cover(&req.keys, &extra));
        let more_zoom = old.is_none_or(|req| req.max_zoom < layer.max_zoom());
        if !more_keys && !more_zoom && (!queryable || old.is_some_and(|r| r.queryable)) {
            return false;
        }
        let req = Arc::make_mut(requirements).entry(name.to_owned()).or_insert_with(|| crate::LayerRequirements {
            keys: PropertyKeys::Known(Default::default()),
            max_zoom: f64::NEG_INFINITY,
            queryable,
        });
        req.queryable |= queryable;
        if more_keys {
            match (&mut req.keys, extra) {
                (PropertyKeys::Known(keys), PropertyKeys::Known(extra)) => keys.extend(extra),
                _ => req.keys = PropertyKeys::All,
            }
        }
        if !more_zoom && !more_keys {
            return false;
        }
        // A cached overzoom slice can omit entire layers beyond their old maximum.
        req.max_zoom = req.max_zoom.max(layer.max_zoom());
        if more_keys {
            self.clear_tiles();
        } else {
            self.clear_derived();
        }
        true
    }
}

fn not_editable() -> Error {
    Error::Style("layers cannot be edited: invalid declarations or a style compiled for drawing only".into())
}

pub(crate) fn invalid_source(id: &str) -> Error {
    Error::Style(format!("invalid or unsupported source {id:?}"))
}

/// The VM validates declarations and compiles expressions. Geometry
/// validation stays with the renderer, before it builds a local index.
pub(crate) fn check_source(id: &str, source: J) -> Result<crate::VmSource, Error> {
    if source["type"] == "geojson" && !source["data"].is_string() && !crate::geojson::valid_update(&source["data"]) {
        return Err(invalid_source(id));
    }
    if source["type"] == "geojson"
        && source.get("heightMode").is_some_and(|v| !matches!(v.as_str(), Some("none" | "absolute" | "ground")))
    {
        return Err(invalid_source(id));
    }
    check_source_kind(id, &source)?;
    crate::VmSource::parse(id, source).map_err(Error::StyleDiagnostics)
}

/// Reject a type outside the style specification and, in a source with a closed set of fields, an unknown one.
///
/// Tiled sources stay open. The specification lets them carry any TileJSON field, raster-dem included.
fn check_source_kind(id: &str, source: &J) -> Result<(), Error> {
    match source["type"].as_str() {
        Some("geojson" | "image" | "video") => {
            // Only the names matter. Leave out the values, which can hold a large inline collection.
            let fields = source.as_object().into_iter().flatten();
            let names: serde_json::Map<_, _> =
                fields.map(|(k, v)| (k.clone(), if k == "type" { v.clone() } else { J::Null })).collect();
            let mut sources = serde_json::Map::new();
            sources.insert(id.to_owned(), J::Object(names));
            check_known_fields(serde_json::json!({"version": 8, "sources": sources, "layers": []}))
        }
        Some("vector" | "raster" | "raster-dem") | None => Ok(()),
        Some(kind) => Err(Error::Style(format!("sources[{id:?}].type: unknown source type {kind:?}"))),
    }
}

/// Reject the fields that the VM does not know in a document holding only the sections to check.
/// Without the rest of the root, a finding cannot come from a root field, whose unknown names are allowed.
pub(crate) fn check_known_fields(sections: J) -> Result<(), Error> {
    use crate::expression::style::{DiagnosticCode, lint};
    let unknown: Vec<_> = lint(&sections).into_iter().filter(|d| d.code == DiagnosticCode::UnknownProperty).collect();
    if unknown.is_empty() { Ok(()) } else { Err(Error::StyleDiagnostics(unknown.into())) }
}

struct DeclarationScratch {
    dirty: HashMap<usize, (BucketInputs, bool)>,
    sources: HashSet<String>,
    filter_dirty: Vec<usize>,
}

struct PaintTransitionTargets {
    paint_targets: Vec<(usize, Paint)>,
    default_targets: Vec<(usize, Paint)>,
    old_specs: HashMap<usize, crate::expression::style::Layer>,
}

struct StagedPatch<'a> {
    revision: Option<u64>,
    edits: Vec<LayerEdit<'a>>,
    updates: HashMap<&'a str, Arc<crate::geojson::GeoJsonIndex>>,
    feature_updates: HashMap<&'a str, super::geojson::Update>,
    sources: HashMap<&'a str, Option<Source>>,
    promotions: HashMap<&'a str, crate::PromoteId>,
    retired: HashSet<&'a str>,
}

fn apply_order_changes(
    style: &mut style::Style,
    changes: &LayerChanges,
    bucket_inputs: &mut HashMap<usize, BucketInputs>,
    paint_transitions: &mut PaintTransitions,
    raster_fades: &mut Option<Box<RasterFades>>,
    #[cfg(feature = "cpu-extrusion")] shadow_strips: &mut crate::render::extrusion::Kept,
    scratch: &mut DeclarationScratch,
) {
    let mut retired = HashSet::default();
    let mut retired_filters = HashSet::default();
    for &i in changes.removed() {
        let layer = &style.layers[i];
        retired.insert(layer.index);
        #[cfg(feature = "cpu-extrusion")]
        if layer.layer_type() == &LayerType::FillExtrusion {
            shadow_strips.remove(layer.id());
        }
        if layer.filter_batch.is_some() {
            retired_filters.insert(layer.filter_id);
        }
        let inputs = bucket_inputs.get_mut(&layer.bucket_id).unwrap();
        scratch.dirty.entry(layer.bucket_id).or_insert((*inputs, false));
        inputs.remove(layer);
        if let Some(id) = layer.source() {
            scratch.sources.insert(id.to_owned());
        }
    }
    paint_transitions.remove_layers(&retired);
    let destination = style.prepare_order(changes);
    if let Some(fades) = raster_fades {
        fades.reorder(&destination, style.editor.as_ref().unwrap().layers().len());
    }
    style.permute(destination);
    if !retired_filters.is_empty() {
        scratch.filter_dirty.extend(
            style
                .layers
                .iter()
                .enumerate()
                .filter_map(|(i, l)| (l.filter_batch.is_some() && retired_filters.contains(&l.filter_id)).then_some(i)),
        );
    }
}

fn rebind_state_defaults(style: &mut style::Style, changes: &LayerChanges) -> (Option<Arc<Atmosphere>>, bool) {
    let old_atmosphere = style.atmosphere.clone();
    let mut update_projection = false;
    if !changes.changed_defaults().is_empty() {
        // The revision must include defaults hidden by a runtime override.
        // Do not read or replace the override while updating these programs.
        let defaults = style.editor.as_ref().unwrap().state_defaults();
        style.source_filters.defaults = defaults.clone();
        if let Some(projection) = style.projection.as_ref().and_then(|p| p.rebind_state_defaults(defaults)) {
            style.projection = Some(Arc::new(projection));
            update_projection = true;
        }
        if let Some(sky) = style.atmosphere.as_ref().and_then(|a| a.rebind_state_defaults(defaults)) {
            style.atmosphere = Some(Arc::new(sky));
        }
    }
    (old_atmosphere, update_projection)
}

fn collect_paint_transition_targets(
    style: &style::Style,
    edits: &[LayerEdit<'_>],
    changes: &LayerChanges,
    global_state: Option<&GlobalState>,
    paint_transitions: &mut PaintTransitions,
    old_atmosphere: Option<&Arc<Atmosphere>>,
) -> PaintTransitionTargets {
    let editor = style.editor.as_ref().unwrap();
    // The VM stores timing overrides on the edited layer. Only edits to
    // a paint value on a surviving layer can start a new transition.
    let mut paint_targets: Vec<(usize, Paint)> = Vec::new();
    for edit in edits {
        if let LayerEdit::Paint { id, property, .. } = edit
            && let Some(i) = editor.layer_index(id)
            && changes.previous_index(i).is_some()
            && let Some(key) = Paint::from_name(property)
            && is_transitionable(key)
            && !paint_targets.contains(&(i, key))
        {
            paint_targets.push((i, key));
        }
    }
    // A default hidden by a runtime override does not change what is drawn.
    let mut default_targets = Vec::new();
    if paint_transitions.clocked() {
        let hidden = |key: &str| global_state.and_then(|s| s.values().get(key)).is_some_and(|value| !value.is_null());
        let visible: Vec<&str> =
            changes.changed_defaults().iter().map(String::as_str).filter(|key| !hidden(key)).collect();
        let next = style.atmosphere.as_ref();
        paint_transitions.replace_atmosphere(old_atmosphere, next, style.transition, None, |a, _| {
            !transition::reads_state(a, &visible)
        });
        for &i in changes.edited().iter().filter(|&&i| !visible.is_empty() && changes.previous_index(i).is_some()) {
            default_targets.extend(transition::state_keys(&style.layers[i], &visible).map(|key| (i, key)));
        }
        for &target in &default_targets {
            if !paint_targets.contains(&target) {
                paint_targets.push(target);
            }
        }
    }
    let mut old_specs: HashMap<usize, crate::expression::style::Layer> = HashMap::default();
    for &(i, _) in &paint_targets {
        old_specs.entry(i).or_insert_with(|| style.layers[i].spec.clone());
    }
    PaintTransitionTargets { paint_targets, default_targets, old_specs }
}

fn sync_affected_layers(
    style: &mut style::Style,
    changes: &LayerChanges,
    membership: bool,
    moved: bool,
    roof_direction_only: bool,
    bucket_inputs: &mut HashMap<usize, BucketInputs>,
    scratch: &mut DeclarationScratch,
) {
    let editor = style.editor.as_ref().unwrap();
    let regroup = membership
        || !changes.filter_edited().is_empty()
        || !changes.layout_edited().is_empty()
        || !changes.zoom_edited().is_empty();
    // Only a surviving member with unchanged layout and filter can transfer a
    // cache ID. The VM resolves group membership by exact syntax.
    let mut buckets = Vec::new();
    if regroup {
        buckets.resize(style.layers.len(), usize::MAX);
        for (i, (layer, spec)) in style.layers.iter().zip(editor.layers()).enumerate() {
            if changes.previous_index(i).is_some()
                && changes.layout_edited().binary_search(&i).is_err()
                && changes.filter_edited().binary_search(&i).is_err()
            {
                buckets[spec.layout_group_index()] = layer.bucket_id;
            }
        }
        // Roof direction is applied after triangulation. The GPU uses the
        // footprint revision to guard the other layout inputs. Only transfer
        // an exclusive bucket if the new group does not already have one.
        // A split of a shared group must never give two groups the same ID.
        if roof_direction_only {
            for &i in changes.layout_edited() {
                let layer = &style.layers[i];
                let slot = &mut buckets[editor.layers()[i].layout_group_index()];
                if *layer.layer_type() == LayerType::FillExtrusion
                    && *slot == usize::MAX
                    && bucket_inputs[&layer.bucket_id].single_layer()
                {
                    *slot = layer.bucket_id;
                }
            }
        }
    }
    let affected = if regroup { changes.affected() } else { changes.edited() };
    for &i in affected {
        let layer = &mut style.layers[i];
        let spec = &editor.layers()[i];
        let old = layer.bucket_id;
        let new = if regroup {
            let slot = &mut buckets[spec.layout_group_index()];
            if *slot == usize::MAX {
                *slot = style.next_bucket;
                style.next_bucket += 1;
            }
            *slot
        } else {
            old
        };
        let inserted = changes.previous_index(i).is_none();
        let paint_only = changes.is_paint_only(i);
        let edited = changes.edited().binary_search(&i).is_ok();
        if !inserted && (edited || old != new) {
            let inputs = bucket_inputs.get_mut(&old).unwrap();
            let (_, force) = scratch.dirty.entry(old).or_insert((*inputs, false));
            // Extrusion paint changes the surface, not the footprint bucket.
            // Rounded corners on extrusions are a layout property.
            let same_footprints = roof_direction_only && old == new && *spec.layer_type() == LayerType::FillExtrusion;
            *force |= !(paint_only || same_footprints)
                || !matches!(
                    spec.layer_type(),
                    LayerType::Fill
                        | LayerType::FillExtrusion
                        | LayerType::Line
                        | LayerType::Circle
                        | LayerType::Symbol
                )
                || (*spec.layer_type() == LayerType::Fill
                    && (fill::rounding(layer).is_some() || fill::rounding(spec).is_some()));
            inputs.remove(layer);
        }
        if inserted || edited || old != new {
            let inputs = bucket_inputs.entry(new).or_default();
            let (_, force) = scratch.dirty.entry(new).or_insert((*inputs, false));
            *force |= !inserted && old != new;
            inputs.add(spec);
            if let Some(id) = spec.source() {
                scratch.sources.insert(id.to_owned());
            }
        }
        if edited {
            let promote_id = layer.promote_id.take();
            let text_field_get = layer.text_field_get.take();
            let filter_batch = if paint_only {
                layer.filter_batch.take()
            } else {
                scratch.filter_dirty.push(i);
                None
            };
            let filter_id = layer.filter_id;
            #[cfg(feature = "gpu-prototype")]
            let plans = crate::render::gpu::unedited_plans(layer, changes.changed_paint_properties(i));
            *layer = style::Layer::prepare(layer.index, spec.clone(), filter_batch, &style.source_filters);
            layer.filter_id = filter_id;
            layer.promote_id = promote_id;
            layer.text_field_get = text_field_get;
            #[cfg(feature = "gpu-prototype")]
            {
                layer.gpu_plans = plans;
            }
        } else {
            // Peers keep their compiled plans. Only the group indices changed.
            layer.spec = spec.clone();
        }
        layer.bucket_id = new;
    }
    if moved {
        // Peers can have new positional group indices even if no declaration changed.
        for (layer, spec) in style.layers.iter_mut().zip(editor.layers()) {
            if layer.layout_group_index() != spec.layout_group_index()
                || layer.layout_zoom_group_index() != spec.layout_zoom_group_index()
            {
                layer.spec = spec.clone();
            }
        }
    }
    if !scratch.filter_dirty.is_empty() {
        for (i, group) in editor.layers().filter_groups_for_layers(&scratch.filter_dirty) {
            // Unchanged batches may still use their original slot after a move.
            if let Some(g) = &group {
                style.layers[i].filter_id = style.layers[g.index()].index;
            }
            style.layers[i].filter_batch = group.map(Arc::new);
        }
    }
    for &i in changes.edited() {
        style.update_state_reader(i);
    }
}

fn record_paint_transitions(
    style: &style::Style,
    changes: &LayerChanges,
    targets: PaintTransitionTargets,
    paint_transitions: &mut PaintTransitions,
) {
    for (i, key) in targets.paint_targets {
        if let Some(old_spec) = targets.old_specs.get(&i)
            && (changes.paint_edited().binary_search(&i).is_ok() || targets.default_targets.contains(&(i, key)))
        {
            let change = PaintChange::new(style, &style.layers[i], old_spec, key);
            paint_transitions.record_change(change);
        }
    }
}

fn invalidate_edited_sources(
    style: &style::Style,
    changes: &LayerChanges,
    moved: bool,
    bucket_inputs: &mut HashMap<usize, BucketInputs>,
    mut scratch: DeclarationScratch,
    renderer_sources: &mut HashMap<String, Source>,
    queries_enabled: bool,
) -> bool {
    // The VM cannot report affected layers for a host-only condition.
    let mut reset_symbols = moved;
    if !changes.changed_defaults().is_empty() {
        for layer in &style.layers {
            if let Some(filter) = &layer.source_filter
                && changes.changed_defaults().iter().any(|k| filter.state_keys.contains(k))
                && let Some(id) = layer.source()
            {
                let group = layer.bucket_id;
                scratch.dirty.entry(group).or_insert((bucket_inputs[&group], false)).1 = true;
                scratch.sources.insert(id.to_owned());
                reset_symbols |= *layer.layer_type() == LayerType::Symbol;
            }
        }
    }
    // Membership counts may change while the required inputs stay identical.
    scratch.dirty.retain(|&group, (before, force)| {
        let after = &bucket_inputs[&group];
        if after.empty() {
            bucket_inputs.remove(&group);
            return true;
        }
        !before.empty() && (*force || !before.compatible(after))
    });
    for &i in changes.edited().iter().chain(changes.inserted()) {
        let layer = &style.layers[i];
        // Labels that wait for glyphs may lack the coordinates that new paint reads.
        if !changes.is_paint_only(i) || scratch.dirty.contains_key(&layer.bucket_id) {
            reset_symbols |= *layer.layer_type() == LayerType::Symbol;
        }
        if let Some(id) = layer.source()
            && let Some(source) = renderer_sources.get_mut(id)
        {
            reset_symbols |= source.include_layer_inputs(layer, queries_enabled);
        }
    }
    if scratch.dirty.is_empty() {
        scratch.sources.clear();
    }
    // All final requirements are known. Visit each source's bucket cache once.
    for id in scratch.sources {
        let Some(source) = renderer_sources.get_mut(&id) else { continue };
        source.retain_buckets(&mut |k| !scratch.dirty.contains_key(&k.layout_group()));
    }
    reset_symbols
}

impl Renderer {
    fn stage_source<'a>(
        &self,
        id: &'a str,
        source: J,
    ) -> Result<(LayerEdit<'a>, Source, Option<crate::PromoteId>), Error> {
        let height = crate::geojson::HeightMode::read(&source);
        let parsed = check_source(id, source)?;
        let edit = LayerEdit::add_source(id, &parsed).ok_or_else(|| invalid_source(id))?;
        let (def, promote) = crate::CompiledSource::from_source_height(
            parsed,
            self.style.identity_proj,
            self.style.script_check(),
            height,
        );
        Ok((edit, Source::from_compiled(def), promote))
    }

    fn stage_source_data(&self, id: &str, data: J) -> Result<Arc<crate::geojson::GeoJsonIndex>, Error> {
        let Some(crate::Data::GeoJson { inline: Some(config), .. }) = self.sources.get(id).map(|s| &s.data) else {
            return Err(Error::Style(format!("expected an existing inline GeoJSON source {id:?}")));
        };
        if !crate::geojson::valid_update(&data) {
            return Err(Error::Style(format!("invalid GeoJSON data for source {id:?}")));
        }
        Ok(Arc::new(config.build(data, self.style.script_check(), true)))
    }

    /// Whether a symbol layer, hidden or not, reads one of these sources.
    fn has_labels_from(&self, source: impl Fn(&str) -> bool) -> bool {
        self.style.symbols.iter().any(|&(i, _)| self.style.layers[i].source().is_some_and(&source))
    }

    // Validation and indexing have already succeeded. Membership edits and data
    // swaps for the same ID cannot coexist in this patch.
    fn publish_source_data(&mut self, updates: HashMap<&str, Arc<crate::geojson::GeoJsonIndex>>) {
        if updates.is_empty() {
            return;
        }
        let affects_symbols = self.has_labels_from(|id| updates.contains_key(id));
        // A replaced source has no row to compare. When it is small, like a marker declared as a
        // bare Feature without an ID, redraw where its features were and where they are now.
        let mut dirty = Vec::new();
        for (id, replacement) in updates {
            let src = self.sources.get_mut(id).unwrap();
            let crate::Data::GeoJson { index, .. } = &mut src.data else { unreachable!() };
            let bounds = index.all_bounds(MAX_REPLACED_FEATURES).zip(replacement.all_bounds(MAX_REPLACED_FEATURES));
            dirty.push(bounds.map(|(old, new)| (id, [old, new].concat())));
            *index = replacement;
            src.clear_tiles();
        }
        if affects_symbols {
            self.reset_symbol_layout();
            self.glyphs.clear_urls();
            return;
        }
        let dirty: Option<Vec<_>> = dirty.into_iter().collect();
        let Some(dirty) = dirty else {
            self.invalidate_frame();
            return;
        };
        self.after_interactive_edit(|r| dirty.iter().all(|(id, bounds)| r.record_geojson_dirty(id, bounds)));
    }

    /// Apply a batch atomically and in order. Each edited layer compiles once.
    /// Other renderers sharing a CompiledStyle are unaffected. Check needs()
    /// after the batch for any newly required attributes or glyphs.
    pub fn apply_layer_edits<'a>(&mut self, edits: impl IntoIterator<Item = LayerEdit<'a>>) -> Result<(), Error> {
        let edits: Vec<LayerEdit<'a>> = edits.into_iter().collect();
        if edits.iter().any(|edit| matches!(edit, LayerEdit::AddSource { .. } | LayerEdit::RemoveSource { .. })) {
            return Err(Error::Style("source changes require a renderer patch with a payload".into()));
        }
        self.apply_declarations(&edits)
    }

    fn apply_declarations(&mut self, edits: &[LayerEdit<'_>]) -> Result<(), Error> {
        if edits.is_empty() {
            return self.style.editor.as_ref().map(|_| ()).ok_or_else(not_editable);
        }
        self.forget_draw_zooms();
        self.settle_hits();
        // A failed or empty batch must leave the shared style attached.
        let mut detached = (Arc::strong_count(&self.style) > 1).then(|| (*self.style).clone());
        let style = detached.as_mut().unwrap_or_else(|| Arc::get_mut(&mut self.style).unwrap());
        // Reserve enough ID space for every possible insertion and new group
        // before publishing the VM revision. usize is 32-bit in Wasm.
        if style.next_layer.checked_add(edits.len()).is_none()
            || style.next_bucket.checked_add(style.layers.len()).and_then(|n| n.checked_add(edits.len())).is_none()
        {
            return Err(Error::Style("style identity space exhausted".into()));
        }
        let editor = style.editor.as_mut().ok_or_else(not_editable)?;
        let changes = editor.apply_edits(edits.iter().cloned()).map_err(Error::StyleDiagnostics)?;
        let membership = !changes.inserted().is_empty() || !changes.removed().is_empty();
        let moved = changes.order_changed();
        let mut scratch = DeclarationScratch {
            dirty: HashMap::default(),
            sources: HashSet::default(),
            filter_dirty: changes.inserted().to_vec(),
        };
        if moved {
            apply_order_changes(
                style,
                &changes,
                &mut self.bucket_inputs,
                &mut self.paint_transitions,
                &mut self.raster_fades,
                #[cfg(feature = "cpu-extrusion")]
                self.shadow_strips.get_mut(),
                &mut scratch,
            );
        }
        if changes.edited().is_empty()
            && !moved
            && changes.changed_defaults().is_empty()
            && changes.added_sources().is_empty()
            && changes.removed_sources().is_empty()
        {
            return Ok(());
        }
        #[cfg(feature = "gpu-prototype")]
        self.gpu.invalidate_extrusion_styles();
        let (old_atmosphere, update_projection) = rebind_state_defaults(style, &changes);
        let transitions = collect_paint_transition_targets(
            style,
            edits,
            &changes,
            self.global_state.as_ref(),
            &mut self.paint_transitions,
            old_atmosphere.as_ref(),
        );
        let roof_direction_only = edits
            .iter()
            .all(|edit| matches!(edit, LayerEdit::Layout { property: "fill-extrusion-roof-direction", .. }));
        sync_affected_layers(
            style,
            &changes,
            membership,
            moved,
            roof_direction_only,
            &mut self.bucket_inputs,
            &mut scratch,
        );
        for edit in edits {
            match edit {
                LayerEdit::Layout { id, property: "text-field", value } => {
                    if let Some(layer) = style.layers.iter_mut().find(|l| l.id() == *id) {
                        layer.text_field_get = style::extract_direct_text_field_get(value);
                    }
                }
                LayerEdit::AddLayer { layer: json, .. } => {
                    if let Some(id) = json.get("id").and_then(J::as_str)
                        && let Some(layer) = style.layers.iter_mut().find(|l| l.id() == id)
                    {
                        layer.text_field_get =
                            json.pointer("/layout/text-field").and_then(style::extract_direct_text_field_get);
                    }
                }
                _ => {}
            }
        }
        record_paint_transitions(style, &changes, transitions, &mut self.paint_transitions);
        let reset_symbols = invalidate_edited_sources(
            style,
            &changes,
            moved,
            &mut self.bucket_inputs,
            scratch,
            &mut self.sources,
            self.queries_enabled,
        );
        let recolored = !moved
            && changes.changed_defaults().is_empty()
            && changes.added_sources().is_empty()
            && changes.removed_sources().is_empty()
            && edits.iter().all(|edit| {
                matches!(edit, LayerEdit::Paint { property, .. }
                    if Paint::from_name(property).is_some_and(transition::recolors))
            });
        let recolored = recolored.then(|| changes.edited().to_vec());
        if reset_symbols {
            for (i, group) in &mut style.symbols {
                *group = style.layers[*i].layout_zoom_group_index();
            }
            self.reset_symbol_layout();
            if membership {
                self.glyphs.clear_urls();
            }
        } else if recolored.is_none() {
            self.invalidate_frame();
        }
        if let Some(style) = detached {
            self.style = Arc::new(style);
        }
        if let Some(layers) = recolored
            && !reset_symbols
        {
            self.after_interactive_edit(|r| r.record_recolor_dirty(&layers));
        }
        if update_projection {
            self.refresh_style_projection();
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
        let Some(Data::GeoJson { index, .. }) = self.sources.get(id).map(|s| &s.data) else {
            return Err(Error::Style(format!("Expected an inline GeoJSON source {id:?}")));
        };
        index.prepare_update(upsert, remove)
    }

    fn commit_geojson(&mut self, id: &str, update: super::geojson::Update) {
        // The hits would stay correct, but this releases the tiles, which are then patched without a copy.
        self.settle_hits();
        let source = self.sources.get_mut(id).unwrap();
        let (dirty, patched, all_dirty) = source.apply_geojson_update(update);
        if self.has_labels_from(|source| source == id) {
            self.glyphs.clear_requests();
        }
        self.after_interactive_edit(|r| {
            if all_dirty || patched.is_empty() {
                r.record_geojson_dirty(id, dirty.bounds())
            } else {
                r.record_patched_geojson_dirty(id, dirty.bounds(), Some(patched))
            }
        });
    }

    /// Parse and validate a JSON edit array or session patch without mutating renderer state.
    fn stage_patch_json<'a>(&self, root: &'a mut J) -> Result<StagedPatch<'a>, Error> {
        // Legacy edit arrays still serve direct callers. Sessions can also replay a
        // compacted patch against a newly constructed handle (revision zero).
        let (items, revision) = if root.is_object() {
            let base = root["baseRevision"].as_u64().ok_or_else(|| Error::Style("invalid base revision".into()))?;
            if base != self.style_revision {
                return Err(Error::Style("stale style revision".into()));
            }
            let next = root["revision"]
                .as_u64()
                .filter(|&r| r > base)
                .ok_or_else(|| Error::Style("invalid target revision".into()))?;
            (&mut root["edits"], Some(next))
        } else {
            (&mut *root, None)
        };
        let items = items.as_array_mut().ok_or_else(|| Error::Style("layer edits must be a JSON array".into()))?;
        let mut edits = Vec::with_capacity(items.len());
        let mut updates = HashMap::default();
        let mut feature_updates = HashMap::default();
        let mut sources: HashMap<&str, Option<Source>> = HashMap::default();
        let mut promotions = HashMap::default();
        let mut retired = HashSet::default();
        for (index, item) in items.iter_mut().enumerate() {
            let obj = item
                .as_object_mut()
                .ok_or_else(|| Error::Style(format!("layer edit[{index}] must be a JSON object")))?;
            // Move large feature collections out of the parsed request without cloning.
            let data = obj.shift_remove("data");
            let source = obj.shift_remove("source");
            let layer = obj.shift_remove("layer");
            let kind = obj
                .get("type")
                .and_then(J::as_str)
                .ok_or_else(|| Error::Style(format!("layer edit[{index}] missing string 'type'")))?;
            if revision.is_some() && matches!(kind, "set-state-default" | "remove-state-declaration") {
                let key = obj
                    .get("key")
                    .and_then(J::as_str)
                    .ok_or_else(|| Error::Style(format!("state edit[{index}] missing string 'key'")))?;
                edits.push(if kind == "set-state-default" {
                    let value =
                        obj.get("value").ok_or_else(|| Error::Style(format!("state edit[{index}] missing 'value'")))?;
                    LayerEdit::set_state_default(key, value.clone())
                } else {
                    LayerEdit::remove_state_declaration(key)
                });
                continue;
            }
            let id = obj
                .get("id")
                .and_then(J::as_str)
                .ok_or_else(|| Error::Style(format!("layer edit[{index}] missing string 'id'")))?;
            let edit = match kind {
                "update-geojson" => {
                    if sources.contains_key(id) || updates.contains_key(id) {
                        return Err(Error::Style("conflicting source edits".into()));
                    }
                    let list = |name: &str| match obj.get(name) {
                        None => Ok(&[][..]),
                        Some(J::Array(values)) => Ok(values.as_slice()),
                        _ => Err(Error::Style(format!("Expected an array for {name}"))),
                    };
                    let upsert = list("upsert")?;
                    if revision.is_some() && !upsert.iter().all(crate::geojson::valid_update) {
                        return Err(Error::Style(format!("invalid GeoJSON data for source {id:?}")));
                    }
                    let update = self.prepare_geojson(id, upsert, list("remove")?)?;
                    if feature_updates.insert(id, update).is_some() {
                        return Err(Error::Style(format!("More than one GeoJSON update for {id:?}")));
                    }
                    continue;
                }
                "add-source" if revision.is_some() => {
                    if updates.contains_key(id)
                        || feature_updates.contains_key(id)
                        || sources.get(id).map_or_else(|| self.sources.contains_key(id), Option::is_some)
                    {
                        return Err(Error::Style(format!("duplicate source {id:?}")));
                    }
                    let source = source.unwrap_or(J::Null);
                    let (edit, staged, promote) = self.stage_source(id, source)?;
                    if let Some(promote) = promote {
                        promotions.insert(id, promote);
                    }
                    sources.insert(id, Some(staged));
                    edit
                }
                "remove-source" if revision.is_some() => {
                    if updates.contains_key(id)
                        || feature_updates.contains_key(id)
                        || !sources.get(id).map_or_else(|| self.sources.contains_key(id), Option::is_some)
                    {
                        return Err(Error::Style(format!("expected an existing source {id:?}")));
                    }
                    sources.insert(id, None);
                    promotions.remove(id);
                    retired.insert(id);
                    LayerEdit::remove_source(id)
                }
                "update-source-data" if revision.is_some() => {
                    if sources.contains_key(id) || feature_updates.contains_key(id) || updates.contains_key(id) {
                        return Err(Error::Style("conflicting source edits".into()));
                    }
                    let replacement = self.stage_source_data(id, data.unwrap_or(J::Null))?;
                    updates.insert(id, replacement);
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
                "remove-layer" if revision.is_some() => LayerEdit::remove_layer(id),
                "move-layer" | "add-layer" if kind == "move-layer" || revision.is_some() => {
                    let before = match obj.get("before") {
                        None | Some(J::Null) => None,
                        Some(J::String(id)) => Some(id.as_str()),
                        Some(_) => return Err(Error::Style(format!("layer edit[{index}] invalid 'before'"))),
                    };
                    if kind == "add-layer" {
                        let layer = layer
                            .filter(|l| l["id"].as_str() == Some(id))
                            .ok_or_else(|| Error::Style(format!("layer edit[{index}] invalid layer ID")))?;
                        LayerEdit::add_layer(layer, before)
                    } else {
                        LayerEdit::MoveLayer { id, before }
                    }
                }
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
        Ok(StagedPatch { revision, edits, updates, feature_updates, sources, promotions, retired })
    }

    fn commit_staged_sources(
        &mut self,
        mut sources: HashMap<&str, Option<Source>>,
        promotions: HashMap<&str, crate::PromoteId>,
        retired: HashSet<&str>,
    ) {
        self.feature_state.remove_sources(retired.iter().copied());
        #[cfg(feature = "gpu-prototype")]
        if !retired.is_empty() {
            self.retain_batch_resources(|id| !retired.contains(id));
        }
        // The editor validated the final graph. Bind promoted IDs and decoder
        // inputs to the new generation, including layers added in this batch.
        let style = Arc::make_mut(&mut self.style);
        for id in &retired {
            if style.promote_ids.contains_key(*id) {
                Arc::make_mut(&mut style.promote_ids).remove(*id);
            }
        }
        for (id, promote) in promotions {
            Arc::make_mut(&mut style.promote_ids).insert(id.to_owned(), promote);
        }
        if sources.values().flatten().any(|s| s.kind == SourceKind::Vector) {
            for layer in &mut style.layers {
                if let (Some(id), Some(name)) = (layer.source(), layer.source_layer())
                    && let Some(Some(source)) = sources.get_mut(id)
                    && source.kind == SourceKind::Vector
                {
                    layer.promote_id = style.promote_ids.get(id).map(|p| crate::promoted_key(p, name));
                    source.include_layer_inputs(layer, self.queries_enabled);
                }
            }
        }
        for (id, next) in sources {
            if let Some(source) = next {
                self.sources.insert(id.to_owned(), source);
            } else {
                self.sources.remove(id);
                if self.export.as_deref() == Some(id) {
                    self.export = None;
                }
            }
        }
        self.reset_symbol_layout();
        self.glyphs.clear_urls();
    }

    /// Apply a JSON array of layer edits or a revisioned session patch atomically.
    ///
    /// Each entry is an object with `"type"` set to `"paint"`, `"layout"`, `"filter"`,
    /// `"zoom-range"`, or `"move-layer"` (optional string `before`).
    /// Both forms accept one `"update-geojson"` per source.
    /// Session patches also accept add-layer (layer and optional before), remove-layer,
    /// add-source (GeoJSON, tile or image sources) and remove-source.
    /// A session patch may also contain `"update-source-data"` with an existing
    /// inline GeoJSON source `id` and a replacement `data` object.
    /// `"set-state-default"` requires a `key` and a literal `value` (including
    /// null). Use `"remove-state-declaration"` with a `key` to remove it.
    pub fn apply_layer_edits_json(&mut self, json: &str) -> Result<(), Error> {
        let mut root: J =
            serde_json::from_str(json).map_err(|e| Error::Style(format!("invalid layer edits JSON: {e}")))?;
        let StagedPatch { revision, edits, updates, feature_updates, sources, promotions, retired } =
            self.stage_patch_json(&mut root)?;
        // Preserve the initialization check for an empty array. A data-only
        // patch needs no editor, no VM validation and no shared style detach.
        if !edits.is_empty() || (updates.is_empty() && feature_updates.is_empty()) {
            self.apply_declarations(&edits)?;
        }
        // All checks are complete. Dispose the old generation even on a same-ID replacement.
        if !sources.is_empty() {
            self.commit_staged_sources(sources, promotions, retired);
        }
        for (id, update) in feature_updates {
            self.commit_geojson(id, update);
        }
        self.publish_source_data(updates);
        if let Some(revision) = revision {
            self.style_revision = revision;
        }
        Ok(())
    }
}

#[cfg(test)]
mod fill_patch_tests;
#[cfg(test)]
mod source_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, View};
    use serde_json::json;
    use std::rc::Rc;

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
        let unchanged =
            r.sources["s"].vector_layers().unwrap().borrow()[&(id(6), id(6), crate::PointBuffer::Geometry)].clone();
        let mesh =
            r.sources["s"].buckets().unwrap().borrow().iter().find(|((_, t, _), _)| *t == id(6)).unwrap().1.clone();
        r.set_feature_states_json(Some(r#"[{"source":"s","id":1,"state":{"visible":true}}]"#)).unwrap();
        let rev = r.feature_state.revision();
        let replacement = point(1, -22.5, "blue");
        r.update_geojson("s", std::slice::from_ref(&replacement), &[]).unwrap();
        doc["sources"]["s"]["data"]["features"][0] = replacement;
        assert_eq!(rev, r.feature_state.revision());
        assert!(r.feature_state.states().contains_key("s"));
        assert!(Arc::ptr_eq(&r.style, &compiled.style));
        let src = &r.sources["s"];
        for x in [1, 3] {
            assert!(!src.vector_layers().unwrap().borrow().contains_key(&(id(x), id(x), crate::PointBuffer::Geometry)));
        }
        assert!(
            unchanged
                .shares_storage(&src.vector_layers().unwrap().borrow()[&(id(6), id(6), crate::PointBuffer::Geometry)])
        );
        assert!(src.buckets().unwrap().borrow().values().any(|v| Rc::ptr_eq(&mesh, v)));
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
            let Data::GeoJson { index, .. } = &r.sources["s"].data else { panic!() };
            let ids: Vec<_> =
                index.tile(0, 0, 0).features.iter().map(|f| f.id.as_ref().unwrap().wire_id().unwrap()).collect();
            assert_eq!(ids, if remove.is_empty() { [1, 2, 3] } else { [1, 3, 2] });
            assert_eq!(actual[inside..inside + 4], if remove.is_empty() { [0, 255, 0, 255] } else { [0, 0, 255, 255] });
        }
    }

    #[test]
    fn revisioned_feature_patches_are_atomic_and_cannot_mix_data_generations() {
        let mut doc = patch_style(vec![point(1, 0., "red"), point(2, 25., "blue")]);
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        let patch = |edits: J| json!({"baseRevision":0,"revision":1,"edits":edits}).to_string();
        let update = json!({"type":"update-geojson","id":"s","remove":["2"],"upsert":[point(1,30.,"blue")]});
        for conflict in [
            update.clone(),
            json!({"type":"update-source-data","id":"s","data":doc["sources"]["s"]["data"]}),
            json!({"type":"remove-source","id":"s"}),
            json!({"type":"paint","id":"points","property":"circle-radius","value":-1}),
        ] {
            for edits in [json!([update, conflict]), json!([conflict, update])] {
                assert!(r.apply_layer_edits_json(&patch(edits)).is_err());
                assert_eq!(r.style_revision, 0);
                assert!(r.render().unwrap() == original);
            }
        }
        let malformed = json!({"type":"Feature","id":1,"geometry":{"type":"LineString","coordinates":[[0]]}});
        assert!(
            r.apply_layer_edits_json(&patch(json!([{"type":"update-geojson","id":"s","upsert":[malformed]}]))).is_err()
        );
        let valid = patch(json!([update, {"type":"paint","id":"points","property":"circle-radius","value":5}]));
        r.apply_layer_edits_json(&valid).unwrap();
        assert!(r.apply_layer_edits_json(&valid).is_err());
        doc["sources"]["s"]["data"]["features"] = update["upsert"].clone();
        doc["layers"][1]["paint"]["circle-radius"] = json!(5);
        assert_eq!(r.style_revision, 1);
        assert!(r.render().unwrap() == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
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
    fn fixed_styles_draw_alike_and_reject_only_layer_edits() {
        let doc = example();
        let view = View { tiled: false, ..View::tile(0, 0, 0, 128) };
        let expected = Renderer::new(&doc.to_string(), view).unwrap().render().unwrap();
        let mut r = Renderer::new_fixed(&doc.to_string(), view).unwrap();
        assert!(r.render().unwrap() == expected);
        for edits in ["[]", r#"[{"type":"paint","id":"a","property":"fill-color","value":"green"}]"#] {
            assert!(r.apply_layer_edits_json(edits).unwrap_err().to_string().contains("cannot be edited"), "{edits}");
        }
        assert!(r.render().unwrap() == expected);
        r.set_style(&doc.to_string()).unwrap();
        r.set_paint_property("b", "fill-color", "green").unwrap();
        assert!(r.render().unwrap() != expected);
    }

    #[test]
    fn state_defaults_follow_filter_visibility_and_runtime_overrides() {
        let mut doc = example();
        doc["layers"] = json!([{"id":"a","type":"fill","source":"s",
            "filter":["global-state","keep"],
            "layout":{"visibility":["global-state","show"]},
            "paint":{"fill-color":["global-state","ink"]}}]);
        doc["state"] = json!({"keep":{"default":true},"show":{"default":"visible"},"ink":{"default":"red"}});
        let view = View { tiled: false, ..View::tile(0, 0, 0, 128) };
        let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
        let mut r = Renderer::from_style(&compiled, view);
        let red = r.render().unwrap();
        let bucket = |r: &Renderer| {
            r.sources["s"]
                .buckets()
                .unwrap()
                .borrow()
                .values()
                .next()
                .unwrap()
                .borrow()
                .values()
                .next()
                .unwrap()
                .clone()
        };
        let mesh = bucket(&r);
        r.set_global_state_json(Some(r#"{"ink":"lime"}"#)).unwrap();
        let lime = r.render().unwrap();
        assert!(lime != red);
        r.apply_layer_edits([LayerEdit::set_state_default("ink", "blue")]).unwrap();
        assert!(r.render().unwrap() == lime);
        r.set_global_state(None);
        doc["state"]["ink"]["default"] = json!("blue");
        let blue = r.render().unwrap();
        assert!(blue != red && blue == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        assert!(Rc::ptr_eq(&mesh, &bucket(&r)));
        assert!(Renderer::from_style(&compiled, view).render().unwrap() == red);
        for (key, value) in
            [("keep", json!(false)), ("keep", json!(true)), ("show", json!("none")), ("show", json!("visible"))]
        {
            doc["state"][key]["default"] = value.clone();
            r.apply_layer_edits([LayerEdit::set_state_default(key, value)]).unwrap();
            assert!(r.render().unwrap() == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        }
    }

    #[test]
    fn defaults_are_atomic_with_inline_data_and_other_edits() {
        let mut doc = example();
        doc["state"] = json!({"ink":{"default":"blue"}});
        doc["layers"][1]["paint"]["fill-color"] = json!(["global-state", "ink"]);
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let blue = r.render().unwrap();
        let patch = |last: J| {
            json!({"baseRevision":0,"revision":1,"edits":[
                {"type":"set-state-default","key":"ink","value":"red"},
                {"type":"update-source-data","id":"s","data":{"type":"FeatureCollection","features":[]}},
                last
            ]})
            .to_string()
        };
        for bad in [
            json!({"type":"set-state-default","key":"k"}),
            json!({"type":"move-layer","id":"missing"}),
            json!({"type":"filter","id":"a","filter":["=="]}),
        ] {
            assert!(r.apply_layer_edits_json(&patch(bad)).is_err());
            assert_eq!(r.style_revision, 0);
            assert!(r.render().unwrap() == blue);
        }
        r.apply_layer_edits_json(&patch(json!({"type":"set-state-default","key":"k","value":null}))).unwrap();
        let state = r.style.editor.as_ref().unwrap().state_defaults().values();
        assert!(state.get("k").unwrap().is_null());
        assert_eq!(state.get("ink").unwrap().as_str(), Some("red"));
        assert!(r.render().unwrap() != blue);
    }

    #[test]
    fn moves_retain_buckets_across_leader_changes_and_match_fresh_pixels() {
        let mut doc = example();
        doc["layers"][1] = json!({"id":"b","source":"s","type":"fill","paint":{"fill-color":"blue"}});
        let view = View { tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let original = r.render().unwrap();
        let meshes = |r: &Renderer| {
            let mut out = Vec::new();
            for tile in r.sources["s"].buckets().unwrap().borrow().values() {
                for bucket in tile.borrow().values() {
                    out.push(bucket.clone());
                }
            }
            out
        };
        let warm = meshes(&r);
        assert!(warm.len() >= 2);
        r.apply_layer_edits([LayerEdit::move_layer("a", None)]).unwrap();
        doc["layers"].as_array_mut().unwrap().rotate_left(1);
        let after = r.render().unwrap();
        assert!(original != after);
        assert!(after == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        let current = meshes(&r);
        assert_eq!(warm.len(), current.len());
        assert!(warm.iter().all(|old| current.iter().any(|new| Rc::ptr_eq(old, new))));
        // Split and merge the relocated group, then paint its current leader.
        for filter in [Some(false), None] {
            r.set_filter("a", json!(filter)).unwrap();
            if let Some(value) = filter {
                doc["layers"][2]["filter"] = json!(value);
            } else {
                doc["layers"][2].as_object_mut().unwrap().shift_remove("filter");
            }
            assert!(r.render().unwrap() == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        }
        r.apply_layer_edits([LayerEdit::paint("b", Paint::FillColor, "green"), LayerEdit::move_layer("b", None)])
            .unwrap();
        doc["layers"][0]["paint"]["fill-color"] = json!("green");
        doc["layers"].as_array_mut().unwrap().rotate_left(1);
        let b = &r.style.layers[2];
        assert_eq!(b.id(), "b");
        assert_eq!(b.index, 1);
        assert!(r.paint_transitions.has_layer(b.index));
        let (start, _) = r.render_frame_ms(0, Some(0.0), 0.0).unwrap();
        let (middle, _) = r.render_frame_ms(0, Some(150.0), 0.0).unwrap();
        assert!(start != middle);
        r.apply_layer_edits([LayerEdit::move_layer("b", Some("border"))]).unwrap();
        assert!(r.paint_transitions.has_layer(r.style.layers[0].index));
        assert!(!r.paint_transitions.has_layer(r.style.layers[2].index));
        r.apply_layer_edits([LayerEdit::move_layer("b", None)]).unwrap();
        let (same_time, _) = r.render_frame_ms(0, Some(150.0), 0.0).unwrap();
        assert!(middle == same_time);
        let (end, _) = r.render_frame_ms(0, Some(500.0), 0.0).unwrap();
        assert!(end == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
    }

    #[test]
    fn invalid_or_stale_move_patches_cannot_publish_partial_edits() {
        let mut r = Renderer::new(&example().to_string(), View::tile(0, 0, 0, 128)).unwrap();
        let before = r.render().unwrap();
        let patch = |base, anchor: J| {
            json!({"baseRevision":base,"revision":base+1,"edits":[
                {"type":"paint","id":"a","property":"fill-color","value":"green"},
                {"type":"move-layer","id":"a","before":anchor}
            ]})
            .to_string()
        };
        for bad in [patch(1, J::Null), patch(0, json!(23)), patch(0, json!("missing"))] {
            assert!(r.apply_layer_edits_json(&bad).is_err());
            assert_eq!(r.style_revision, 0);
            assert!(before == r.render().unwrap());
        }
        let good = patch(0, J::Null);
        r.apply_layer_edits_json(&good).unwrap();
        assert_eq!(r.style_revision, 1);
        assert_eq!(r.style.layers[2].id(), "a");
        assert!(r.apply_layer_edits_json(&good).is_err());
        r.set_style(&example().to_string()).unwrap();
        assert_eq!(r.style_revision, 0);
    }

    /// Edits of single features against a new renderer, for layouts whose labels depend on each
    /// other in different ways.
    fn replace_labels(seed: u64, layout: J, selected: usize, replaces: bool) {
        use crate::symbol::layout::SymbolBucket;
        let point = |x: f64, y: f64| json!({"type":"Point","coordinates":[x, y]});
        let feature = |id: usize, name: &str, icon: &str, key: usize, geometry: J| json!({"type":"Feature","id":id,"properties":{"n":name,"i":icon,"k":key},"geometry":geometry});
        let place = |i: usize| [-170. + (i % 25) as f64 * 14., -70. + (i / 25) as f64 * 5.];
        let glyphs = crate::camera::synthetic_glyph_range(&['A', 'B', '\u{628}', '\u{4e00}'], 10, 10, 10, 11);
        let supply = |r: &mut Renderer| {
            loop {
                let needs = r.needs();
                if needs.is_empty() {
                    break;
                }
                needs.iter().for_each(|need| r.provide(&need.url, Some(&glyphs)));
            }
        };
        let start = |doc: &J, view: View| {
            let mut r = Renderer::new(&doc.to_string(), view).unwrap();
            r.add_image_rgba("dot", &[200; 8 * 8 * 4], [8, 8], r#"{"sdf":false}"#).unwrap();
            r.add_image_rgba("mark", &[255; 8 * 8 * 4], [8, 8], r#"{"sdf":true}"#).unwrap();
            r.add_image_rgba("fine", &[90; 8 * 8 * 4], [8, 8], r#"{"sdf":false,"pixelRatio":2}"#).unwrap();
            supply(&mut r);
            r
        };
        let summary = |r: &Renderer| {
            let cache = r.sources["s"].buckets().unwrap().borrow();
            let mut out = Vec::new();
            for (tile, buckets) in cache.iter() {
                for bucket in buckets.borrow().values().filter_map(|b| b.downcast_ref::<SymbolBucket>()) {
                    let flags = [bucket.has_cursive_text, bucket.icons_in_text, bucket.icons_need_linear];
                    // Features without labels can stay.
                    let mut shown: Vec<usize> = bucket.instances.iter().map(|i| i.feature).collect();
                    shown.dedup();
                    let demands: Vec<u8> = shown.iter().map(|&f| bucket.demands[f]).collect();
                    let rank = |feature: usize| shown.binary_search(&feature).unwrap();
                    assert!([&bucket.text, &bucket.icon].iter().all(|list| list.is_sorted_by_key(|s| s.feature)));
                    let instances: Vec<_> =
                        bucket.instances.iter().map(|i| (i.anchor, rank(i.feature), i.text, i.icon)).collect();
                    out.push(format!(
                        "{tile:?} {flags:?} {} {demands:?} {:?} {instances:?}",
                        bucket.sdf_icons, bucket.sort_key_ranges
                    ));
                }
            }
            out.sort();
            out
        };
        let mut state = seed;
        let mut random = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as usize % n
        };
        for tiled in [false, true] {
            let mut layout = layout.clone();
            layout["text-font"] = json!(["Test Font"]);
            let mut features: Vec<J> = (0..700)
                .map(|i| {
                    feature(
                        i,
                        ["A", "AB", "B"][i % 3],
                        ["dot", "dot", "mark"][i % 3],
                        i % 4,
                        point(place(i)[0], place(i)[1]),
                    )
                })
                .collect();
            let document = |features: &[J]| {
                json!({"version":8,"glyphs":"/{fontstack}/{range}","transition":{"duration":0},
                        "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":features}}},
                        "layers":[{"id":"l","type":"symbol","source":"s","filter":["all",["!=",["get","k"],9],["<",["id"],selected]],"layout":layout,
                            "paint":{"text-halo-width":1,"text-halo-color":"#fff"}}]})
            };
            let view = View { tiled, ..View::tile(0, 0, 0, 256) };
            let mut r = start(&document(&features), view);
            r.render().unwrap();
            let mut patched = 0;
            for step in 0..20 {
                for _ in 0..1 + random(2) {
                    let id = random(selected);
                    let at = [place(id), place(random(700))][usize::from(random(4) == 0)];
                    let x = at[0] + random(3) as f64;
                    let geometry = match random(12) {
                        0 => json!({"type":"Polygon","coordinates":[[[x,0],[x+9.,0],[x+9.,9],[x,9],[x,0]]]}),
                        1 => json!({"type":"MultiPoint","coordinates":[[x, 0], [x, 20]]}),
                        _ => point(x, at[1]),
                    };
                    let names = ["A", "AB", "BA", "AAB", "BBBB", "", "\u{628}\u{628}", "\u{4e00}\u{4e00}"];
                    let icon =
                        *["mark", "fine", "", "missing"].get(random(24)).unwrap_or(&["dot", "dot", "mark"][id % 3]);
                    let key = *[9, 0, 1, 2, 3].get(random(40)).unwrap_or(&(id % 4));
                    let new = feature(id, names[random(8)], icon, key, geometry);
                    let at = features.iter().position(|f| f["id"] == id).unwrap();
                    // One that is put back comes last.
                    let gone = if random(5) == 0 { vec![json!(id)] } else { Vec::new() };
                    r.update_geojson("s", std::slice::from_ref(&new), &gone).unwrap();
                    if gone.is_empty() {
                        features[at] = new;
                    } else {
                        features.remove(at);
                        features.push(new);
                    }
                }
                supply(&mut r);
                crate::cache_profile::WORK.take();
                let shown = r.render().unwrap();
                patched += crate::cache_profile::WORK.take().patches;
                let mut fresh = start(&document(&features), view);
                assert!(shown == fresh.render().unwrap(), "{layout} {tiled} {step}");
                assert_eq!(summary(&r), summary(&fresh), "{layout} {tiled} {step}");
            }
            assert!(if replaces { patched > 3 } else { patched == 0 }, "{layout} {tiled}: {patched}");
        }
    }

    macro_rules! edited_labels {
        ($($name:ident: $layout:tt, $selected:expr, $replaces:expr;)*) => { mod edited_labels { use super::*; $(
            #[test]
            fn $name() { replace_labels(stringify!($name).bytes().fold(9_u64, |h, b| h.wrapping_mul(31).wrapping_add(b.into())), json!($layout), $selected, $replaces); }
        )* } };
    }
    edited_labels! {
        few_labels: {"text-field":["get","n"],"icon-image":["get","i"]}, 30, true;
        text: {"text-field":["get","n"]}, 700, true;
        text_and_icons: {"text-field":["get","n"],"icon-image":["get","i"],"text-offset":[0,1]}, 700, true;
        sorted_labels: {"text-field":["get","n"],"icon-image":["get","i"],"symbol-sort-key":["get","k"]}, 700, true;
        overlapping_labels: {"text-field":["get","n"],"text-allow-overlap":true,"icon-image":["get","i"],"icon-allow-overlap":true}, 700, true;
        variable_anchors: {"text-field":["get","n"],"text-variable-anchor":["top","left"],"text-justify":"auto","text-radial-offset":1}, 700, true;
        images_in_text: {"text-field":["format",["get","n"],{"text-color":"#f00"},["image",["get","i"]],{}]}, 700, true;
        vertical_text: {"text-field":["get","n"],"text-writing-mode":["vertical","horizontal"]}, 700, true;
        turned_text: {"text-field":["get","n"],"text-rotate":["*",["get","k"],30],"text-size":["+",8,["get","k"]]}, 700, true;
        fitted_icons: {"text-field":["get","n"],"icon-image":"dot","icon-text-fit":"both"}, 700, true;
        icons: {"icon-image":["get","i"]}, 700, true;
        line_centers: {"text-field":["get","n"],"symbol-placement":"line-center"}, 700, false;
    }

    #[test]
    fn paint_edits_keep_the_layout_of_labels() {
        let doc = json!({"version":8,"glyphs":"/{fontstack}/{range}","transition":{"duration":0},
            "state":{"ink":{"default":"#070"}},
            "sources":{"s":{"type":"geojson","data":{"type":"FeatureCollection","features":[
                {"type":"Feature","id":1,"properties":{"n":"A","k":0},"geometry":{"type":"Point","coordinates":[-60,40]}},
                {"type":"Feature","id":2,"properties":{"n":"AA","k":1},"geometry":{"type":"Point","coordinates":[60,-40]}}]}}},
            "layers":[
                {"id":"a","type":"symbol","source":"s","layout":{"text-field":["get","n"],"text-font":["Test Font"],
                    "icon-image":"dot","text-offset":[0,1]},"paint":{"text-color":"#123"}},
                {"id":"b","type":"symbol","source":"s","layout":{"text-field":["get","n"],"text-font":["Test Font"],
                    "icon-image":"dot","text-offset":[0,1]},"paint":{"text-color":"#800","text-translate":[5,5]}}]});
        let glyphs = crate::camera::synthetic_glyph_range(&['A'], 16, 16, 16, 18);
        let supply = |r: &mut Renderer| {
            r.add_image_rgba("dot", &[255; 8 * 8 * 4], [8, 8], r#"{"sdf":true}"#).unwrap();
            for need in r.needs() {
                r.provide(&need.url, Some(&glyphs));
            }
        };
        let states = r#"[{"source":"s","id":2,"state":{"on":true}}]"#;
        let fresh = |doc: &J| {
            let mut r = Renderer::new(&doc.to_string(), View::tile(0, 0, 0, 256)).unwrap();
            r.set_feature_states_json(Some(states)).unwrap();
            supply(&mut r);
            r.render().unwrap()
        };
        let labels = |r: &Renderer| -> Vec<Rc<dyn std::any::Any>> {
            let cache = r.sources["s"].buckets().unwrap().borrow();
            cache.values().flat_map(|b| b.borrow().values().cloned().collect::<Vec<_>>()).collect()
        };
        let same = |a: &[Rc<dyn std::any::Any>], b: &[Rc<dyn std::any::Any>]| {
            a.len() == b.len() && a.iter().all(|a| b.iter().any(|b| Rc::ptr_eq(a, b)))
        };
        let area = json!({"type":"Polygon","coordinates":[[[-90,0],[0,0],[0,80],[-90,80],[-90,0]]]});
        let inside = json!(["case", ["within", area], "#f00", "#00f"]);
        let on = json!(["case", ["boolean", ["feature-state", "on"], false], 3, 0]);
        let edits = [
            ("a", "text-color", json!("#f0f"), true),
            ("b", "text-color", json!(["match", ["get", "k"], 0, "#ff0", "#0ff"]), true),
            ("a", "text-halo-color", json!(["global-state", "ink"]), true),
            ("a", "text-halo-width", on, true),
            ("b", "icon-opacity", json!(["interpolate", ["linear"], ["get", "k"], 0, 0.3, 1, 1]), true),
            ("b", "text-translate", json!([-7, 3]), true),
            // Only this needs the coordinates, and only as long as a peer does.
            ("b", "icon-color", inside.clone(), false),
            ("a", "text-color", inside, true),
            ("b", "icon-color", J::Null, true),
            ("a", "text-color", J::Null, false),
            ("a", "text-opacity", json!(0), true),
        ];
        // With a frame between the edits, and with all edits before the first frame.
        for warm in [true, false] {
            let mut now = doc.clone();
            let mut r = Renderer::new(&doc.to_string(), View::tile(0, 0, 0, 256)).unwrap();
            r.set_feature_states_json(Some(states)).unwrap();
            supply(&mut r);
            let mut last = if warm { r.render().unwrap() } else { Vec::new() };
            for (id, name, value, kept) in &edits {
                let before = labels(&r);
                r.apply_layer_edits_json(&json!([{"type":"paint","id":id,"property":name,"value":value}]).to_string())
                    .unwrap();
                now["layers"][usize::from(*id == "b")]["paint"][name] = value.clone();
                if warm || *name == "icon-color" {
                    let shown = r.render().unwrap();
                    assert!(shown == fresh(&now), "{id} {name}");
                    // The halo has no width yet.
                    assert!(!warm || shown != last || *name == "text-halo-color", "{id} {name} shows");
                    last = shown;
                }
                if warm {
                    assert_eq!(same(&before, &labels(&r)), *kept, "{id} {name}");
                }
            }
            assert!(r.render().unwrap() == fresh(&now));
        }
    }

    #[test]
    fn edits_split_and_merge_layouts_without_discarding_other_buckets() {
        let view = View::tile(0, 0, 0, 128);
        let mut r = Renderer::new(&example().to_string(), view).unwrap();
        let first = r.render().unwrap();
        let group = |r: &Renderer, i: usize| r.style.layers[i].layout_group_index();
        assert_eq!(group(&r, 0), group(&r, 1));
        let line = |r: &Renderer| {
            let cache = r.sources["s"].buckets().unwrap().borrow();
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
            r.sources["s"]
                .buckets()
                .unwrap()
                .borrow()
                .values()
                .find_map(|tile| tile.borrow().values().next().cloned())
                .unwrap()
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
        assert!(Arc::ptr_eq(&fills, &batch(&r, 1)));
        assert!(!Arc::ptr_eq(&lines, &batch(&r, 2)));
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
            let cache = r.sources["s"].buckets().unwrap().borrow();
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
    fn paint_edits_keep_the_geometry_of_data_driven_layers() {
        let mut doc = example();
        let square = |x: i32, tone: &str, size: i32| {
            json!({"type":"Feature","properties":{"tone":tone,"size":size},"geometry":{"type":"Polygon",
                "coordinates":[[[x,-25],[x + 40,-25],[x + 40,25],[x,25],[x,-25]]]}})
        };
        doc["sources"]["s"]["data"] =
            json!({"type":"FeatureCollection","features":[square(-50, "red", 2), square(10, "lime", 6)]});
        doc["layers"] = json!([
            {"id":"a","type":"fill","source":"s","paint":{"fill-color":["get","tone"]}},
            {"id":"border","type":"line","source":"s","paint":{"line-width":["get","size"]}}
        ]);
        let view = View { tiled: false, ..View::tile(0, 0, 0, 128) };
        let mut r = Renderer::new(&doc.to_string(), view).unwrap();
        let mut last = r.render().unwrap();
        let buckets = |r: &Renderer| -> Vec<_> {
            let cache = r.sources["s"].buckets().unwrap().borrow();
            cache.values().flat_map(|b| b.borrow().values().cloned().collect::<Vec<_>>()).collect()
        };
        let kept = buckets(&r);
        assert_eq!(kept.len(), 2);
        // The edited paint can read other properties, and be the same for all features in part.
        for (i, layer, property, value) in [
            (0, "a", "fill-opacity", json!(0.5)),
            (0, "a", "fill-color", json!(["match", ["get", "size"], 2, "blue", "yellow"])),
            (0, "a", "fill-opacity", json!(["/", ["get", "size"], 8])),
            (0, "a", "fill-color", json!("teal")),
            (1, "border", "line-color", json!(["get", "tone"])),
            (1, "border", "line-width", json!(["*", 3, ["get", "size"]])),
            (1, "border", "line-offset", json!(["get", "size"])),
            (1, "border", "line-dasharray", json!([1, 2])),
        ] {
            r.set_paint_property(layer, property, value.clone()).unwrap();
            doc["layers"][i]["paint"][property] = value;
            let pixels = r.render().unwrap();
            assert!(pixels != last, "{property}");
            assert!(pixels == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap(), "{property}");
            let now = buckets(&r);
            assert!(now.len() == 2 && now.iter().all(|b| kept.iter().any(|k| Rc::ptr_eq(b, k))), "{property}");
            last = pixels;
        }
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
        assert!(Arc::ptr_eq(&r.style, &compiled.style));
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
    fn detaching_a_style_keeps_only_unchanged_property_plans() {
        let mut doc = example();
        doc["sources"]["s"]["data"]["properties"] = json!({"tone":"blue","other":"green"});
        for i in 0..2 {
            doc["layers"][i]["paint"]["fill-color"] = json!(["get", "tone"]);
        }
        let view = View::tile(0, 0, 0, 128);
        let compiled = CompiledStyle::compile(&doc.to_string()).unwrap();
        let mut r = Renderer::from_style(&compiled, view);
        let original = r.render().unwrap();
        let unchanged = compiled.style.layers[0].fill_plan.get().unwrap();
        let edited = compiled.style.layers[1].fill_plan.get().unwrap();

        let color = json!(["get", "other"]);
        r.set_paint_property("b", "fill-color", color.clone()).unwrap();
        assert!(Arc::ptr_eq(unchanged, r.style.layers[0].fill_plan.get().unwrap()));
        assert!(r.style.layers[1].fill_plan.get().is_none());
        let updated = r.render().unwrap();
        assert!(!Arc::ptr_eq(edited, r.style.layers[1].fill_plan.get().unwrap()));
        doc["layers"][1]["paint"]["fill-color"] = color;
        assert!(updated != original);
        assert!(updated == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap());
        assert!(original == Renderer::from_style(&compiled, view).render().unwrap());
    }

    #[test]
    fn first_successful_edit_detaches_only_its_renderer() {
        let view = View::tile(0, 0, 0, 64);
        let compiled = CompiledStyle::compile(&example().to_string()).unwrap();
        let mut a = Renderer::from_style(&compiled, view);
        let mut b = Renderer::from_style(&compiled, view);
        let original = b.render().unwrap();
        assert!(a.set_filter("b", json!(["=="])).is_err());
        assert!(Arc::ptr_eq(&a.style, &compiled.style));
        a.set_filter("b", json!(false)).unwrap();
        assert!(!Arc::ptr_eq(&a.style, &compiled.style));
        assert!(Arc::ptr_eq(&b.style, &compiled.style));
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
