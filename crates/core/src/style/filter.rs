use crate::expression as ex;
use crate::style::Style;
use ex::{Environment, GeometryType, Properties, TagTable, Value};
use serde_json::json;
use std::sync::Arc;

#[test]
fn wide_filters_distinguish_the_last_property_and_geometry() {
    for count in [13, 16, 17] {
        let mut filter = vec![json!("all"), json!(["==", ["geometry-type"], "Point"])];
        filter.extend((0..count).map(|i| json!(["has", format!("k{i:02}")])));
        let style = Style::parse(json!({"layers":[{"type":"circle", "id":"points", "source":"s", "filter":filter}]}));
        let selection = style.layers[0].filter_batch.as_ref().unwrap();
        let props =
            |n| Properties::Object(Arc::new((0..n).map(|i| (format!("k{i:02}").into(), Value::Null)).collect()));
        let rows = [
            (props(count), GeometryType::Point),
            (props(count - 1), GeometryType::Point),
            (props(count), GeometryType::LineString),
            (props(count), GeometryType::Point),
        ];
        let hits = selection.evaluate_many(&Environment::default(), &rows, |(p, t)| (p, *t));
        assert_eq!(hits.features_for(selection), [0, 3]);
    }
}

#[test]
fn repeated_tag_ids_use_the_last_valid_value_in_each_dictionary() {
    let style = Style::parse(json!({"layers":[
        {"type":"circle","id":"roads","source":"s","filter":["==","class","road"]},
        {"type":"circle","id":"marked","source":"s","filter":["all",["==","class","road"],["has","flag"]]}
    ]}));
    let selection = style.layers[0].filter_batch.as_ref().unwrap();
    let table = Arc::new(TagTable::new(
        vec!["class".into(), "flag".into(), "class".into()],
        vec![Value::from("street"), Value::from("road"), Value::Null],
        vec![0, 0, 2, 1, 0, 99, 99, 0, 0, 1, 1, 2],
    ));
    let other =
        Arc::new(TagTable::new(vec!["class".into()], vec![Value::from("road"), Value::from("street")], vec![0, 1]));
    let rows = [Properties::tags(table.clone(), 0..8), Properties::tags(table, 8..12), Properties::tags(other, 0..2)];
    let hits = selection.evaluate_many(&Environment::default(), &rows, |p| (p, GeometryType::Point));
    assert_eq!(hits.features_for(selection), [0, 1]);
    assert_eq!(hits.features_for(style.layers[1].filter_batch.as_ref().unwrap()), [1]);
}
