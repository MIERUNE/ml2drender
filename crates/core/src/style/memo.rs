//! Classify features by the inputs shared by filters on one source layer.
//! A class is meaningful only within one tile of one render, even when MVT
//! dictionaries are shared by several overzoomed children.
use super::Layer;
use crate::expression::{Properties, Value};
use crate::hash::HashMap;
use crate::mvt::Feature;
use std::sync::Arc;

// Reserve the last word for geometry. Keep common keys at 32 bytes and
// allow up to 16 properties across all filter batches on a source layer.
const SMALL_WORDS: usize = 8;
const MAX_KEYS: usize = 16;
const MISSING: u32 = u32::MAX;
const SAMPLE: usize = 64;

#[derive(Debug)]
pub(crate) struct Group {
    pub id: usize,
    keys: Vec<Arc<str>>,
    geometry: bool,
    layers: usize,
}

pub(super) fn group(layers: &mut [Layer]) {
    let mut groups = HashMap::default();
    for (i, layer) in layers.iter().enumerate() {
        // Exact equalities already use a shared partition and skip the evaluator.
        if layer.filter_slot.as_ref().is_some_and(|s| s.exact) {
            continue;
        }
        let Some(inputs) = layer.filter().and_then(|f| f.filter_inputs()) else { continue };
        let entry = groups.entry((layer.source().map(str::to_owned), layer.source_layer().map(str::to_owned)));
        let (keys, geom, members) = entry.or_insert_with(|| (Vec::new(), false, Vec::new()));
        keys.extend(inputs.properties);
        *geom |= inputs.geometry_type;
        members.push(i);
    }
    for (mut keys, geometry, members) in groups.into_values() {
        keys.sort_unstable();
        keys.dedup();
        if keys.len() > MAX_KEYS {
            continue;
        }
        let g = Arc::new(Group { id: members[0], keys, geometry, layers: members.len() });
        for i in members {
            layers[i].filter_memo = Some(g.clone());
        }
    }
}

/// GeoJSON has no value dictionary. Intern only scalar inputs for this scan.
/// Keep the bits of numbers so expressions can distinguish the signs of zero.
#[derive(Hash, PartialEq, Eq)]
enum Scalar<'a> {
    Null,
    Bool(bool),
    Number(u64),
    String(&'a str),
}

pub(crate) struct Classes {
    pub ids: Vec<u32>,
    pub count: usize,
}

impl Group {
    pub fn classify(&self, features: &[Feature]) -> Option<Classes> {
        if features.len() < 2 {
            return None;
        }
        if self.keys.len() < SMALL_WORDS {
            self.classify_with::<SMALL_WORDS>(features)
        } else {
            self.classify_with::<{ MAX_KEYS + 1 }>(features)
        }
    }

    fn classify_with<const N: usize>(&self, features: &[Feature]) -> Option<Classes> {
        debug_assert!(self.keys.len() < N);
        let mut seen = HashMap::default();
        let mut ids = Vec::with_capacity(features.len());
        let mut record = |mut key: [u32; N], f: &Feature| {
            if self.geometry {
                key[N - 1] = f.ty as u32;
            }
            let next = seen.len() as u32;
            ids.push(*seen.entry(key).or_insert(next));
            // Stop early for high-cardinality inputs. More layers amortize the scan.
            if ids.len() == SAMPLE && (SAMPLE - seen.len()) * 4 * self.layers < SAMPLE {
                return None;
            }
            Some(())
        };
        match &features[0].properties {
            Properties::Tags(first) => {
                let table = first.table();
                if table.keys().len() > 1024 {
                    return None;
                }
                // Bind every matching key number, including duplicate names.
                let slots: Vec<_> = table
                    .keys()
                    .map(|k| self.keys.iter().position(|name| name.as_ref() == k).map(|i| i as u8))
                    .collect();
                for f in features {
                    let Properties::Tags(tags) = &f.properties else { return None };
                    if !Arc::ptr_eq(tags.table(), table) {
                        return None;
                    }
                    let mut key = [MISSING; N];
                    for (k, v) in tags.pairs() {
                        if let Some(&Some(slot)) = slots.get(k as usize)
                            && (v as usize) < table.values().len()
                        {
                            // As in Properties::get, the last valid tag wins.
                            key[slot as usize] = v;
                        }
                    }
                    record(key, f)?;
                }
            }
            Properties::Object(_) => {
                let mut values = HashMap::default();
                for f in features {
                    let Properties::Object(props) = &f.properties else { return None };
                    let mut key = [MISSING; N];
                    for (slot, name) in key.iter_mut().zip(&self.keys) {
                        let value = match props.get(name) {
                            None => continue,
                            Some(Value::Null) => Scalar::Null,
                            Some(Value::Bool(b)) => Scalar::Bool(*b),
                            Some(Value::Number(n)) => Scalar::Number(n.to_bits()),
                            Some(Value::String(s)) => Scalar::String(s),
                            _ => return None,
                        };
                        let next = values.len() as u32;
                        *slot = *values.entry(value).or_insert(next);
                    }
                    record(key, f)?;
                }
            }
            // Unknown property representations must use ordinary filter evaluation.
            _ => return None,
        }
        (seen.len() < ids.len()).then_some(Classes { ids, count: seen.len() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expression::TagTable;
    use crate::mvt::GeomType;
    use crate::style::Style;
    use serde_json::json;

    fn feature(properties: Properties) -> Feature {
        Feature { properties, id: None, ty: GeomType::Point, geometry: crate::mvt::Geometry::from_paths(Vec::new()) }
    }

    fn input_group() -> Group {
        Group { keys: vec!["class".into(), "flag".into()], geometry: true, layers: 2, id: 0 }
    }

    #[test]
    fn filters_only_share_known_inputs_within_a_source_layer() {
        let style = Style::parse(json!({"layers":[
            {"type":"line","id":"a","source":"s","source-layer":"roads",
             "filter":["all",["has","flag"],["==","class","road"],["==","$type","LineString"]]},
            {"type":"line","id":"b","source":"s","source-layer":"roads",
             "filter":["==",["let","v",["get","rank"],["var","v"]],3]},
            {"type":"line","id":"c","source":"other","source-layer":"roads","filter":["has","flag"]},
            {"type":"line","id":"d","source":"s","source-layer":"rails","filter":["has","flag"]},
            {"type":"line","id":"id","filter":["==","$id",3]},
            {"type":"line","id":"id2","filter":["==",["id"],1]},
            {"type":"line","id":"props","filter":["has","v",["properties"]]},
            {"type":"line","id":"dynamic","filter":["has",["string",["get","which"]]]},
            {"type":"line","id":"wide","source":"many",
             "filter":["all",["has","a"],["has","b"],["has","c"],["has","d"],["has","e"],["has","f"],["has","g"],["has","h"]]}
        ]}));
        let layers = style.layers;
        let a = layers[0].filter_memo.as_ref().unwrap();
        assert!(a.geometry);
        assert_eq!(a.keys.iter().map(|k| &**k).collect::<Vec<_>>(), ["class", "flag", "rank"]);
        assert!(Arc::ptr_eq(a, layers[1].filter_memo.as_ref().unwrap()));
        for l in &layers[2..4] {
            assert_ne!(a.id, l.filter_memo.as_ref().unwrap().id);
        }
        assert_eq!(layers[8].filter_memo.as_ref().unwrap().keys.len(), 8);
        for l in &layers[4..8] {
            assert!(l.filter().is_some() && l.filter_memo.is_none(), "{}", l.id());
        }
    }

    #[test]
    fn wide_groups_keep_the_last_property_separate_from_geometry() {
        let layer = |n: usize| {
            let mut filter = vec![json!("all"), json!(["==", "$type", "Point"])];
            filter.extend((0..n).map(|i| json!(["has", format!("k{i:02}")])));
            json!({"type":"line", "id":n.to_string(), "source":n.to_string(), "filter": filter})
        };
        let style = Style::parse(json!({"layers":[layer(MAX_KEYS), layer(MAX_KEYS + 1)]}));
        let g = style.layers[0].filter_memo.as_ref().unwrap();
        assert_eq!(g.keys.len(), MAX_KEYS);
        assert!(g.geometry);
        assert!(style.layers[1].filter().is_some() && style.layers[1].filter_memo.is_none());
        let table = Arc::new(TagTable::new(
            vec![g.keys.last().unwrap().clone()],
            vec![Value::Number(1.), Value::Number(2.)],
            vec![0, 0, 0, 1],
        ));
        let row = |i| feature(Properties::tags(table.clone(), i..i + 2));
        let mut rows = [row(0), row(2), row(0), row(0)];
        rows[2].ty = GeomType::LineString;
        assert_eq!(g.classify(&rows).unwrap().ids, [0, 1, 2, 0]);
    }

    #[test]
    fn last_valid_tag_wins_and_dictionaries_cannot_mix() {
        let table = Arc::new(TagTable::new(
            vec!["class".into(), "flag".into(), "class".into()],
            vec![Value::from("street"), Value::from("road"), Value::Null],
            vec![0, 0, 2, 1, 0, 99, 99, 0, 0, 1, 1, 2, 0, 1],
        ));
        let f = |start, end| feature(Properties::tags(table.clone(), start..end));
        let mut rows = vec![f(0, 8), f(8, 10), f(10, 14), f(8, 10)];
        rows[3].ty = GeomType::LineString;
        let g = input_group();
        assert_eq!(g.classify(&rows).unwrap().ids, [0, 0, 1, 2]);
        let other = Arc::new(TagTable::default());
        rows.push(feature(Properties::tags(other, 0..0)));
        assert!(g.classify(&rows).is_none());
    }

    #[test]
    fn object_inputs_preserve_types_presence_and_number_bits() {
        let row = |v| feature(Properties::Object(Arc::new([("class".into(), v)].into_iter().collect())));
        let mut rows = vec![
            row(Value::Null),
            feature(Properties::default()),
            row(Value::from("1")),
            row(Value::Number(1.)),
            row(Value::Bool(true)),
            row(Value::Number(-0.)),
            row(Value::Number(0.)),
            row(Value::Null),
        ];
        let g = input_group();
        assert_eq!(g.classify(&rows).unwrap().ids, [0, 1, 2, 3, 4, 5, 6, 0]);
        rows.push(row(Value::from_json(&json!({"x": 1}))));
        assert!(g.classify(&rows).is_none());
        let mut distinct: Vec<_> = (0..SAMPLE).map(|i| row(Value::Number(i as f64))).collect();
        distinct.push(distinct[0].clone());
        assert!(g.classify(&distinct).is_none());
    }
}
