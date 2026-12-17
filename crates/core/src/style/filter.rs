//! Tile filter sharing for layers testing the same property.
use super::Layer;
use crate::expression::{self as ex, PropertyRef};
use crate::hash::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// Hashable subset of `Value::strict_eq`. Both zeroes compare equal and NaN never matches.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Literal {
    Null,
    Bool(bool),
    Number(u64),
    String(Arc<str>),
}

impl Literal {
    fn from_value(value: PropertyRef) -> Option<Self> {
        match value {
            PropertyRef::Null => Some(Self::Null),
            PropertyRef::Bool(b) => Some(Self::Bool(b)),
            PropertyRef::Number(n) if !n.is_nan() => Some(Self::Number(if n == 0.0 { 0 } else { n.to_bits() })),
            PropertyRef::String(s) => Some(Self::String(s.to_shared())),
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
            let value = props.get(&self.key).unwrap_or(PropertyRef::Null);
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
        let Some(ex::analysis::FilterEquality { key, value, exact, .. }) =
            layer.spec.filter().and_then(|e| e.filter_equality())
        else {
            continue;
        };
        let Some(value) = Literal::from_value(value.into()) else { continue };
        let src = (layer.spec.source(), layer.spec.source_layer(), key);
        let (slots, members) = groups.entry(src).or_insert_with(|| (HashMap::default(), Vec::new()));
        let next = slots.len();
        let slot = *slots.entry(value).or_insert(next);
        members.push((layer.layout_group_index(), slot, exact, &mut layer.filter_slot));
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

#[derive(Debug)]
pub struct BatchSlot {
    pub id: usize,
    pub slot: usize,
    pub filters: Rc<ex::plan::FilterPlan>,
}

pub(super) fn group_compiled(layers: &mut [Layer]) {
    // Keep single equality lookups on their existing indexed path. Group
    // compound predicates only when the source feature sequence is identical.
    let mut groups = HashMap::default();
    for (i, l) in layers.iter().enumerate() {
        use ex::analysis::Dependencies as D;
        // Mask evaluation sees only properties, geometry kind and the filter zoom.
        let inputs = D::FEATURE_PROPERTIES | D::GEOMETRY_TYPE | D::ZOOM;
        if !l.filter().is_some_and(|f| inputs.contains(f.dependencies()))
            || l.filter_slot.as_ref().is_some_and(|s| s.exact)
        {
            continue;
        }
        groups
            .entry((l.source().map(str::to_owned), l.source_layer().map(str::to_owned)))
            .or_insert_with(Vec::new)
            .push(i);
    }
    for indices in groups.values() {
        if indices.iter().all(|&i| layers[i].layout_group_index() == layers[indices[0]].layout_group_index()) {
            continue;
        }
        // Each feature mask fits in one word.
        for group in indices.chunks(u32::BITS as usize) {
            if group.iter().all(|&i| layers[i].layout_group_index() == layers[group[0]].layout_group_index()) {
                continue;
            }
            // Reuse a mask only if the class covers the inputs of every predicate.
            if group.iter().any(|&i| layers[i].filter_memo.is_none()) {
                for &i in group {
                    layers[i].filter_memo = None;
                }
            }
            let inputs = group.iter().map(|&i| layers[i].filter().unwrap().clone()).collect::<Vec<_>>();
            let filters = Rc::new(ex::plan::FilterPlan::new(&inputs));
            for (slot, &i) in group.iter().enumerate() {
                layers[i].filter_batch = Some(BatchSlot { id: group[0], slot, filters: filters.clone() });
            }
        }
    }
}
