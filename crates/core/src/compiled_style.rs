//! Style JSON validation and compilation into reusable [`CompiledStyle`] snapshots.

mod inline;

use std::sync::Arc;

use serde_json::Value as J;

use crate::expression::analysis::PropertyKeys;
use crate::expression::source::{PromoteId, Source as VmSource};
use crate::hash::HashMap;
use crate::source::{CompiledSource, LayerRequirements, SourceKind, promoted_key};
#[cfg(feature = "font-faces")]
use crate::symbol::opentype::LocalGlyphs;
use crate::{Error, edits, expression, query, source_filters, style, symbol};

/// A parsed style and its inline GeoJSON indexes, safely shareable across renderers
/// and threads. Each renderer owns its resource requests, tiles and buckets.
pub struct CompiledStyle {
    pub(crate) style: Arc<style::Style>,
    pub(crate) sources: HashMap<String, CompiledSource>,
}

/// Passed as a pointer so that every caller shares one copy of [`CompiledStyle::compile_using`].
pub(crate) type Parse = fn(J, serde_json::Map<String, J>) -> Result<style::Style, Error>;

impl CompiledStyle {
    /// Check a session overlay in its own namespace before mixing it with the
    /// base. The session suspends layers waiting for a local source. All other
    /// errors, including invalid expressions on suspended layers, reject it.
    pub fn validate_overlay(style_json: &str) -> Result<(), Error> {
        Self::check(style_json, |code| code != expression::style::DiagnosticCode::UnknownSource)
    }

    /// Reject every declaration that [`compile`](Self::compile) would skip or replace with a default,
    /// source types outside the style specification, and unknown fields in `transition` and in GeoJSON, image and
    /// video sources. Unknown fields at the root and in tiled sources, and other warnings, do not reject the style.
    pub fn validate(style_json: &str) -> Result<(), Error> {
        Self::check(style_json, |_| true)
    }

    fn check(style_json: &str, rejects: impl Fn(expression::style::DiagnosticCode) -> bool) -> Result<(), Error> {
        let (mut document, collections) = inline::parse(style_json)?;
        Self::check_document(&document, rejects)?;
        // Hold sources to the rules for adding one by an edit.
        if let Some(J::Object(sources)) = document.get_mut("sources").map(J::take) {
            for (id, source) in sources {
                edits::check_source(&id, source)?;
            }
        }
        collections.finish(None, &symbol::is_supported_script, true)
    }

    fn check_document(document: &J, rejects: impl Fn(expression::style::DiagnosticCode) -> bool) -> Result<(), Error> {
        use expression::style::{Severity, validate};
        let errors: Vec<_> =
            validate(document).into_iter().filter(|d| d.severity == Severity::Error && rejects(d.code)).collect();
        if !errors.is_empty() {
            return Err(Error::StyleDiagnostics(errors.into()));
        }
        // Sources are checked one by one, as in an edit. The root itself allows unknown fields.
        match document.get("transition") {
            Some(transition) => edits::check_known_fields(
                serde_json::json!({"version": 8, "sources": {}, "layers": [], "transition": transition}),
            ),
            None => Ok(()),
        }
    }

    /// Compile the style once without fetching any resources.
    ///
    /// Its root can have the host's filters of vector and GeoJSON sources, an object of filters by source ID, as
    /// `ml2drender:source-filters`. A layer then draws the features passing both its own filter and its source's, also
    /// after layer edits. Exported tiles are not filtered.
    pub fn compile(style_json: &str) -> Result<Self, Error> {
        Self::compile_using(style_json, false, style::Style::parse_with_filters as Parse)
    }

    /// Like [`compile`](Self::compile) for a style whose layers are never edited, which takes less time and
    /// memory. Layer edits on its renderers fail. They can still replace the whole style.
    pub fn compile_fixed(style_json: &str) -> Result<Self, Error> {
        Self::compile_using(style_json, false, style::Style::parse_fixed as Parse)
    }

    /// Snapshot host glyphs before running inline source filters. A change of
    /// host or font set needs a new compiled style. No font data is global.
    #[cfg(feature = "font-faces")]
    pub fn compile_with_local_glyphs(style_json: &str, glyphs: &LocalGlyphs) -> Result<Self, Error> {
        Self::compile_using(style_json, false, |json, filters| {
            let mut style = style::Style::parse_with_filters(json, filters)?;
            symbol::opentype::FontFaces::attach(&mut style, glyphs);
            Ok(style)
        })
    }

    pub(crate) fn compile_using(
        style_json: &str,
        checked: bool,
        parse: impl FnOnce(J, serde_json::Map<String, J>) -> Result<style::Style, Error>,
    ) -> Result<Self, Error> {
        let (mut json, collections) = inline::parse(style_json)?;
        if checked {
            Self::check_document(&json, |_| true)?;
        }
        let source_filters = source_filters::SourceFilters::take(&mut json)?;
        #[cfg(feature = "custom-layers")]
        let custom_layers = crate::custom_layer::take(&mut json)?;
        let mut sources = HashMap::default();
        let mut promote_ids: HashMap<String, PromoteId> = HashMap::default();
        // Moved out of the style, which keeps only what layers need; raw source JSON and inline
        // GeoJSON `data` are dropped once extracted / indexed.
        let sources_json = match json.get_mut("sources").map(J::take) {
            Some(J::Object(o)) => o,
            _ => Default::default(),
        };
        let identity_proj = json.get("projection").and_then(|p| p.get("type")).and_then(J::as_str) == Some("identity");
        // The editor needs source types for future insertions, never the payloads.
        if !sources_json.is_empty() {
            json["sources"] = J::Object(
                sources_json
                    .iter()
                    .filter(|(_, s)| !s.is_null())
                    .map(|(id, s)| {
                        (
                            id.clone(),
                            serde_json::json!({"type":s["type"].as_str(),"lineMetrics":s["lineMetrics"]==true}),
                        )
                    })
                    .collect(),
            );
        }
        // Inline GeoJSON filters can consult the style's font declarations.
        // Otherwise release the source JSON before allocating the layer plans.
        #[cfg(feature = "font-faces")]
        let mut style = parse(json, source_filters)?;
        let script_check = cfg_select! {
            feature = "font-faces" => style.script_check(),
            _ => &symbol::is_supported_script,
        };
        for (id, mut src) in sources_json {
            // Full styles are lenient. Keep valid entries of a mixed promoteId
            // map here, while standalone source edits reject invalid entries.
            if !checked
                && src["type"] == "vector"
                && let Some(J::Object(map)) = src.get_mut("promoteId")
            {
                map.retain(|_, v| v.is_string());
            }
            // A checked session can move the parsed source straight into its index.
            let height = crate::geojson::HeightMode::read(&src);
            let parsed = if checked { edits::check_source(&id, src)? } else { VmSource::from_json(src) };
            let (source, promote) = CompiledSource::from_source_height(parsed, identity_proj, script_check, height);
            if let Some(promote) = promote {
                promote_ids.insert(id.clone(), promote);
            }
            sources.insert(id, source);
        }
        collections.finish(Some(&mut sources), script_check, checked)?;
        #[cfg(not(feature = "font-faces"))]
        let mut style = parse(json, source_filters)?;
        let mut consumers = HashMap::default();
        for layer in &mut style.layers {
            let spec = &layer.spec;
            if !crate::layer_traits::traits(spec.layer_type()).drawn {
                continue;
            }
            if let (Some(id), Some(name)) = (spec.source(), spec.source_layer())
                && let Some(src) = sources.get(id)
                && src.kind == SourceKind::Vector
            {
                layer.promote_id = promote_ids.get(id).map(|p| promoted_key(p, name));
                consumers.entry((id, name)).or_insert_with(|| (layer.promote_id.as_deref(), Vec::new())).1.push(spec);
            }
        }
        for ((id, name), (promote, layers)) in consumers {
            if let Some(src) = sources.get_mut(id) {
                let max_zoom = layers.iter().map(|l| l.max_zoom()).fold(f64::NEG_INFINITY, f64::max);
                let queryable = layers.iter().any(|l| query::needs_properties(l.layer_type()));
                #[cfg(feature = "custom-layers")]
                let custom: Vec<_> = layers.iter().filter_map(|l| custom_layers.get(l.id())).collect();
                let mut keys = PropertyKeys::for_layers(layers);
                #[cfg(feature = "custom-layers")]
                custom.iter().for_each(|c| c.include_properties(&mut keys));
                if let Some(filter) = style.source_filters.get(id) {
                    filter.include_properties(&mut keys);
                }
                // Promotion and the cluster fallback read keys outside expressions.
                if let (PropertyKeys::Known(keys), Some(id)) = (&mut keys, promote) {
                    keys.extend([id.to_owned(), "cluster".into(), "cluster_id".into()]);
                }
                Arc::make_mut(&mut src.requirements)
                    .insert(name.to_owned(), LayerRequirements { max_zoom, keys, queryable });
            }
        }
        style.promote_ids = Arc::new(promote_ids);
        style.identity_proj = identity_proj;
        #[cfg(feature = "custom-layers")]
        {
            for layer in &mut style.layers {
                layer.custom = custom_layers.contains_key(layer.id());
            }
            style.custom_layers = Arc::new(custom_layers);
        }
        Ok(Self { style: Arc::new(style), sources })
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CompiledStyle>();
};
