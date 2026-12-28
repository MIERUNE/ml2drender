//! Filters of whole sources, added to the filters of the layers reading them.
use crate::expression::{analysis::Dependencies, compile_filter_expression, style::migrate};
use crate::{Error, J, LayerEdit};
use serde_json::{Map, json};
use std::collections::HashMap;

/// Property of the style's root that hosts pass their source filters in. It is not part of the style specification.
pub(crate) const PROPERTY: &str = "ml2drender:source-filters";

/// Expressions by source ID.
#[derive(Clone)]
pub(crate) struct SourceFilters(Map<String, J>);

/// Matches `ml-style-vm`'s expression nesting limit (`MAX_JSON_DEPTH = 128`).
const MAX_JSON_DEPTH: usize = 128;

fn within_depth(value: &J, remaining: usize) -> bool {
    match value {
        J::Array(a) => remaining > 0 && a.iter().all(|v| within_depth(v, remaining - 1)),
        J::Object(o) => remaining > 0 && o.values().all(|v| within_depth(v, remaining - 1)),
        _ => true,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterSyntax {
    Expression,
    Legacy,
    Either,
}

fn filter_syntax(input: &J) -> FilterSyntax {
    if input.is_boolean() {
        return FilterSyntax::Either;
    }
    let Some((operator, arguments)) = input.as_array().and_then(|a| a.split_first()) else {
        return FilterSyntax::Legacy;
    };
    match (operator.as_str().unwrap_or_default(), arguments) {
        ("has", []) => FilterSyntax::Legacy,
        ("has", [key, ..]) if matches!(key.as_str(), Some("$id" | "$type")) => FilterSyntax::Legacy,
        ("has", [_]) => FilterSyntax::Either,
        ("in", [needle, first, ..]) if !needle.is_string() || first.is_array() => FilterSyntax::Expression,
        ("in" | "!in" | "!has" | "none", _) => FilterSyntax::Legacy,
        ("==" | "!=" | ">" | ">=" | "<" | "<=", [left, right]) if !left.is_array() && !right.is_array() => {
            FilterSyntax::Legacy
        }
        ("any" | "all", children) => {
            let mut result = FilterSyntax::Either;
            for child in children {
                match filter_syntax(child) {
                    FilterSyntax::Expression => return FilterSyntax::Expression,
                    FilterSyntax::Legacy => result = FilterSyntax::Legacy,
                    FilterSyntax::Either => {}
                }
            }
            result
        }
        _ => FilterSyntax::Expression,
    }
}

/// `filter` as an expression, so that it can be combined with others. MapLibre reads a whole filter as either an
/// expression or the older syntax, whose operators mean something else.
fn expression(filter: J) -> Option<J> {
    if filter_syntax(&filter) != FilterSyntax::Legacy && within_depth(&filter, MAX_JSON_DEPTH) {
        return Some(filter);
    }
    let mut style = json!({ "layers": [{ "type": "circle", "filter": filter }] });
    migrate(&mut style).skipped.is_empty().then(|| style["layers"][0]["filter"].take())
}

impl SourceFilters {
    /// Take the filters out of a style and add them to its layers.
    pub fn apply(style: &mut J) -> Result<Option<Self>, Error> {
        let filters = match style.as_object_mut().and_then(|root| root.shift_remove(PROPERTY)) {
            None | Some(J::Null) => return Ok(None),
            Some(J::Object(filters)) => filters,
            Some(_) => return Err(Error::Style("source filters must be an object of filters by source ID".into())),
        };
        let filters = filters
            .into_iter()
            .map(|(id, filter)| {
                let invalid = |reason: &str| Error::Style(format!("filter of source {id:?}: {reason}"));
                if let Some(ty) = style["sources"][&id]["type"].as_str()
                    && !matches!(ty, "vector" | "geojson")
                {
                    return Err(invalid(&format!("a {ty} source has no features")));
                }
                let filter = expression(filter).ok_or_else(|| invalid("unsupported legacy filter"))?;
                let compiled = compile_filter_expression(&filter, None).map_err(|e| invalid(&e.to_string()))?;
                let camera = Dependencies::PITCH | Dependencies::BEARING | Dependencies::DISTANCE_FROM_CAMERA;
                if compiled.dependencies().intersects(camera | Dependencies::FEATURE_STATE) {
                    return Err(invalid("pitch, bearing, distance-from-center and feature-state are not available"));
                }
                Ok((id, filter))
            })
            .collect::<Result<Map<_, _>, _>>()?;
        if filters.is_empty() {
            return Ok(None);
        }
        let filters = Self(filters);
        // A layer with a `ref` takes the source and the filter of the layer it names.
        for layer in style["layers"].as_array_mut().into_iter().flatten() {
            filters.apply_to_layer(layer)?;
        }
        Ok(Some(filters))
    }

    fn apply_to_layer(&self, layer: &mut J) -> Result<(), Error> {
        let Some(source) = layer["source"].as_str().map(str::to_owned) else { return Ok(()) };
        if self.0.contains_key(&source) {
            let id = layer["id"].as_str().unwrap_or_default().to_owned();
            let filter = layer.get_mut("filter").map(J::take).unwrap_or_default();
            layer["filter"] = self.combine(&source, &id, filter)?;
        }
        Ok(())
    }

    /// The filter of layer `layer`, given the one its style declares (or null).
    fn combine(&self, source: &str, layer: &str, filter: J) -> Result<J, Error> {
        let Some(own) = self.0.get(source) else { return Ok(filter) };
        if filter.is_null() {
            return Ok(own.clone());
        }
        let filter = expression(filter).ok_or_else(|| {
            Error::Style(format!(
                "filter of layer {layer:?} cannot be combined with that of source {source:?}: write it as an expression"
            ))
        })?;
        // The layer's first: it is often a cheap comparison that few features pass.
        Ok(json!(["all", filter, own]))
    }

    /// The edits to make for `edits` of the declared style, or `None` when no edit touches a
    /// filtered source. `source_of` a layer before them.
    pub fn apply_to_edits<'a>(
        &self,
        edits: &[LayerEdit<'a>],
        source_of: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Vec<LayerEdit<'a>>>, Error> {
        let mut added_sources: HashMap<&str, &str> = HashMap::new();
        let mut touches_filtered = false;
        for edit in edits {
            match edit {
                LayerEdit::AddLayer { layer, .. } => {
                    if let Some(source) = layer["source"].as_str() {
                        if self.0.contains_key(source) {
                            touches_filtered = true;
                            break;
                        }
                        if let Some(id) = layer["id"].as_str() {
                            added_sources.insert(id, source);
                        }
                    }
                }
                LayerEdit::Filter { id, .. } => {
                    let source = added_sources.get(id).copied();
                    let is_filtered = match source {
                        Some(s) => self.0.contains_key(s),
                        None => source_of(id).is_some_and(|s| self.0.contains_key(&s)),
                    };
                    if is_filtered {
                        touches_filtered = true;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !touches_filtered {
            return Ok(None);
        }
        let mut added = HashMap::new();
        let mut edits = edits.to_vec();
        for edit in &mut edits {
            match edit {
                LayerEdit::AddLayer { layer, .. } => {
                    self.apply_to_layer(layer)?;
                    if let (Some(id), Some(source)) = (layer["id"].as_str(), layer["source"].as_str()) {
                        added.insert(id.to_owned(), source.to_owned());
                    }
                }
                LayerEdit::Filter { id, filter } => {
                    if let Some(source) = added.get(*id).cloned().or_else(|| source_of(id)) {
                        *filter = self.combine(&source, id, filter.take())?;
                    }
                }
                _ => {}
            }
        }
        Ok(Some(edits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, Data, Renderer, View, expression::GlobalState};

    const VIEW: View = View {
        center: [0., 0.],
        zoom: 0.,
        bearing: 0.,
        width: 256,
        height: 64,
        pixel_ratio: 1.,
        margin: 0,
        tiled: false,
    };

    fn during_year() -> J {
        json!([
            "all",
            ["any", ["!", ["has", "start"]], ["<=", ["get", "start"], ["global-state", "year"]]],
            ["any", ["!", ["has", "end"]], [">", ["get", "end"], ["global-state", "year"]]]
        ])
    }

    fn point(x: i32, class: &str, years: [Option<i32>; 2]) -> J {
        let mut properties = json!({ "class": class });
        for (key, year) in ["start", "end"].into_iter().zip(years) {
            if let Some(year) = year {
                properties[key] = year.into();
            }
        }
        json!({"type":"Feature","properties":properties,"geometry":{"type":"Point","coordinates":[x, 0]}})
    }

    /// Points of two classes at longitudes from which `drawn` tells them apart.
    fn style(filters: J) -> J {
        let points = [
            point(-60, "a", [None, None]),
            point(-30, "a", [Some(1800), Some(1900)]),
            point(0, "b", [Some(1800), Some(1900)]),
            point(30, "a", [Some(1900), None]),
            point(60, "b", [None, Some(1850)]),
        ];
        let source = json!({"type":"geojson","data":{"type":"FeatureCollection","features":points}});
        let paint = json!({"circle-color":"red","circle-radius":4});
        json!({"version":8, "state":{"year":{"default":1870}}, PROPERTY:filters, "sources":{"s":source,"other":source},
        "layers":[
            {"id":"a","type":"circle","source":"s","filter":["==","class","a"],"paint":paint},
            {"id":"b","type":"circle","source":"s","filter":["==",["get","class"],"b"],"paint":paint}
        ]})
    }

    fn drawn(r: &mut Renderer) -> Vec<i32> {
        let image = r.render().unwrap();
        [-60, -30, 0, 30, 60]
            .into_iter()
            .filter(|lng| {
                let x = 128. + *lng as f64 * 512. / 360.;
                image[(32 * 256 + x as usize) * 4 + 1] == 0 && image[(32 * 256 + x as usize) * 4 + 3] != 0
            })
            .collect()
    }

    #[test]
    fn layers_draw_what_passes_their_own_filter_and_the_source_filter() {
        let mut r = Renderer::new(&style(J::Null).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0, 30, 60]);
        let mut r = Renderer::new(&style(json!({"s": during_year()})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        for (year, expected) in [(1800, &[-60, -30, 0, 60][..]), (1900, &[-60, 30]), (1700, &[-60, 60])] {
            r.set_global_state(Some(GlobalState::from_values(&json!({ "year": year })).unwrap()));
            assert_eq!(drawn(&mut r), expected, "{year}");
        }
        // Another source, and a filter in the older syntax.
        let mut r = Renderer::new(&style(json!({"other": false})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r).len(), 5);
        let mut r = Renderer::new(&style(json!({"s": ["!has", "start"]})).to_string(), VIEW).unwrap();
        assert_eq!(drawn(&mut r), [-60, 60]);
    }

    #[test]
    fn filter_state_changes_retain_only_the_current_view() {
        let style = style(json!({"s": during_year()})).to_string();
        let mut r = Renderer::new(&style, VIEW).unwrap();
        r.enable_feature_queries();
        let state = |year| Some(GlobalState::from_values(&json!({"year": year})).unwrap());
        let query =
            |r: &mut Renderer| r.take_feature_index().unwrap().query_json(r#"{"bounds":[0,0,256,64]}"#).unwrap();
        r.set_global_state(state(1800));
        assert_eq!(drawn(&mut r), [-60, -30, 0, 60]);
        assert!(r.retained_frame.is_none(), "the initial override can be a one-shot render");
        r.set_global_state_json(Some(r#"{"year":1800,"unused":true}"#)).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0, 60]);
        assert!(r.retained_frame.is_none(), "unrelated changes do not enable retention");
        for year in [1900, 1700, 1800] {
            r.set_global_state(state(year));
            assert!(r.retained_frame.is_none());
            let first = r.render_output(0).unwrap();
            let first_hits = query(&mut r);
            r.set_global_state(state(year));
            let next = r.render_output(0).unwrap();
            assert!(matches!(&next, crate::FrameOutput::Retained(_, Some(update)) if update.rects.is_empty()));
            assert_eq!(first.as_bytes(), next.as_bytes());
            assert_eq!(query(&mut r), first_hits);
            let mut fresh = Renderer::new(&style, VIEW).unwrap();
            fresh.enable_feature_queries();
            fresh.set_global_state(state(year));
            assert_eq!(next.as_bytes(), fresh.render().unwrap());
            assert_eq!(query(&mut fresh), first_hits);
        }
        r.set_view(View { zoom: 1., ..VIEW });
        r.render().unwrap();
        assert!(r.retained_frame.is_none());
    }

    #[test]
    fn edits_keep_the_source_filter() {
        let mut r = Renderer::new(&style(json!({"s": during_year()})).to_string(), VIEW).unwrap();
        r.set_filter("a", J::Null).unwrap();
        r.set_filter("b", false).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        r.set_filter("a", json!(["==", "class", "b"])).unwrap();
        assert_eq!(drawn(&mut r), [0]);
        let layer = |id| json!({"id":id,"type":"circle","source":"s","paint":{"circle-color":"red","circle-radius":4}});
        r.apply_layer_edits([LayerEdit::add_layer(layer("c"), None)]).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        let class = json!(["==", "class", "a"]);
        r.apply_layer_edits([
            LayerEdit::remove_layer("c"),
            LayerEdit::add_layer(layer("d"), None),
            LayerEdit::filter("d", class),
        ])
        .unwrap();
        assert_eq!(drawn(&mut r), [-60, -30, 0]);
        r.set_filter("a", false).unwrap();
        assert_eq!(drawn(&mut r), [-60, -30]);
        // The filters are the style's: another one has its own.
        r.set_style(&style(J::Null).to_string()).unwrap();
        assert_eq!(drawn(&mut r).len(), 5);
    }

    #[test]
    fn vector_tiles_keep_the_attributes_the_source_filter_reads() {
        let mut style = style(json!({"s": during_year()}));
        style["sources"]["s"] = json!({"type":"vector","tiles":["t"]});
        for layer in style["layers"].as_array_mut().unwrap() {
            layer["source-layer"] = json!("places");
        }
        let r = Renderer::new(&style.to_string(), VIEW).unwrap();
        assert!(matches!(r.sources["s"].data, Data::Tiled(_)));
        let keys = &r.sources["s"].requirements["places"].keys;
        assert!(["class", "start", "end"].iter().all(|key| keys.contains(key)));
    }

    #[test]
    fn invalid_source_filters_are_rejected() {
        let error =
            |style: J| CompiledStyle::compile(&style.to_string()).err().map_or_else(String::new, |e| e.to_string());
        for filters in [
            json!([]),
            json!({"s": ["unknown"]}),
            json!({"s": ["==", "class", null]}),
            json!({"s": ["<", ["pitch"], 10]}),
            json!({"s": ["feature-state", "x"]}),
        ] {
            assert!(error(style(filters.clone())).contains("source"), "{filters}");
        }
        let mut raster = style(json!({"r": true}));
        raster["sources"]["r"] = json!({"type":"raster","tiles":["t"]});
        assert!(error(raster).contains("a raster source has no features"));
        let mut legacy = style(json!({"s": true}));
        legacy["layers"][0]["filter"] = json!(["==", "class", null]);
        assert!(error(legacy).contains("layer \"a\""));
    }

    #[test]
    fn expression_fast_path_matches_migrate_and_edits_skip_unrelated_clones() {
        let cases = [
            json!(true),
            json!(false),
            json!(["==", ["get", "class"], "road"]),
            json!(["all", ["==", ["get", "a"], 1], ["has", "b"]]),
            json!(["in", ["get", "class"], ["literal", ["a", "b"]]]),
            json!(["==", "class", "road"]),
            json!(["!has", "start"]),
            json!(["has", "$type"]),
            json!(["in", "class", "a", "b"]),
            json!(["all", ["==", "class", "a"], ["has", "b"]]),
            json!(["==", "class", null]),
        ];
        for filter in cases {
            let mut style = json!({ "layers": [{ "type": "circle", "filter": filter.clone() }] });
            let expected = migrate(&mut style).skipped.is_empty().then(|| style["layers"][0]["filter"].take());
            assert_eq!(expression(filter.clone()), expected, "{filter}");
        }
        // Overly deep filters still fall through and are rejected like `migrate`.
        let mut deep = json!(true);
        for _ in 0..=MAX_JSON_DEPTH {
            deep = json!(["!", deep]);
        }
        assert_eq!(expression(deep), None);

        // Paint-only and unfiltered-source edits return `Ok(None)` without cloning the edit batch.
        let mut s = style(json!({"s": during_year()}));
        let filters = SourceFilters::apply(&mut s).unwrap().unwrap();
        let paint_only = [LayerEdit::paint("a", crate::Paint::CircleOpacity, json!(0.5))];
        assert!(filters.apply_to_edits(&paint_only, |_| Some("s".into())).unwrap().is_none());
        let unfiltered = [LayerEdit::filter("x", json!(["==", "class", "a"]))];
        assert!(filters.apply_to_edits(&unfiltered, |_| Some("other".into())).unwrap().is_none());
        let filtered = [LayerEdit::filter("a", json!(["==", "class", "a"]))];
        assert!(filters.apply_to_edits(&filtered, |_| Some("s".into())).unwrap().is_some());
    }
}
