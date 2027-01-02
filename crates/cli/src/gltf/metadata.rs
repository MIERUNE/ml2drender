//! Columns of `EXT_structural_metadata` for the properties of map features.
use super::glb::Glb;
use serde_json::{Map, Value as J, json};
use std::collections::{BTreeMap, HashSet};

/// Identifiers allow only ASCII letters, digits and `_`, and cannot start with a digit.
pub fn identifier(name: &str, used: &mut HashSet<String>) -> String {
    let mut id: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if !id.contains(|c: char| c.is_ascii_alphanumeric()) {
        id = "property".into();
    } else if id.starts_with(|c: char| c.is_ascii_digit()) {
        id.insert(0, '_');
    }
    let mut unique = id.clone();
    let mut n = 2;
    while !used.insert(unique.clone()) {
        unique = format!("{id}_{n}");
        n += 1;
    }
    unique
}

#[derive(Debug, PartialEq)]
enum Column {
    Bool(Vec<bool>),
    /// 0: false, 1: true, 2: missing.
    OptionalBool(Vec<u8>),
    Int(Vec<i32>, Option<i32>),
    /// IDs beyond the integers that a double can hold.
    Unsigned(Vec<u64>),
    Double(Vec<f64>, Option<f64>),
    Text(Vec<String>, Option<String>),
}

/// The smallest lossless column for the values, or none if no feature has the property.
fn column(values: &[Option<&J>]) -> Option<Column> {
    let present = || values.iter().flatten();
    let missing = values.iter().any(Option::is_none);
    present().next()?;
    if present().all(|v| v.is_boolean()) {
        let flag = |v: &&J| v.as_bool() == Some(true);
        return Some(if missing {
            Column::OptionalBool(values.iter().map(|v| v.as_ref().map_or(2, |v| u8::from(flag(v)))).collect())
        } else {
            Column::Bool(present().map(flag).collect())
        });
    }
    if present().all(|v| v.is_number()) {
        // `3.0` in a decoded tile is an integer, like in JavaScript.
        let int = |v: &J| {
            let v = v.as_f64()?;
            (v.fract() == 0. && f64::from(i32::MIN) < v && v <= f64::from(i32::MAX)).then_some(v as i32)
        };
        if present().all(|v| int(v).is_some()) {
            let none = i32::MIN;
            let rows = values.iter().map(|v| v.and_then(int).unwrap_or(none)).collect();
            return Some(Column::Int(rows, missing.then_some(none)));
        }
        let exact = |v: &J| v.as_u64().is_none_or(|v| v <= 1 << 53) && v.as_i64().is_none_or(|v| v >= -(1 << 53));
        if present().all(|v| exact(v)) {
            let doubles: Vec<f64> = present().filter_map(|v| v.as_f64()).collect();
            let none = missing.then(|| {
                let mut none = f64::MIN;
                while doubles.contains(&none) {
                    none = none.next_up();
                }
                none
            });
            let rows = values.iter().map(|v| v.and_then(J::as_f64).or(none).unwrap()).collect();
            return Some(Column::Double(rows, none));
        }
        if !missing && present().all(|v| v.is_u64()) {
            return Some(Column::Unsigned(present().filter_map(|v| v.as_u64()).collect()));
        }
    }
    let text = |v: &J| v.as_str().map_or_else(|| v.to_string(), String::from);
    let texts: HashSet<String> = present().map(|v| text(v)).collect();
    let none = missing.then(|| {
        let mut candidates = std::iter::once(String::new()).chain((0..).map(|n| format!("missing-{n}")));
        candidates.find(|c| !texts.contains(c)).unwrap()
    });
    let rows = values.iter().map(|v| v.map(text).or_else(|| none.clone()).unwrap()).collect();
    Some(Column::Text(rows, none))
}

/// The schema entry of a column and its entry in the property table.
fn write(glb: &mut Glb, name: &str, column: Column) -> (J, J) {
    fn bytes<T: Copy, const N: usize>(rows: &[T], le: impl Fn(T) -> [u8; N]) -> Vec<u8> {
        rows.iter().flat_map(|&v| le(v)).collect()
    }
    let (mut class, none) = match &column {
        Column::Bool(_) => (json!({"type": "BOOLEAN"}), None),
        Column::OptionalBool(_) => (json!({"type": "ENUM", "enumType": "optionalBoolean"}), Some(json!("missing"))),
        Column::Int(_, none) => (json!({"type": "SCALAR", "componentType": "INT32"}), none.map(J::from)),
        Column::Unsigned(_) => (json!({"type": "SCALAR", "componentType": "UINT64"}), None),
        Column::Double(_, none) => (json!({"type": "SCALAR", "componentType": "FLOAT64"}), none.map(J::from)),
        Column::Text(_, none) => (json!({"type": "STRING"}), none.clone().map(J::from)),
    };
    class["name"] = name.into();
    match none {
        Some(none) => class["noData"] = none,
        None => class["required"] = true.into(),
    }
    let table = match column {
        Column::Bool(rows) => {
            let packed = rows.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, &v)| b | u8::from(v) << i));
            json!({"values": glb.view(&packed.collect::<Vec<u8>>(), None)})
        }
        Column::OptionalBool(rows) => json!({"values": glb.view(&rows, None)}),
        Column::Int(rows, _) => json!({"values": glb.view(&bytes(&rows, i32::to_le_bytes), None)}),
        Column::Unsigned(rows) => json!({"values": glb.view(&bytes(&rows, u64::to_le_bytes), None)}),
        Column::Double(rows, _) => json!({"values": glb.view(&bytes(&rows, f64::to_le_bytes), None)}),
        Column::Text(rows, _) => {
            let mut offsets = vec![0u32];
            let mut text = Vec::new();
            for row in rows {
                text.extend_from_slice(row.as_bytes());
                offsets.push(u32::try_from(text.len()).expect("a column over 4 GiB"));
            }
            json!({
                "values": glb.view(&text, None),
                "stringOffsets": glb.view(&bytes(&offsets, u32::to_le_bytes), None),
            })
        }
    };
    (class, table)
}

/// A row for each feature: its ID in the source and its properties.
pub type Row<'a> = (Option<&'a J>, &'a Map<String, J>);

/// The class and the property table of a source layer. `None` if its features have no ID and no property.
pub fn table(glb: &mut Glb, class: &str, name: &str, rows: &[Row]) -> Option<(J, J)> {
    let mut names: Vec<&str> = Vec::new();
    let mut columns: BTreeMap<&str, Vec<Option<&J>>> = BTreeMap::new();
    for (i, (_, properties)) in rows.iter().enumerate() {
        for (key, value) in properties.iter().filter(|(_, v)| !v.is_null()) {
            let column = columns.entry(key).or_insert_with(|| {
                names.push(key);
                vec![None; rows.len()]
            });
            column[i] = Some(value);
        }
    }
    let mut used = HashSet::new();
    let (mut class_properties, mut table_properties) = (Map::new(), Map::new());
    let ids: Vec<Option<&J>> = rows.iter().map(|(id, _)| id.filter(|v| !v.is_null())).collect();
    let all = std::iter::once(("feature ID", "featureId", &ids)).chain(names.iter().map(|&n| (n, n, &columns[n])));
    for (name, id, values) in all {
        let Some(column) = column(values) else { continue };
        let id = identifier(id, &mut used);
        let (class, table) = write(glb, name, column);
        class_properties.insert(id.clone(), class);
        table_properties.insert(id, table);
    }
    if table_properties.is_empty() {
        return None;
    }
    Some((
        json!({"name": name, "properties": class_properties}),
        json!({"name": name, "class": class, "count": rows.len(), "properties": table_properties}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(values: &[J]) -> Option<Column> {
        column(&values.iter().map(|v| Some(v).filter(|v| !v.is_null())).collect::<Vec<_>>())
    }

    #[test]
    fn identifiers_are_valid_and_unique() {
        let mut used = HashSet::new();
        let ids = ["name:ja", "name_ja", "建物", "用途", "3d", "height"].map(|n| identifier(n, &mut used));
        assert_eq!(ids, ["name_ja", "name_ja_2", "property", "property_2", "_3d", "height"]);
    }

    #[test]
    fn columns_keep_every_value_and_mark_missing_ones() {
        assert_eq!(of(&[J::Null, J::Null]), None);
        assert_eq!(of(&[json!(true), json!(false)]), Some(Column::Bool(vec![true, false])));
        assert_eq!(of(&[json!(true), J::Null]), Some(Column::OptionalBool(vec![1, 2])));
        assert_eq!(of(&[json!(3.0), json!(-4)]), Some(Column::Int(vec![3, -4], None)));
        assert_eq!(of(&[json!(3), J::Null]), Some(Column::Int(vec![3, i32::MIN], Some(i32::MIN))));
        // The marker of a missing integer is a value here.
        assert_eq!(
            of(&[json!(i32::MIN), J::Null]),
            Some(Column::Double(vec![f64::from(i32::MIN), f64::MIN], Some(f64::MIN)))
        );
        assert_eq!(
            of(&[json!(f64::MIN), J::Null]),
            Some(Column::Double(vec![f64::MIN, f64::MIN.next_up()], Some(f64::MIN.next_up())))
        );
        assert_eq!(of(&[json!(u64::MAX), json!(1)]), Some(Column::Unsigned(vec![u64::MAX, 1])));
        let text = |rows: &[&str], none: Option<&str>| {
            Some(Column::Text(rows.iter().map(|s| (*s).into()).collect(), none.map(String::from)))
        };
        assert_eq!(of(&[json!(u64::MAX), J::Null]), text(&["18446744073709551615", ""], Some("")));
        assert_eq!(of(&[json!("駅"), J::Null]), text(&["駅", ""], Some("")));
        assert_eq!(of(&[json!(""), J::Null]), text(&["", "missing-0"], Some("missing-0")));
        assert_eq!(of(&[json!("a"), json!(1), json!({"b": [1]})]), text(&["a", "1", "{\"b\":[1]}"], None));
    }
}
