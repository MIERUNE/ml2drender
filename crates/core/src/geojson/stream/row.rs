//! Decode inline rows without constructing the feature and geometry maps.
//! A point can go straight into the index. Other shapes use the same
//! coordinate and collection readers as a complete GeoJSON document.
use super::{Builder, J};
use crate::geojson::{
    self, Geom, GeometryRef, Value, feature_id, feature_properties, position, project_position, with_bbox,
};
use serde_core::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

pub(crate) struct Rows<'a> {
    pub builder: &'a mut Builder,
    pub keep: &'a mut dyn FnMut(&J, &J) -> bool,
    pub checked: bool,
}

impl<'de> DeserializeSeed<'de> for Rows<'_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Rows<'_> {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an array of features")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
        let mut valid = true;
        while let Some(row) = seq.next_element_seed(Object::Feature)? {
            let Fields { kind, id, properties, geometry } = row;
            let is_feature = kind == "Feature";
            // Validate every row, but number only the rows that pass the filter.
            if self.checked && (!is_feature || !(properties.is_null() || properties.is_object()) || !geometry.valid()) {
                valid = false;
            }
            if (self.keep)(&id, &properties) {
                self.builder.row(geometry, &id, &properties, is_feature);
            }
        }
        Ok(valid)
    }
}

impl Builder {
    fn row(&mut self, geometry: Shape, raw: &J, properties: &J, is_feature: bool) {
        let start = self.features.len();
        let o = &self.options;
        let row = self.row;
        let attributes = || {
            let props = feature_properties(properties);
            let id = feature_id(&props, row, o, || (!raw.is_null()).then(|| Value::from_json(raw)));
            (id, props)
        };
        match geometry {
            Shape::Missing | Shape::Null => {}
            Shape::Point(xy) => {
                let (id, props) = attributes();
                self.features.push(with_bbox(row, id, Geom::Point(project_position(xy, o.identity)), props));
            }
            Shape::Other { kind, data } => {
                let (id, props) = attributes();
                GeometryRef { kind: kind.as_str(), data: &data }.convert(self.tolerance, o, 0, &mut |geom| {
                    self.features.push(with_bbox(row, id.clone(), geom, props.clone()));
                });
            }
        }
        // Rows missing from the center world may still need an ID for edits.
        if self.editable {
            let b = o.buffer / geojson::EXTENT;
            if !self.features[start..].iter().any(|f| o.identity || (f.min_x >= -b && f.max_x < 1.0 + b)) {
                let key = is_feature.then(|| geojson::updates::raw_key(raw, properties, o)).flatten();
                self.candidates.push((row, key));
            }
        }
        self.row += 1;
    }
}

#[derive(Default)]
enum Shape {
    #[default]
    Missing,
    Null,
    Point([f64; 2]),
    Other {
        kind: J,
        data: J,
    },
}

impl Shape {
    fn valid(&self) -> bool {
        match self {
            Self::Missing => false,
            Self::Point(_) | Self::Null => true,
            Self::Other { kind, data } => GeometryRef { kind: kind.as_str(), data }.valid(),
        }
    }
}

#[derive(Default)]
struct Fields {
    kind: J,
    id: J,
    properties: J,
    geometry: Shape,
}

enum Object {
    Feature,
    Geometry,
}

impl<'de> DeserializeSeed<'de> for Object {
    type Value = Fields;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Fields, D::Error> {
        d.deserialize_any(self)
    }
}

// A null geometry is legal. Other non-objects produce no projected geometry
// in lenient mode and fail validation in checked mode.
impl<'de> Visitor<'de> for Object {
    type Value = Fields;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a feature or geometry")
    }

    fn visit_unit<E>(self) -> Result<Fields, E> {
        Ok(Fields { geometry: Shape::Null, ..Fields::default() })
    }
    fn visit_bool<E>(self, _: bool) -> Result<Fields, E> {
        Ok(Fields::default())
    }
    fn visit_str<E>(self, _: &str) -> Result<Fields, E> {
        Ok(Fields::default())
    }
    fn visit_u64<E>(self, _: u64) -> Result<Fields, E> {
        Ok(Fields::default())
    }
    fn visit_i64<E>(self, _: i64) -> Result<Fields, E> {
        Ok(Fields::default())
    }
    fn visit_f64<E>(self, _: f64) -> Result<Fields, E> {
        Ok(Fields::default())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Fields, A::Error> {
        while seq.next_element::<J>()?.is_some() {}
        Ok(Fields::default())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
        let mut fields = Fields::default();
        let mut coords = J::Null;
        let mut geometries = J::Null;
        while let Some(key) = map.next_key_seed(Key)? {
            match (&self, key) {
                (_, Field::Type) => fields.kind = map.next_value()?,
                (Self::Feature, Field::Id) => fields.id = map.next_value()?,
                (Self::Feature, Field::Properties) => fields.properties = map.next_value()?,
                (Self::Feature, Field::Geometry) => fields.geometry = map.next_value_seed(Self::Geometry)?.geometry,
                (Self::Geometry, Field::Coordinates) => coords = map.next_value()?,
                (Self::Geometry, Field::Geometries) => geometries = map.next_value()?,
                _ => {
                    map.next_value::<J>()?;
                }
            }
        }
        if matches!(self, Self::Geometry) {
            fields.geometry = if fields.kind == "Point"
                && let Some(xy) = position(&coords)
            {
                Shape::Point(xy)
            } else {
                let data = if fields.kind == "GeometryCollection" { geometries } else { coords };
                Shape::Other { kind: fields.kind.take(), data }
            };
        }
        Ok(fields)
    }
}

struct Key;

enum Field {
    Type,
    Id,
    Properties,
    Geometry,
    Coordinates,
    Geometries,
    Other,
}

impl<'de> DeserializeSeed<'de> for Key {
    type Value = Field;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Field, D::Error> {
        d.deserialize_identifier(self)
    }
}

impl Visitor<'_> for Key {
    type Value = Field;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a GeoJSON member name")
    }
    fn visit_str<E>(self, s: &str) -> Result<Field, E> {
        Ok(match s {
            "type" => Field::Type,
            "id" => Field::Id,
            "properties" => Field::Properties,
            "geometry" => Field::Geometry,
            "coordinates" => Field::Coordinates,
            "geometries" => Field::Geometries,
            _ => Field::Other,
        })
    }
}
