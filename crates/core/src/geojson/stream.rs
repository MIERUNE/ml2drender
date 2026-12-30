//! Reads a GeoJSON document without holding the JSON tree of its features.

use super::{GFeature, Options, convert_feature};
use serde_core::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value as J};
use std::fmt;

/// Converts the elements of `features` and returns the other members. Fails if the document is
/// not an object or `features` is not an array.
pub(super) struct Document<'a> {
    pub features: &'a mut Vec<GFeature>,
    pub options: &'a Options,
    pub keep: &'a mut dyn FnMut(&J) -> bool,
}

impl<'de> DeserializeSeed<'de> for Document<'_> {
    type Value = J;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<J, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Document<'_> {
    type Value = J;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a GeoJSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<J, A::Error> {
        let mut rest = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if key == "features" {
                // The last one counts if the key repeats. The type can come later, so another
                // kind of object may discard these features.
                self.features.clear();
                let seed =
                    Features(Document { features: &mut *self.features, options: self.options, keep: &mut *self.keep });
                map.next_value_seed(seed)?;
            } else {
                rest.insert(key, map.next_value()?);
            }
        }
        Ok(J::Object(rest))
    }
}

struct Features<'a>(Document<'a>);

impl<'de> DeserializeSeed<'de> for Features<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Features<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an array of features")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let Document { features, options, keep } = self.0;
        let sq_tolerance = options.sq_tolerance();
        // generateId numbers the features left after the filter.
        let mut index = 0;
        while let Some(feature) = seq.next_element::<J>()? {
            if keep(&feature) {
                convert_feature(features, &feature, &feature["geometry"], index, sq_tolerance, options);
                index += 1;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::expression::source::GeoJsonOptions;
    use crate::geojson::GeoJsonIndex;
    use crate::source::GeoJsonConfig;
    use serde_json::{Value as J, json};

    #[test]
    fn reading_matches_the_tree() {
        let point = |id: i32| {
            format!(
                r#"{{"type":"Feature","id":{id},"properties":{{"a":{id}}},"geometry":{{"type":"Point","coordinates":[{id},7]}}}}"#
            )
        };
        let line = r#"{"type":"Feature","properties":null,"geometry":{"type":"LineString","coordinates":[[170,1],[190,20],[200,3]]}}"#;
        let list = format!("[{},{line},{},{{}},null,3]", point(1), point(2));
        let documents = [
            format!(r#"{{"type":"FeatureCollection","features":{list}}}"#),
            format!(r#" {{"features":{list},"name":"n","type":"FeatureCollection"}} "#),
            format!(r#"{{"type":"FeatureCollection","features":{list},"features":[{}]}}"#, point(5)),
            format!(r#"{{"type":"FeatureCollection","features":{list},"features":null}}"#),
            format!(r#"{{"type":"FeatureCollection","features":null,"features":{list}}}"#),
            format!(r#"{{"features":{list},"type":"Feature","geometry":{{"type":"Point","coordinates":[3,4]}}}}"#),
            r#"{"type":"Polygon","coordinates":[[[0,0],[9,0],[9,9],[0,0]]]}"#.into(),
            r#"{"type":"FeatureCollection"}"#.into(),
            r#"{"error":"no"}"#.into(),
            "[1]".into(),
            "null".into(),
        ];
        for source in
            [json!({}), json!({"generateId": true, "filter": ["!=", ["get", "a"], 1]}), json!({"cluster": true})]
        {
            let config = GeoJsonConfig::from_options(GeoJsonOptions::from_json(&source), false);
            for text in &documents {
                let (read, known) = config.read(text.as_bytes(), &|_| true).unwrap();
                let tree: J = serde_json::from_str(text).unwrap();
                assert_eq!(known, tree["type"].is_string(), "{text}");
                let tree = config.build(tree, &|_| true, false);
                let tiles = |index: &GeoJsonIndex| {
                    [(0, 0, 0), (1, 1, 0), (1, 0, 0)].map(|(z, x, y)| format!("{:?}", index.tile(z, x, y)))
                };
                assert_eq!(tiles(&read), tiles(&tree), "{source} {text}");
            }
            for bad in ["", "{", r#"{"type":"FeatureCollection","features":[{]}"#, r#"{"features":[]} x"#] {
                assert!(config.read(bad.as_bytes(), &|_| true).is_none(), "{bad}");
            }
        }
    }
}
