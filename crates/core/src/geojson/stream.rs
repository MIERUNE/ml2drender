//! Reads a GeoJSON document without holding the JSON tree of its features.

use super::{EXTENT, GFeature, GeoJsonIndex, Options, convert_feature, updates};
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
                let tolerance = self.options.sq_tolerance();
                let mut row = 0;
                map.next_value_seed(Features(&mut |feature| {
                    if (self.keep)(feature) {
                        convert_feature(self.features, feature, &feature["geometry"], row, tolerance, self.options);
                        row += 1;
                    }
                }))?;
            } else {
                rest.insert(key, map.next_value()?);
            }
        }
        Ok(J::Object(rest))
    }
}

pub(crate) struct Features<'a>(pub &'a mut dyn FnMut(&J));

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
        while let Some(feature) = seq.next_element::<J>()? {
            (self.0)(&feature);
        }
        Ok(())
    }
}

/// Check the array shape and size the index without allocating feature trees.
pub(crate) struct Count;

impl<'de> DeserializeSeed<'de> for Count {
    type Value = usize;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<usize, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Count {
    type Value = usize;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an array of features")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<usize, A::Error> {
        let mut count = 0;
        while seq.next_element::<serde_core::de::IgnoredAny>()?.is_some() {
            count += 1;
        }
        Ok(count)
    }
}

pub(crate) struct Builder {
    features: Vec<GFeature>,
    options: Options,
    tolerance: f64,
    row: usize,
    editable: bool,
    candidates: Vec<(usize, Option<updates::Id>)>,
}

impl Builder {
    pub(crate) fn new(options: Options, count: usize, unfiltered: bool) -> Self {
        Self {
            features: if unfiltered { Vec::with_capacity(count) } else { Vec::new() },
            tolerance: options.sq_tolerance(),
            editable: unfiltered && !options.generate_id && options.cluster.is_none(),
            options,
            row: 0,
            candidates: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, feature: &J) {
        let start = self.features.len();
        let options = &self.options;
        convert_feature(&mut self.features, feature, &feature["geometry"], self.row, self.tolerance, options);
        // Only rows with no geometry or no guaranteed part in the center
        // world can lose their ID during conversion and wrapping.
        if self.editable {
            let b = options.buffer / EXTENT;
            if !self.features[start..].iter().any(|f| options.identity || (f.min_x >= -b && f.max_x < 1.0 + b)) {
                self.candidates.push((self.row, updates::feature_key(feature, options)));
            }
        }
        self.row += 1;
    }

    pub(crate) fn finish(mut self) -> GeoJsonIndex {
        self.features.shrink_to_fit();
        let mut index = GeoJsonIndex::from_features(self.features, self.options);
        if self.editable {
            let mut candidates = self.candidates.into_iter().peekable();
            index.collect_hidden(self.row, |row, _| {
                while candidates.next_if(|(i, _)| *i < row).is_some() {}
                candidates.next_if(|(i, _)| *i == row)?.1
            });
        }
        index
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
