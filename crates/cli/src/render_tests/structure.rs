//! Replay untimed edits on an existing renderer using its style replacement path.
use serde_json::Value;
use std::path::{Component, Path};

pub(super) fn is_operation(name: &str) -> bool {
    matches!(name, "addSource" | "removeSource" | "addLayer" | "removeLayer" | "addImage" | "removeImage")
}

pub(super) fn document(style: &Value) -> Option<Value> {
    let ops = style["metadata"]["test"]["operations"].as_array()?;
    if !ops.iter().any(|op| op[0].as_str().is_some_and(is_operation)) {
        return None;
    }
    let mut doc = style.clone();
    doc["metadata"]["test"].as_object_mut()?.remove("operations");
    Some(doc)
}

pub(super) fn image_path(op: &Value) -> Option<&Path> {
    if op.get(3).is_some() || op[1].as_str()?.is_empty() {
        return None;
    }
    local_png(op[2].as_str()?)
}

pub(super) fn local_png(file: &str) -> Option<&Path> {
    let path = Path::new(file.strip_prefix("./").unwrap_or(file));
    (file.ends_with(".png") && path.components().all(|c| matches!(c, Component::Normal(_)))).then_some(path)
}

// Check every intermediate style, including layers removed again before the final wait.
pub(super) fn apply(doc: &mut Value, op: &Value) -> Result<(), String> {
    let parts = op.as_array().ok_or("expected an operation")?;
    match parts.as_slice() {
        [name, Value::String(id), source] if name == "addSource" && source["type"].is_string() => {
            let sources = doc["sources"].as_object_mut().ok_or("invalid sources")?;
            if sources.contains_key(id) {
                return Err(format!("duplicate source {id}"));
            }
            sources.insert(id.clone(), source.clone());
        }
        [name, Value::String(id)] if name == "removeSource" => {
            if doc["layers"].as_array().is_some_and(|ls| ls.iter().any(|layer| layer["source"] == id.as_str())) {
                return Err(format!("source {id} still in use"));
            }
            doc["sources"]
                .as_object_mut()
                .and_then(|m| m.shift_remove(id))
                .ok_or_else(|| format!("missing source {id}"))?;
        }
        [name, layer] if name == "addLayer" && layer["type"].is_string() => {
            let id = layer["id"].as_str().ok_or("missing layer ID")?;
            if let Some(source) = layer["source"].as_str()
                && doc["sources"].get(source).is_none()
            {
                return Err(format!("unknown source {source}"));
            }
            let layers = doc["layers"].as_array_mut().ok_or("invalid layers")?;
            if layers.iter().any(|l| l["id"] == id) {
                return Err(format!("duplicate layer {id}"));
            }
            layers.push(layer.clone());
        }
        [name, Value::String(id)] if name == "removeLayer" => {
            let layers = doc["layers"].as_array_mut().ok_or("invalid layers")?;
            let i = layers.iter().position(|l| l["id"] == id.as_str()).ok_or_else(|| format!("missing layer {id}"))?;
            layers.remove(i);
        }
        _ => return Err("unsupported source or layer edit".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transient_edits_change_the_document_and_enforce_dependencies() {
        let mut map = json!({"sources":{},"layers":[]});
        let start = map.clone();
        let add = json!(["addLayer", {"id":"f","type":"fill","source":"s"}]);
        let drop_source = json!(["removeSource", "s"]);
        assert!(apply(&mut map, &add).is_err());
        apply(&mut map, &json!(["addSource","s",{"type":"geojson","data":{}}])).unwrap();
        apply(&mut map, &add).unwrap();
        assert_eq!(map["layers"][0], add[1]);
        assert!(apply(&mut map, &add).is_err());
        assert!(apply(&mut map, &drop_source).is_err());
        apply(&mut map, &json!(["removeLayer", "f"])).unwrap();
        apply(&mut map, &drop_source).unwrap();
        assert_eq!(map, start);
    }

    #[test]
    fn guard_against_disallowed_intermediate_styles_and_image_paths() {
        let rules = json!({"layer_types":{"fill-extrusion":"3D"}});
        let skip = |ops: Value| {
            super::super::exclusion(
                &rules,
                &json!({"sources":{},"layers":[],
            "metadata":{"test":{"operations":ops}}}),
            )
            .is_some()
        };
        assert!(!skip(json!([["addLayer",{"type":"background","id":"a"}],["removeLayer","a"],["wait"]])));
        assert!(skip(json!([["addLayer",{"type":"fill-extrusion","id":"a"}],["removeLayer","a"]])));
        assert!(skip(json!([["addLayer",{"type":"background","id":"a"},"before"]])));
        assert!(skip(json!([["addImage", "a", "../img.png"]])));
        assert!(skip(json!([["addImage", "a", "/img.png"]])));
        assert!(skip(json!([["addImage","a","./img.png",{"sdf":true}]])));
        assert!(skip(json!([["addImage", "a", "./img.png"], ["wait", 1]])));
        assert!(skip(json!([["removeLayer", "a"], ["setFilter", "b", true]])));
    }
}
