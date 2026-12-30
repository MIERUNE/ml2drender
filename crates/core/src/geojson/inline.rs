//! Large inline point collections. Keep source metadata in the style document
//! and defer projection and ID assignment until all source options are known.
//! Any unsupported shape goes through the ordinary style parser.

use super::{
    GFeature, GeoJsonIndex, Geom, Options, Value, feature_id, feature_properties, project_position, with_bbox,
};
use crate::hash::HashMap;
use serde_core::de::{Deserialize, DeserializeSeed, Deserializer, Error as _, MapAccess, Visitor};
use serde_json::{Map, Value as J};
use std::fmt;

pub(crate) struct Points(Vec<Point>);

// Use the final row layout while reading so that projecting all the points
// in place needs no second allocation proportional to the source size.
struct Point(GFeature);

impl Points {
    pub(crate) fn build(self, options: Options) -> GeoJsonIndex {
        let len = self.0.len();
        let buffer = options.buffer / super::EXTENT;
        let mut outside = HashMap::default();
        let features = self
            .0
            .into_iter()
            .enumerate()
            .map(|(i, Point(point))| {
                let Geom::Point(xy) = point.geom else { unreachable!() };
                let xy = project_position(xy, options.identity);
                // Preserve the original key if wrapping drops this point from
                // the center world. Later updates can move it back into view.
                if !options.identity
                    && (xy[0] < -buffer || xy[0] >= 1. + buffer)
                    && let Some(key) = super::updates::point_key(&point, &options)
                {
                    outside.insert(i, key);
                }
                let id = feature_id(&point.props, i, &options, || point.id);
                with_bbox(i, id, Geom::Point(xy), point.props)
            })
            .collect();
        let mut index = GeoJsonIndex::from_features(features, options);
        index.enable_rows(len, |i, _| outside.get(&i).cloned());
        index
    }
}

pub(crate) fn parse(text: &str) -> Option<(J, HashMap<String, Points>)> {
    if text.len() < 64 * 1024 {
        return None;
    }
    let mut collections = text.match_indices("\"FeatureCollection\"");
    collections.next()?;
    // JSON arrays have no length prefix. With one collection, a bounded
    // estimate avoids holding both allocations as a large Vec grows in Wasm.
    // Only Serde decides which strings actually denote features.
    let hint = if collections.next().is_none() { text.matches("\"Feature\"").count().min(text.len() / 64) } else { 0 };
    let mut points = HashMap::default();
    let mut de = serde_json::Deserializer::from_str(text);
    let style = Document(Level::Style, &mut points, hint).deserialize(&mut de).ok()?;
    de.end().ok()?;
    Some((style, points))
}

enum Level<'a> {
    Style,
    Sources,
    Source(&'a str),
    Data(&'a str),
}

struct Document<'a>(Level<'a>, &'a mut HashMap<String, Points>, usize);

struct PointList(usize);

impl<'de> DeserializeSeed<'de> for PointList {
    type Value = Points;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Points, D::Error> {
        let mut points = Vec::new();
        points.try_reserve_exact(self.0).map_err(D::Error::custom)?;
        Vec::deserialize_in_place(de, &mut points)?;
        Ok(Points(points))
    }
}

impl<'de> DeserializeSeed<'de> for Document<'_> {
    type Value = J;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<J, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Document<'_> {
    type Value = J;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a style or source object")
    }

    fn visit_str<E: serde_core::de::Error>(self, s: &str) -> Result<J, E> {
        if matches!(self.0, Level::Data(_)) { Ok(J::String(s.to_owned())) } else { Err(E::custom("not a source")) }
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<J, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(A::Error::custom("duplicate field"));
            }
            let value = match (&self.0, key.as_str()) {
                (Level::Style, "sources") => map.next_value_seed(Document(Level::Sources, self.1, self.2))?,
                (Level::Sources, id) => map.next_value_seed(Document(Level::Source(id), self.1, self.2))?,
                (Level::Source(id), "data") => map.next_value_seed(Document(Level::Data(id), self.1, self.2))?,
                (Level::Data(id), "features") => {
                    // An escaped type string can hide a second collection
                    // from the estimate. Spend the document hint only once.
                    let hint = if self.1.is_empty() { self.2 } else { 0 };
                    self.1.insert((*id).to_owned(), map.next_value_seed(PointList(hint))?);
                    // The VM checks the declaration. The point visitor checks each row.
                    J::Array(Vec::new())
                }
                _ => map.next_value()?,
            };
            fields.insert(key, value);
        }
        let object = J::Object(fields);
        match self.0 {
            // A bare Feature or geometry stays intact in the style. Only a
            // collection whose rows we extracted needs the type check here.
            Level::Data(id) if self.1.contains_key(id) && object["type"] != "FeatureCollection" => {
                return Err(A::Error::custom("not a collection"));
            }
            Level::Source(id)
                if self.1.contains_key(id) && (object["type"] != "geojson" || object.get("filter").is_some()) =>
            {
                return Err(A::Error::custom("not an unfiltered source"));
            }
            _ => {}
        }
        Ok(object)
    }
}

impl<'de> Deserialize<'de> for Point {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        de.deserialize_map(Feature)
    }
}

struct Feature;
struct Geometry;

impl<'de> Visitor<'de> for Feature {
    type Value = Point;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a point feature")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Point, A::Error> {
        let (mut kind, mut id, mut properties, mut xy) = (None, J::Null, J::Null, None);
        while let Some(key) = map.next_key::<&str>()? {
            match key {
                "type" => kind = Some(map.next_value::<&str>()?),
                "id" => id = map.next_value()?,
                "properties" => properties = map.next_value()?,
                "geometry" => xy = Some(map.next_value_seed(Geometry)?),
                _ => {
                    map.next_value::<J>()?;
                }
            }
        }
        if kind != Some("Feature") || !(properties.is_null() || properties.is_object()) {
            return Err(A::Error::custom("not a feature"));
        }
        let xy = xy.ok_or_else(|| A::Error::missing_field("geometry"))?;
        let id = (!id.is_null()).then(|| Value::from_json(&id));
        Ok(Point(with_bbox(0, id, Geom::Point(xy), feature_properties(&properties))))
    }
}

impl<'de> DeserializeSeed<'de> for Geometry {
    type Value = [f64; 2];

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Self::Value, D::Error> {
        de.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Geometry {
    type Value = [f64; 2];

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a point geometry")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let (mut kind, mut xy) = (None, None);
        while let Some(key) = map.next_key::<&str>()? {
            match key {
                "type" => kind = Some(map.next_value::<&str>()?),
                "coordinates" => xy = Some(map.next_value()?),
                _ => {
                    map.next_value::<J>()?;
                }
            }
        }
        if kind != Some("Point") {
            return Err(A::Error::custom("not a point"));
        }
        xy.ok_or_else(|| A::Error::missing_field("coordinates"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompiledStyle, Renderer, View};
    use serde_json::json;

    fn style(features: J, options: J) -> String {
        let mut source = json!({"data":{"features":features,"type":"FeatureCollection"},"type":"geojson"});
        source.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
        let doc = json!({
            "version":8, "sources":{"s":source},
            "layers":[{"id":"l","type":"circle","source":"s","paint":{"circle-radius":4,
                "circle-color":["case",["==",["id"],7],"red","blue"]}}]
        });
        format!("{}{}", " ".repeat(65536), doc)
    }

    fn point(id: i32, x: f64) -> J {
        json!({"geometry":{"coordinates":[x,1.25],"type":"Point"}, "type":"Feature",
            "properties":{"n":id,"label":"点","other":[null,{"x":false}]},"id":id})
    }

    fn render(renderer: &mut Renderer) -> Vec<u8> {
        assert!(renderer.needs().is_empty());
        renderer.render_output(0).unwrap().as_bytes().to_vec()
    }

    #[test]
    fn inline_matches_tree_and_tracks_wrapped_and_hidden_rows() {
        for options in [json!({}), json!({"promoteId":"n"}), json!({"generateId":true}), json!({"cluster":true})] {
            let text = style(json!([point(7, 1.), point(8, 179.), point(9, 710.)]), options.clone());
            let (_, rows) = parse(&text).unwrap();
            assert_eq!(rows["s"].0.len(), 3);
            let tree = text.trim_start();
            assert!(parse(tree).is_none());
            let view = View::tile(0, 0, 0, 256);
            let mut a = Renderer::new_checked(&text, view).unwrap();
            let mut b = Renderer::new_checked(tree, view).unwrap();
            let pixels = render(&mut a);
            assert_eq!(pixels, render(&mut b));
            if options["cluster"] != true && options["generateId"] != true {
                let edit = json!([{"type":"update-geojson","id":"s","remove":[8],
                    "upsert":[point(7,30.),point(9,-40.)]}])
                .to_string();
                a.apply_layer_edits_json(&edit).unwrap();
                b.apply_layer_edits_json(&edit).unwrap();
                let edited = render(&mut a);
                assert_ne!(pixels, edited);
                assert_eq!(edited, render(&mut b));
            }
        }
    }

    #[test]
    fn mixed_sources_keep_their_own_options_and_identity_coordinates() {
        let collection = |x| json!({"type":"FeatureCollection","features":[point(7, x)]});
        let doc = json!({
            "version":8, "projection":{"type":"identity"},
            "sources":{
                "remote":{"type":"geojson","data":"test://points"},
                "first":{"type":"geojson","data":collection(-10.)},
                "second":{"data":collection(35.),"type":"geojson","generateId":true}
            },
            "layers":[{"id":"a","type":"circle","source":"first"},{"id":"b","type":"circle","source":"second"}]
        });
        let tree = doc.to_string();
        let text = format!("{}{}", " ".repeat(65536), tree);
        let (declarations, points) = parse(&text).unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(declarations["sources"]["remote"]["data"], "test://points");
        let draw = |s| {
            let mut renderer = Renderer::new(s, View::tile(0, 0, 0, 128)).unwrap();
            for need in renderer.needs() {
                renderer.provide(&need.url, None);
            }
            render(&mut renderer)
        };
        assert_eq!(draw(&text), draw(&tree));
    }

    #[test]
    fn separate_edits_do_not_disable_point_collection_loading() {
        let feature = point(73, 7.);
        let line = json!({"type":"LineString","coordinates":[[-40.,2.],[30.,4.]]});
        for data in [feature, line] {
            for first in [false, true] {
                let points = json!({"type":"geojson","data":{"type":"FeatureCollection","features":[point(7, -30.)]}});
                let edit = json!({"type":"geojson","data":data});
                let sources =
                    if first { json!({"edit":edit,"dots":points}) } else { json!({"dots":points,"edit":edit}) };
                let text = json!({
                    "version":8, "sources":sources,
                    "layers":[
                        {"id":"dots","source":"dots","type":"circle"},
                        {"id":"edit","source":"edit","type":if data["type"] == "Feature" { "circle" } else { "line" }}
                    ]
                })
                .to_string();
                let large = format!("{}{}", " ".repeat(65536), text);
                let (declaration, rows) = parse(&large).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows["dots"].0.len(), 1);
                assert_eq!(declaration["sources"]["edit"]["data"], data);
                let view = View::tile(0, 0, 0, 256);
                let mut a = Renderer::new_checked(&large, view).unwrap();
                let mut b = Renderer::new_checked(&text, view).unwrap();
                assert_eq!(render(&mut a), render(&mut b));
            }
        }
    }

    #[test]
    fn never_strip_features_from_non_collections() {
        let text = style(json!([point(7, 1.)]), json!({}));
        // The extra property keeps the fast parser eligible to try this document.
        let text = text.replace(
            r#""type":"FeatureCollection""#,
            r#""type":"Point","foreign":"FeatureCollection","coordinates":[0,1]"#,
        );
        assert!(parse(&text).is_none());
    }

    #[test]
    fn fallback_preserves_checked_and_lenient_behavior() {
        for feature in [
            json!({"type":"Feature","geometry":null}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,1,2]}}),
            json!({"type":"Feature","geometry":{"type":"LineString","coordinates":[[0,1],[2,3]]}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[]}}),
            json!({"type":"Feature","geometry":{"type":"Point","coordinates":[0,1]},"properties":42}),
            J::Null,
        ] {
            let text = style(json!([point(1, 1.), feature]), json!({}));
            assert!(parse(&text).is_none());
            let tree = text.trim_start();
            assert_eq!(
                CompiledStyle::validate(&text).map_err(|e| e.to_string()),
                CompiledStyle::validate(tree).map_err(|e| e.to_string())
            );
            let view = View::tile(0, 0, 0, 256);
            assert_eq!(
                render(&mut Renderer::new(&text, view).unwrap()),
                render(&mut Renderer::new(tree, view).unwrap())
            );
        }
        let filtered = style(json!([point(1, 1.)]), json!({"filter":["==",["get","n"],1]}));
        assert!(parse(&filtered).is_none());
        let text = style(json!([point(1, 1.)]), json!({}));
        assert!(parse(&text.replace("\"features\":", "\"features\":[],\"features\":")).is_none());
        assert!(CompiledStyle::validate(&(text + " false")).is_err());
    }
}
