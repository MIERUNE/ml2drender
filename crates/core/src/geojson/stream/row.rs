//! Decode features without constructing their JSON trees.
use super::{Builder, J};
use crate::geojson::coords::{Coords, Geometry};
use crate::geojson::{self, Value, feature_id, with_bbox};
use serde_core::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// Adds the features whose ID and properties the filter accepts to the builder. Returns whether
/// all rows are valid features, or true if they are not `checked`.
pub(crate) struct Rows<'a, 'b> {
    pub builder: Option<(&'a mut Builder, &'a mut (dyn FnMut(&J, &J) -> bool + 'b))>,
    pub checked: bool,
}

impl<'de> DeserializeSeed<'de> for Rows<'_, '_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Rows<'_, '_> {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an array of features")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<bool, A::Error> {
        let mut valid = true;
        while let Some(row) = seq.next_element_seed(Object)? {
            let row = row.unwrap_or_default();
            // Validate every row, but number only the rows that pass the filter.
            valid &= !self.checked || row.valid_feature();
            if let Some((builder, keep)) = &mut self.builder
                && keep(&row.id, &row.properties)
            {
                let is_feature = row.kind == "Feature";
                builder.row(row.geometry, &row.id, &row.properties, is_feature);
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
        if let Shape::Some(geometry) = geometry {
            let props = self.names.properties(properties);
            let id = feature_id(&props, row, o, || (!raw.is_null()).then(|| Value::from_json(raw)));
            geometry.convert(self.tolerance, o, 0, &mut |geom| {
                self.features.push(with_bbox(row, id.clone(), geom, props.clone()));
            });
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
    /// A feature without a location.
    Null,
    Some(Geometry),
}

/// The members of a feature, a geometry or a whole document that have a meaning in one of them.
#[derive(Default)]
pub(super) struct Members {
    pub kind: J,
    id: J,
    properties: J,
    geometry: Shape,
    coordinates: Option<Coords>,
    geometries: J,
}

impl Members {
    pub(super) fn read<'de, A: MapAccess<'de>>(&mut self, key: Field, map: &mut A) -> Result<(), A::Error> {
        match key {
            Field::Type => self.kind = map.next_value()?,
            Field::Id => self.id = map.next_value()?,
            Field::Properties => self.properties = map.next_value()?,
            Field::Geometry => self.geometry = map.next_value_seed(Object)?.map_or(Shape::Null, Self::into_shape),
            Field::Coordinates => self.coordinates = Some(map.next_value()?),
            Field::Geometries => self.geometries = map.next_value()?,
            // `IgnoredAny` would accept numbers out of range.
            Field::Features | Field::Other => drop(map.next_value::<J>()?),
        }
        Ok(())
    }

    /// Read as a geometry.
    fn into_shape(self) -> Shape {
        let coordinates = self.coordinates.unwrap_or(Coords::Scalar(None));
        Shape::Some(Geometry::new(&self.kind, || coordinates, || self.geometries))
    }

    fn valid_feature(&self) -> bool {
        self.kind == "Feature"
            && (self.properties.is_null() || self.properties.is_object())
            && match &self.geometry {
                Shape::Missing => false,
                Shape::Null => true,
                Shape::Some(geometry) => geometry.valid(),
            }
    }

    /// Add a document that is a single feature or geometry.
    pub(super) fn add_to(self, builder: &mut Builder) {
        if self.kind == "Feature" {
            builder.row(self.geometry, &self.id, &self.properties, true);
        } else {
            builder.row(self.into_shape(), &J::Null, &J::Null, false);
        }
    }
}

/// An object, or nothing for null. Other values have no members.
struct Object;

impl<'de> DeserializeSeed<'de> for Object {
    type Value = Option<Members>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Option<Members>, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Object {
    type Value = Option<Members>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a feature or geometry")
    }

    fn visit_unit<E>(self) -> Result<Option<Members>, E> {
        Ok(None)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Option<Members>, E> {
        Ok(Some(Members::default()))
    }
    fn visit_str<E>(self, _: &str) -> Result<Option<Members>, E> {
        Ok(Some(Members::default()))
    }
    fn visit_u64<E>(self, _: u64) -> Result<Option<Members>, E> {
        Ok(Some(Members::default()))
    }
    fn visit_i64<E>(self, _: i64) -> Result<Option<Members>, E> {
        Ok(Some(Members::default()))
    }
    fn visit_f64<E>(self, _: f64) -> Result<Option<Members>, E> {
        Ok(Some(Members::default()))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Option<Members>, A::Error> {
        while seq.next_element::<J>()?.is_some() {}
        Ok(Some(Members::default()))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<Members>, A::Error> {
        let mut members = Members::default();
        while let Some(key) = map.next_key_seed(Key)? {
            members.read(key, &mut map)?;
        }
        Ok(Some(members))
    }
}

pub(super) struct Key;

pub(super) enum Field {
    Type,
    Id,
    Properties,
    Geometry,
    Coordinates,
    Geometries,
    Features,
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
            "features" => Field::Features,
            _ => Field::Other,
        })
    }
}
