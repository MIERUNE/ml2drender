//! One matcher per visible selection of a source layer.
use super::Layer;
use crate::expression::{self as ex, plan::Matcher};
use crate::hash::HashMap;
use std::{cell::RefCell, rc::Rc};

pub struct BatchSlot {
    pub id: usize,
    pub slot: usize,
    pub group: Rc<Group>,
}

pub struct Group {
    layers: Vec<Rc<ex::style::Layer>>,
    // Keep the plan warm across tiles and frames with the same visible layers.
    current: RefCell<Option<Rc<Selection>>>,
}

pub struct Selection {
    slots: Vec<usize>,
    pub matcher: Matcher,
}

impl Selection {
    pub fn position(&self, slot: usize) -> Option<usize> {
        self.slots.binary_search(&slot).ok()
    }
}

impl Group {
    pub fn visible(&self, zoom: f64) -> Rc<Selection> {
        let ctx = ex::EvalContext::at_zoom(zoom);
        let slots: Vec<_> =
            self.layers.iter().enumerate().filter_map(|(i, layer)| (!layer.is_hidden(&ctx)).then_some(i)).collect();
        let mut current = self.current.borrow_mut();
        if let Some(selection) = current.as_ref()
            && selection.slots == slots
        {
            return Rc::clone(selection);
        }
        let matcher = Matcher::new(slots.iter().map(|&i| self.layers[i].as_ref()))
            .expect("grouped filters only read properties, geometry type and zoom");
        let selection = Rc::new(Selection { slots, matcher });
        *current = Some(Rc::clone(&selection));
        selection
    }
}

pub(super) fn group_compiled(layers: &mut [Layer]) {
    use ex::analysis::Dependencies as D;
    let mut groups = HashMap::default();
    for (i, layer) in layers.iter().enumerate() {
        // Filters reading IDs, coordinates or other inputs need the full feature path.
        let supported = D::FEATURE_PROPERTIES | D::GEOMETRY_TYPE | D::ZOOM;
        if layer.filter().is_some_and(|f| supported.contains(f.dependencies())) {
            groups
                .entry((layer.source().map(str::to_owned), layer.source_layer().map(str::to_owned)))
                .or_insert_with(Vec::new)
                .push(i);
        }
    }
    for ids in groups.values() {
        let mut slots = HashMap::default();
        let mut specs = Vec::new();
        let positions: Vec<_> = ids
            .iter()
            .map(|&i| {
                let layer = &layers[i];
                *slots.entry(layer.layout_zoom_group_index()).or_insert_with(|| {
                    specs.push(Rc::clone(&layer.spec));
                    specs.len() - 1
                })
            })
            .collect();
        let group = Rc::new(Group { layers: specs, current: RefCell::default() });
        for (&i, slot) in ids.iter().zip(positions) {
            layers[i].filter_batch = Some(BatchSlot { id: ids[0], slot, group: Rc::clone(&group) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;
    use ex::{Environment, GeometryType, Properties, TagTable, Value};
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn wide_filters_distinguish_the_last_property_and_geometry() {
        for count in [13, 16, 17] {
            let mut filter = vec![json!("all"), json!(["==", ["geometry-type"], "Point"])];
            filter.extend((0..count).map(|i| json!(["has", format!("k{i:02}")])));
            let style =
                Style::parse(json!({"layers":[{"type":"circle", "id":"points", "source":"s", "filter":filter}]}));
            let selection = style.layers[0].filter_batch.as_ref().unwrap().group.visible(0.);
            let props =
                |n| Properties::Object(Arc::new((0..n).map(|i| (format!("k{i:02}").into(), Value::Null)).collect()));
            let rows = [
                (props(count), GeometryType::Point),
                (props(count - 1), GeometryType::Point),
                (props(count), GeometryType::LineString),
                (props(count), GeometryType::Point),
            ];
            let hits = selection.matcher.scan(&Environment::default()).evaluate_many(&rows, |(p, t)| (p, *t));
            assert_eq!(hits.features(0), [0, 3]);
        }
    }

    #[test]
    fn repeated_tag_ids_use_the_last_valid_value_in_each_dictionary() {
        let style = Style::parse(json!({"layers":[
            {"type":"circle","id":"roads","source":"s","filter":["==","class","road"]},
            {"type":"circle","id":"marked","source":"s","filter":["all",["==","class","road"],["has","flag"]]}
        ]}));
        let selection = style.layers[0].filter_batch.as_ref().unwrap().group.visible(0.);
        let table = Arc::new(TagTable::new(
            vec!["class".into(), "flag".into(), "class".into()],
            vec![Value::from("street"), Value::from("road"), Value::Null],
            vec![0, 0, 2, 1, 0, 99, 99, 0, 0, 1, 1, 2],
        ));
        let other =
            Arc::new(TagTable::new(vec!["class".into()], vec![Value::from("road"), Value::from("street")], vec![0, 1]));
        let rows =
            [Properties::tags(table.clone(), 0..8), Properties::tags(table, 8..12), Properties::tags(other, 0..2)];
        let hits = selection.matcher.scan(&Environment::default()).evaluate_many(&rows, |p| (p, GeometryType::Point));
        assert_eq!(hits.features(0), [0, 1]);
        assert_eq!(hits.features(1), [1]);
    }
}
