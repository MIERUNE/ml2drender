//! Layer filters (style-spec `feature_filter/index.ts`): legacy syntax is converted to the
//! internal `filter-*` operators, then compiled like a boolean data-driven property.

use super::Layer;
use crate::expression::{self as ex, Expression, Value};
use crate::hash::HashMap;
use serde_json::{Value as J, json};
use std::rc::Rc;

#[derive(PartialEq)]
enum Class {
    Expression,
    Legacy,
    Neutral,
}

fn classify(f: &J) -> Class {
    if f.is_boolean() {
        return Class::Neutral;
    }
    let Some(a) = f.as_array().filter(|a| !a.is_empty()) else { return Class::Legacy };
    let arr = |i: usize| a.get(i).is_some_and(J::is_array);
    match a[0].as_str() {
        Some("has") => {
            if a.len() < 2 || a[1] == "$id" || a[1] == "$type" {
                Class::Legacy
            } else if a.len() == 2 {
                Class::Neutral
            } else {
                Class::Expression
            }
        }
        Some("in") => {
            if a.len() >= 3 && (!a[1].is_string() || arr(2)) {
                Class::Expression
            } else {
                Class::Legacy
            }
        }
        Some("!in" | "!has" | "none") => Class::Legacy,
        Some("==" | "!=" | ">" | ">=" | "<" | "<=") => {
            if a.len() != 3 || arr(1) || arr(2) {
                Class::Expression
            } else {
                Class::Legacy
            }
        }
        Some("any" | "all") => {
            let mut saw_legacy = false;
            for c in &a[1..] {
                match classify(c) {
                    Class::Expression => return Class::Expression,
                    Class::Legacy => saw_legacy = true,
                    Class::Neutral => {}
                }
            }
            if saw_legacy { Class::Legacy } else { Class::Neutral }
        }
        _ => Class::Expression,
    }
}

fn js_cmp(a: &J, b: &J) -> std::cmp::Ordering {
    match (a, b) {
        (J::Number(x), J::Number(y)) => x.as_f64().partial_cmp(&y.as_f64()).unwrap_or(std::cmp::Ordering::Equal),
        (J::String(x), J::String(y)) => x.cmp(y),
        _ => std::cmp::Ordering::Equal,
    }
}

fn convert(f: &J) -> J {
    let Some(a) = f.as_array() else { return json!(true) };
    let Some(op) = a.first().and_then(J::as_str) else { return json!(true) };
    if a.len() <= 1 {
        return json!(op != "any");
    }
    let cmp = |op: &str| -> J {
        match a[1].as_str() {
            Some("$type") => json!([format!("filter-type-{op}"), a[2]]),
            Some("$id") => json!([format!("filter-id-{op}"), a[2]]),
            _ => json!([format!("filter-{op}"), a[1], a.get(2).cloned().unwrap_or(J::Null)]),
        }
    };
    let in_op = || -> J {
        let values: Vec<J> = a[2..].to_vec();
        if values.is_empty() {
            return json!(false);
        }
        match a[1].as_str() {
            Some("$type") => json!(["filter-type-in", ["literal", values]]),
            Some("$id") => json!(["filter-id-in", ["literal", values]]),
            _ => {
                let same_type = values.iter().all(|v| std::mem::discriminant(v) == std::mem::discriminant(&values[0]));
                if values.len() > 200 && same_type {
                    let mut sorted = values;
                    sorted.sort_by(js_cmp);
                    json!(["filter-in-large", a[1], ["literal", sorted]])
                } else {
                    json!(["filter-in-small", a[1], ["literal", values]])
                }
            }
        }
    };
    let has_op = || -> J {
        match a[1].as_str() {
            Some("$type") => json!(true),
            Some("$id") => json!(["filter-has-id"]),
            _ => json!(["filter-has", a[1]]),
        }
    };
    let not = |v: J| json!(["!", v]);
    match op {
        "==" => cmp("=="),
        "!=" => not(cmp("==")),
        "<" | ">" | "<=" | ">=" => cmp(op),
        "any" => J::Array(std::iter::once(json!("any")).chain(a[1..].iter().map(convert)).collect()),
        "all" => J::Array(std::iter::once(json!("all")).chain(a[1..].iter().map(convert)).collect()),
        "none" => J::Array(std::iter::once(json!("all")).chain(a[1..].iter().map(|c| not(convert(c)))).collect()),
        "in" => in_op(),
        "!in" => not(in_op()),
        "has" => has_op(),
        "!has" => not(has_op()),
        _ => json!(true),
    }
}

pub fn compile(filter: &J, global_state: &J) -> Option<Expression> {
    if filter.is_null() {
        return None;
    }
    let expr = if classify(filter) == Class::Legacy { convert(filter) } else { filter.clone() };
    ex::create_filter_expression(&expr, Some(global_state)).ok()
}

/// Hashable subset of `Value::strict_eq`. Both zeroes compare equal and NaN never matches.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Literal {
    Null,
    Bool(bool),
    Number(u64),
    String(Rc<str>),
}

impl Literal {
    fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Null => Some(Self::Null),
            Value::Bool(b) => Some(Self::Bool(*b)),
            Value::Number(n) if !n.is_nan() => Some(Self::Number(if *n == 0.0 { 0 } else { n.to_bits() })),
            Value::String(s) => Some(Self::String(s.clone())),
            _ => None,
        }
    }
}

/// Layers testing the same property of the same source layer share one tile scan.
/// Equal literals share a slot, including when the remaining filters differ.
#[derive(Debug)]
pub struct FilterGroup {
    pub id: usize,
    key: String,
    slots: HashMap<Literal, usize>,
}

impl FilterGroup {
    pub fn partition<'a>(&self, features: impl Iterator<Item = &'a ex::Properties>) -> Vec<Vec<usize>> {
        let mut by_value = vec![Vec::new(); self.slots.len()];
        for (index, props) in features.enumerate() {
            let value = props.get(&self.key).unwrap_or(&Value::Null);
            if let Some(literal) = Literal::from_value(value)
                && let Some(&slot) = self.slots.get(&literal)
            {
                by_value[slot].push(index);
            }
        }
        by_value
    }
}

#[derive(Debug)]
pub struct FilterSlot {
    pub group: Rc<FilterGroup>,
    pub slot: usize,
    pub exact: bool,
}

pub(super) fn group_equalities(layers: &mut [Layer]) {
    let mut groups = HashMap::default();
    for layer in layers {
        let Some((key, value, exact)) = layer.filter.as_ref().and_then(|e| e.filter_equality()) else { continue };
        let Some(value) = Literal::from_value(value) else { continue };
        let src = (layer.source.as_deref(), layer.source_layer.as_deref(), key);
        let (slots, members) = groups.entry(src).or_insert_with(|| (HashMap::default(), Vec::new()));
        let next = slots.len();
        let slot = *slots.entry(value).or_insert(next);
        members.push((&layer.layout_group, slot, exact, &mut layer.filter_slot));
    }
    for (id, ((_, _, key), (slots, members))) in groups.into_iter().enumerate() {
        // A single layout already shares its bucket.
        if members.iter().all(|m| m.0 == members[0].0) {
            continue;
        }
        let group = Rc::new(FilterGroup { id, key: key.to_owned(), slots });
        for (_, slot, exact, dest) in members {
            *dest = Some(FilterSlot { group: group.clone(), slot, exact });
        }
    }
}
