//! Inline features can precede their filter, projection or font declarations.
//! Read the declarations first, then convert each feature with the compiled
//! options, without retaining a JSON tree alongside the spatial index.

use super::{Arc, CompiledSource, Error, HashMap, J, edits};
use crate::{geojson, source::Data};
use serde_core::de::{DeserializeSeed, Deserializer, Error as _, IgnoredAny, MapAccess, Visitor};
use serde_json::Map;
use std::fmt;

pub(super) struct Collections<'a> {
    text: &'a str,
    counts: HashMap<String, usize>,
}

pub(super) fn parse(text: &str) -> Result<(J, Collections<'_>), Error> {
    let mut counts = HashMap::default();
    // Keep small styles on the single-pass path. Escaped spellings only miss
    // the optimization. Fall back for duplicate keys and non-collection data.
    if text.len() >= 64 * 1024
        && text.contains("\"FeatureCollection\"")
        && let Ok(style) = read(text, &mut Pass::Declarations(&mut counts))
        && counts.keys().all(|id| {
            let s = &style["sources"][id];
            s["type"] == "geojson" && s["data"]["type"] == "FeatureCollection"
        })
    {
        return Ok((style, Collections { text, counts }));
    }
    let style = text.parse().map_err(|e: serde_json::Error| Error::Style(e.to_string()))?;
    Ok((style, Collections { text, counts: HashMap::default() }))
}

impl Collections<'_> {
    pub(super) fn finish(
        self,
        sources: Option<&mut HashMap<String, CompiledSource>>,
        script_check: &(dyn Fn(&str) -> bool + Sync),
        checked: bool,
    ) -> Result<(), Error> {
        if self.counts.is_empty() {
            return Ok(());
        }
        let mut invalid = None;
        read(
            self.text,
            &mut Pass::Features { counts: &self.counts, sources, script_check, checked, invalid: &mut invalid },
        )
        .map_err(|e| Error::Style(e.to_string()))?;
        invalid.map_or(Ok(()), |id| Err(edits::invalid_source(&id)))
    }
}

enum Pass<'a> {
    Declarations(&'a mut HashMap<String, usize>),
    Features {
        counts: &'a HashMap<String, usize>,
        sources: Option<&'a mut HashMap<String, CompiledSource>>,
        script_check: &'a (dyn Fn(&str) -> bool + Sync),
        checked: bool,
        invalid: &'a mut Option<String>,
    },
}

#[derive(Clone, Copy)]
enum At<'a> {
    Style,
    Sources,
    Source(&'a str),
    Data(&'a str),
}

fn read(text: &str, pass: &mut Pass<'_>) -> serde_json::Result<J> {
    let mut json = serde_json::Deserializer::from_str(text);
    let value = Object { at: At::Style, pass }.deserialize(&mut json)?;
    json.end()?;
    Ok(value)
}

struct Object<'a, 'b> {
    at: At<'a>,
    pass: &'a mut Pass<'b>,
}

impl<'de> DeserializeSeed<'de> for Object<'_, '_> {
    type Value = J;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<J, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Object<'_, '_> {
    type Value = J;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a style object or GeoJSON URL")
    }

    fn visit_str<E: serde_core::de::Error>(self, s: &str) -> Result<J, E> {
        Ok(J::String(s.to_owned()))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<J, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(A::Error::custom("duplicate key"));
            }
            let at = match (self.at, key.as_str()) {
                (At::Style, "sources") => Some(At::Sources),
                (At::Sources, id) => Some(At::Source(id)),
                (At::Source(id), "data") => Some(At::Data(id)),
                _ => None,
            };
            let value = if let Some(at) = at {
                map.next_value_seed(Object { at, pass: self.pass })?
            } else if let (At::Data(id), "features") = (self.at, key.as_str()) {
                match self.pass {
                    Pass::Declarations(counts) => {
                        counts.insert(id.to_owned(), map.next_value_seed(geojson::Count)?);
                    }
                    Pass::Features { counts, sources, script_check, checked, invalid } => {
                        let mut valid = true;
                        if let Some(Data::GeoJson { index, inline: Some(config) }) =
                            sources.as_mut().and_then(|s| s.get_mut(id)).map(|s| &mut s.data)
                        {
                            let mut builder = config.builder(counts[id]);
                            let mut keep = config.filter(script_check);
                            valid = map.next_value_seed(geojson::Rows {
                                builder: &mut builder,
                                keep: &mut keep,
                                checked: *checked,
                            })?;
                            *index = Arc::new(builder.finish());
                        } else {
                            map.next_value_seed(geojson::Features(&mut |f| {
                                if *checked && (f["type"] != "Feature" || !geojson::valid_update(f)) {
                                    valid = false;
                                }
                            }))?;
                        }
                        if !valid && invalid.as_ref().is_none_or(|prev| id < prev.as_str()) {
                            **invalid = Some(id.to_owned());
                        }
                    }
                }
                J::Array(Vec::new())
            } else if matches!(self.pass, Pass::Declarations(_)) {
                map.next_value()?
            } else {
                map.next_value::<IgnoredAny>()?;
                continue;
            };
            if matches!(self.pass, Pass::Declarations(_)) {
                fields.insert(key, value);
            }
        }
        Ok(J::Object(fields))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, Renderer, View};
    use serde_json::json;

    fn large(style: &J) -> String {
        format!("{}{style}", " ".repeat(65536))
    }

    fn style() -> J {
        let point = |id, x| {
            json!({"type":"Feature","properties":{"key":id},
            "geometry":{"type":"Point","coordinates":[x,0]}})
        };
        json!({"version":8,"sources":{
            "a":{"type":"geojson","promoteId":"key","data":{"type":"FeatureCollection","features":[
                point(1,10), {"type":"Feature","properties":{"key":2},"geometry":null},point(3,300)]}},
            "b":{"type":"geojson","filter":["==",["get","key"],5],"generateId":true,
                 "data":{"type":"FeatureCollection","features":[point(4,-20),point(5,100)]}}},
            "layers":[{"type":"circle","source":"a","id":"a"},
                {"type":"circle","source":"b","id":"b","paint":{"circle-color":["case",["==",["id"],0],"red","blue"]}}]})
    }

    #[test]
    fn streamed_collections_match_the_tree_before_and_after_edits() {
        let doc = style();
        let text = large(&doc);
        let (declarations, collections) = parse(&text).unwrap();
        assert_eq!(collections.counts["a"], 3);
        assert_eq!(collections.counts["b"], 2);
        assert_eq!(declarations["sources"]["a"]["data"]["features"], json!([]));
        CompiledStyle::validate(&text).unwrap();
        let view = View::tile(0, 0, 0, 256);
        let mut a = Renderer::new_checked(&text, view).unwrap();
        let mut b = Renderer::new_checked(&doc.to_string(), view).unwrap();
        let before = a.render().unwrap();
        assert!(before == b.render().unwrap());
        for r in [&mut a, &mut b] {
            assert!(r.update_geojson("b", &[], &[json!(0)]).is_err());
            let replacement = json!({"type":"Feature","properties":{"key":2},
                "geometry":{"type":"Point","coordinates":[50,0]}});
            r.update_geojson("a", &[replacement], &[json!(1), json!(3)]).unwrap();
        }
        let after = a.render().unwrap();
        assert!(after != before && after == b.render().unwrap());
    }

    #[test]
    fn hidden_rows_still_participate_in_duplicate_id_checks() {
        for row in [1, 2] {
            let mut doc = style();
            doc["sources"]["a"]["data"]["features"][row]["properties"]["key"] = json!(1);
            let mut r = Renderer::new_checked(&large(&doc), View::tile(0, 0, 0, 128)).unwrap();
            let err = r.update_geojson("a", &[], &[json!(1)]).unwrap_err();
            assert!(err.to_string().contains("unique feature IDs"));
        }
    }

    #[test]
    fn validate_even_features_excluded_by_the_filter() {
        let mut doc = style();
        doc["sources"]["b"]["data"]["features"][0]["geometry"]["coordinates"] = json!([0]);
        let text = large(&doc);
        let expected = CompiledStyle::validate(&doc.to_string()).unwrap_err().to_string();
        assert_eq!(CompiledStyle::validate(&text).unwrap_err().to_string(), expected);
        assert_eq!(CompiledStyle::validate_overlay(&text).unwrap_err().to_string(), expected);
        let view = View::tile(0, 0, 0, 128);
        assert_eq!(Renderer::new_checked(&text, view).err().unwrap().to_string(), expected);
        assert!(
            Renderer::new(&text, view).unwrap().render().unwrap()
                == Renderer::new(&doc.to_string(), view).unwrap().render().unwrap()
        );
    }

    #[test]
    fn mixed_rows_keep_geometry_order_and_filtered_ids() {
        let mut doc = style();
        let f = |g: J| json!({"type":"Feature","properties":{"key":5},"geometry":g});
        doc["sources"]["b"]["data"]["features"] = json!([
            f(json!({"coordinates":[-120,0,25],"type":"Point"})),
            f(json!({"type":"LineString","coordinates":[[0,10],[15,20]]})),
            f(json!({"type":"Polygon","coordinates":[[[-70,10],[-30,10],[-70,30],[-70,10]]]})),
            f(json!({"type":"GeometryCollection","geometries":[
                {"type":"Point","coordinates":[80,10]}, {"type":"Point","coordinates":[110,10]}
            ]})),
            f(J::Null),
            f(json!({"type":"Point","coordinates":[150,0]})),
        ]);
        let layers = doc["layers"].as_array_mut().unwrap();
        layers.push(json!({"type":"line","id":"line","source":"b"}));
        layers.push(json!({"type":"fill","id":"fill","source":"b"}));
        let view = View::tile(0, 0, 0, 256);
        let text = large(&doc);
        let expected = Renderer::new_checked(&doc.to_string(), view).unwrap().render().unwrap();
        assert!(expected.iter().any(|&v| v != 0));
        let escaped = text.replace(r#""geometry":"#, r#""geo\u006detry":"#);
        assert_ne!(text, escaped);
        for input in [text, escaped] {
            assert!(Renderer::new_checked(&input, view).unwrap().render().unwrap() == expected);
        }
    }

    #[test]
    fn malformed_rows_match_checked_and_lenient_tree_readers() {
        let view = View::tile(0, 0, 0, 64);
        for row in [
            json!(null),
            json!(5),
            json!([]),
            json!("feature"),
            json!(false),
            json!({}),
            json!({"type":"Feature","geometry":false}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[true,0]}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[25,10]},"properties":1}),
            json!({"type":"Other","geometry":{"type":"Point","coordinates":[-25,10]}}),
        ] {
            let mut doc = style();
            doc["sources"]["a"]["data"]["features"][1] = row;
            let small = doc.to_string();
            let text = large(&doc);
            let error = Renderer::new_checked(&small, view).err().unwrap().to_string();
            assert_eq!(Renderer::new_checked(&text, view).err().unwrap().to_string(), error);
            assert!(
                Renderer::new(&text, view).unwrap().render().unwrap()
                    == Renderer::new(&small, view).unwrap().render().unwrap()
            );
        }
    }

    #[test]
    fn preserve_unrelated_features_and_duplicate_key_semantics() {
        let mut doc = style();
        doc["metadata"] = json!({"features":[42]});
        doc["sources"]["url"] = json!({"type":"geojson","data":"local://points"});
        let text = large(&doc);
        let (tree, collections) = parse(&text).unwrap();
        assert_eq!(collections.counts.len(), 2);
        assert_eq!(tree["metadata"], doc["metadata"]);
        assert_eq!(tree["sources"]["url"], doc["sources"]["url"]);
        let duplicate = text.replacen("\"features\":[{", "\"features\":[null],\"features\":[{", 1);
        assert_ne!(text, duplicate);
        assert_eq!(parse(&duplicate).unwrap().0, doc);
        assert!(CompiledStyle::validate(&duplicate).is_ok());
        assert!(CompiledStyle::validate(&(text + "!")).is_err());
    }
}
