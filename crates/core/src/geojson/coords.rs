//! Geometry members without their JSON tree, which takes many times the memory of the coordinates.

use super::{Geom, J, Options, convert_line, project_position};
use serde_core::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::convert::Infallible;
use std::fmt;

/// A `coordinates` value of any shape. Readers are lenient, so this keeps whatever they can tell apart.
#[derive(Debug)]
pub(super) enum Coords {
    /// A value that is not an array, and its number if it is one.
    Scalar(Option<f64>),
    /// An array of scalars that starts with two numbers. The third is 0 unless it is a number.
    Position([f64; 3]),
    /// A nonempty array of positions.
    Line(Vec<[f64; 3]>),
    /// Any other array.
    List(Vec<Coords>),
}

impl Coords {
    /// `len` is the number of items if it is known.
    fn array<E>(len: usize, mut next: impl FnMut() -> Result<Option<Self>, E>) -> Result<Self, E> {
        // No reader looks at the scalars after the third.
        let mut head = [None; 3];
        let mut scalars = 0;
        let mut item = next()?;
        while let Some(Self::Scalar(n)) = item {
            if scalars < head.len() {
                head[scalars] = n;
                scalars += 1;
            }
            item = next()?;
        }
        if item.is_none()
            && let [Some(x), Some(y), z] = head
        {
            return Ok(Self::Position([x, y, z.unwrap_or(0.0)]));
        }
        let mut list: Vec<_> = head[..scalars].iter().map(|n| Self::Scalar(*n)).collect();
        let mut line = Vec::new();
        while let Some(value) = item {
            match value {
                Self::Position(p) if list.is_empty() => {
                    if line.is_empty() {
                        line.reserve_exact(len);
                    }
                    line.push(p);
                }
                other => {
                    list.extend(std::mem::take(&mut line).into_iter().map(Self::Position));
                    list.push(other);
                }
            }
            item = next()?;
        }
        Ok(if line.is_empty() { Self::List(list) } else { Self::Line(line) })
    }

    fn position(&self) -> Option<[f64; 3]> {
        match self {
            Self::Position(p) => Some(*p),
            Self::List(items) => match items[..] {
                [Self::Scalar(Some(x)), Self::Scalar(Some(y)), ref rest @ ..] => {
                    let z = if let Some(Self::Scalar(Some(z))) = rest.first() { *z } else { 0.0 };
                    Some([x, y, z])
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The items of an array of arrays. Those of a position or a line make no line or ring.
    fn into_list(self) -> Vec<Self> {
        if let Self::List(items) = self { items } else { Vec::new() }
    }

    /// `None` if it is not an array or an item is not a position.
    fn into_line(self) -> Option<Vec<[f64; 3]>> {
        match self {
            Self::Line(points) => Some(points),
            Self::List(items) => items.iter().map(Self::position).collect(),
            _ => None,
        }
    }

    fn into_lines(self, sq_tolerance: f64, polygon: bool, o: &Options) -> Vec<super::Slice> {
        let lines = self.into_list().into_iter();
        lines.filter_map(|l| convert_line(l.into_line()?, sq_tolerance, polygon, o)).collect()
    }

    fn valid(&self, depth: u8) -> bool {
        match self {
            _ if depth == 0 => self.position().is_some(),
            Self::Scalar(_) | Self::Position(_) => false,
            Self::Line(_) => depth == 1,
            Self::List(items) => items.iter().all(|v| v.valid(depth - 1)),
        }
    }
}

impl From<&J> for Coords {
    fn from(value: &J) -> Self {
        let J::Array(items) = value else { return Self::Scalar(value.as_f64()) };
        let mut rest = items.iter();
        let Ok(coords) = Self::array::<Infallible>(items.len(), || Ok(rest.next().map(Self::from)));
        coords
    }
}

impl<'de> Deserialize<'de> for Coords {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Coords;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("GeoJSON coordinates")
            }
            fn visit_unit<E>(self) -> Result<Coords, E> {
                Ok(Coords::Scalar(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Coords, E> {
                Ok(Coords::Scalar(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Coords, E> {
                Ok(Coords::Scalar(None))
            }
            fn visit_u64<E>(self, n: u64) -> Result<Coords, E> {
                Ok(Coords::Scalar(Some(n as f64)))
            }
            fn visit_i64<E>(self, n: i64) -> Result<Coords, E> {
                Ok(Coords::Scalar(Some(n as f64)))
            }
            fn visit_f64<E>(self, n: f64) -> Result<Coords, E> {
                Ok(Coords::Scalar(Some(n)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Coords, A::Error> {
                Coords::array(0, || seq.next_element())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Coords, A::Error> {
                // `IgnoredAny` would accept numbers out of range.
                while map.next_entry::<String, J>()?.is_some() {}
                Ok(Coords::Scalar(None))
            }
        }
        d.deserialize_any(Read)
    }
}

/// A geometry object, or any other value in its place.
#[derive(Debug)]
pub(super) enum Geometry {
    Coordinates { kind: Kind, coords: Coords },
    Collection(J),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Point,
    MultiPoint,
    LineString,
    MultiLineString,
    Polygon,
    MultiPolygon,
}

impl Geometry {
    pub(super) fn new(kind: &J, coords: impl FnOnce() -> Coords, geometries: impl FnOnce() -> J) -> Self {
        let kind = match kind.as_str() {
            Some("Point") => Kind::Point,
            Some("MultiPoint") => Kind::MultiPoint,
            Some("LineString") => Kind::LineString,
            Some("MultiLineString") => Kind::MultiLineString,
            Some("Polygon") => Kind::Polygon,
            Some("MultiPolygon") => Kind::MultiPolygon,
            Some("GeometryCollection") => return Self::Collection(geometries()),
            _ => return Self::Unknown,
        };
        Self::Coordinates { kind, coords: coords() }
    }

    pub(super) fn read(g: &J) -> Self {
        Self::new(&g["type"], || Coords::from(&g["coordinates"]), || g["geometries"].clone())
    }

    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Coordinates { kind, coords } => coords.valid(match kind {
                Kind::Point => 0,
                Kind::LineString | Kind::MultiPoint => 1,
                Kind::Polygon | Kind::MultiLineString => 2,
                Kind::MultiPolygon => 3,
            }),
            Self::Collection(items) => {
                items.as_array().is_some_and(|items| items.iter().all(|g| Self::read(g).valid()))
            }
            Self::Unknown => false,
        }
    }

    pub(super) fn convert(self, sq_tolerance: f64, o: &Options, depth: usize, emit: &mut impl FnMut(Geom)) {
        if depth > 1024 {
            return;
        }
        let (kind, coords) = match self {
            Self::Coordinates { kind, coords } => (kind, coords),
            Self::Collection(items) => {
                for g in items.as_array().into_iter().flatten() {
                    Self::read(g).convert(sq_tolerance, o, depth + 1, emit);
                }
                return;
            }
            Self::Unknown => return,
        };
        match &coords {
            Coords::Scalar(_) => return,
            Coords::List(items) if items.is_empty() => return,
            _ => {}
        }
        let project = |[x, y, _]: [f64; 3]| {
            let [x, y] = project_position([x, y], o.identity);
            [x, y, 0.0]
        };
        emit(match kind {
            Kind::Point => match coords.position() {
                Some([x, y, _]) => Geom::Point(project_position([x, y], o.identity)),
                None => Geom::Points(Vec::new()),
            },
            Kind::MultiPoint => Geom::Points(match coords {
                Coords::Line(points) => points.into_iter().map(project).collect(),
                other => other.into_list().iter().filter_map(Coords::position).map(project).collect(),
            }),
            Kind::LineString => {
                let line = coords.into_line().and_then(|l| convert_line(l, sq_tolerance, false, o));
                Geom::Lines(line.into_iter().collect())
            }
            Kind::MultiLineString if o.line_metrics => {
                coords.into_lines(sq_tolerance, false, o).into_iter().for_each(|l| emit(Geom::Lines(vec![l])));
                return;
            }
            Kind::MultiLineString => Geom::Lines(coords.into_lines(sq_tolerance, false, o)),
            Kind::Polygon => Geom::Polygons(vec![coords.into_lines(sq_tolerance, true, o)]),
            Kind::MultiPolygon => {
                let polygons = coords.into_list().into_iter().map(|p| p.into_lines(sq_tolerance, true, o));
                Geom::Polygons(polygons.filter(|p| !p.is_empty()).collect())
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    const KINDS: [&str; 7] =
        ["Point", "MultiPoint", "LineString", "MultiLineString", "Polygon", "MultiPolygon", "Other"];

    fn options(identity: bool, line_metrics: bool, elevated: bool) -> Options {
        Options {
            maxzoom: 8,
            buffer: 128.0,
            tolerance: 0.0,
            generate_id: false,
            promote_id: None,
            layer_promote_id: None,
            line_metrics,
            height_mode: if elevated { super::super::HeightMode::Ground } else { Default::default() },
            cluster: None,
            identity,
        }
    }

    /// The same rules on the JSON tree: an array is a position if its first two items are numbers, a line needs
    /// positions only, and everything else is left out.
    struct Tree<'a>(&'a Options);

    impl Tree<'_> {
        fn position(&self, v: &J) -> Option<[f64; 3]> {
            let [x, y] = project_position([v.get(0)?.as_f64()?, v.get(1)?.as_f64()?], self.0.identity);
            Some([x, y, v.get(2).and_then(J::as_f64).unwrap_or(0.0)])
        }

        fn line(&self, v: &J) -> Option<Vec<[f64; 3]>> {
            let mut line = v.as_array()?.iter().map(|p| self.position(p)).collect::<Option<Vec<_>>>()?;
            if self.0.height_mode == super::super::HeightMode::None {
                line.iter_mut().for_each(|p| p[2] = 0.0);
                line.first_mut()?[2] = 1.0;
                line.last_mut()?[2] = 1.0;
            }
            (!line.is_empty()).then_some(line)
        }

        fn lines(&self, v: &J) -> Vec<Vec<[f64; 3]>> {
            v.as_array().into_iter().flatten().filter_map(|l| self.line(l)).collect()
        }

        fn convert(&self, kind: &str, v: &J) -> Vec<String> {
            let Some(items) = v.as_array().filter(|v| !v.is_empty()) else { return Vec::new() };
            let flat = |[x, y, _]: [f64; 3]| [x, y, 0.0];
            match kind {
                "Point" => vec![match self.position(v) {
                    Some([x, y, _]) => format!("point {:?}", [x, y]),
                    None => "points []".into(),
                }],
                "MultiPoint" => {
                    let points: Vec<_> = items.iter().filter_map(|p| self.position(p)).map(flat).collect();
                    vec![format!("points {points:?}")]
                }
                "LineString" => vec![format!("lines {:?}", self.line(v).into_iter().collect::<Vec<_>>())],
                "MultiLineString" if self.0.line_metrics => {
                    self.lines(v).into_iter().map(|l| format!("lines {:?}", [l])).collect()
                }
                "MultiLineString" => vec![format!("lines {:?}", self.lines(v))],
                "Polygon" => vec![format!("polygons {:?}", [self.lines(v)])],
                "MultiPolygon" => {
                    let polygons: Vec<_> = items.iter().map(|p| self.lines(p)).filter(|p| !p.is_empty()).collect();
                    vec![format!("polygons {polygons:?}")]
                }
                _ => Vec::new(),
            }
        }

        fn valid(v: &J, depth: u8) -> bool {
            if depth == 0 {
                return v.get(0).is_some_and(J::is_number) && v.get(1).is_some_and(J::is_number);
            }
            v.as_array().is_some_and(|items| items.iter().all(|v| Self::valid(v, depth - 1)))
        }
    }

    fn converted(geometry: Geometry, o: &Options) -> Vec<String> {
        let mut out = Vec::new();
        let points = |lines: Vec<super::super::Slice>| lines.into_iter().map(|l| l.points).collect::<Vec<_>>();
        geometry.convert(0.0, o, 0, &mut |geom| {
            out.push(match geom {
                Geom::Point(p) => format!("point {p:?}"),
                Geom::Points(p) => format!("points {p:?}"),
                Geom::Lines(l) => format!("lines {:?}", points(l)),
                Geom::Polygons(p) => format!("polygons {:?}", p.into_iter().map(points).collect::<Vec<_>>()),
            });
        });
        out
    }

    fn coordinates() -> impl Strategy<Value = J> {
        let number = prop_oneof![(-180i32..180).prop_map(|n| json!(n)), (-85.0f64..85.0).prop_map(|n| json!(n))];
        let odd = prop_oneof![Just(J::Null), Just(json!("7")), Just(json!(true)), Just(json!({"a": [1, 2]}))];
        let scalar = prop_oneof![30 => number.clone(), 1 => odd];
        let position = prop_oneof![
            20 => prop::collection::vec(number, 2..4).prop_map(J::Array),
            1 => prop::collection::vec(scalar.clone(), 0..6).prop_map(J::Array),
        ];
        prop_oneof![12 => position, 1 => scalar]
            .prop_recursive(3, 40, 5, |inner| prop::collection::vec(inner, 0..5).prop_map(J::Array))
    }

    proptest! {
        #![proptest_config(crate::proptests::cases(2048))]

        #[test]
        fn coordinates_read_like_their_json_tree(
            coordinates in coordinates(),
            kind in prop::sample::select(&KINDS[..]),
            identity in any::<bool>(),
            line_metrics in any::<bool>(),
            elevated in any::<bool>(),
        ) {
            let o = options(identity, line_metrics, elevated);
            let expected = Tree(&o).convert(kind, &coordinates);
            let depth = [0, 1, 1, 2, 2, 3].get(KINDS.iter().position(|k| *k == kind).unwrap());
            let valid = depth.is_some_and(|d| Tree::valid(&coordinates, *d));
            let text = coordinates.to_string();
            let tree = Geometry::read(&json!({"type": kind, "coordinates": coordinates}));
            let streamed = Geometry::new(&json!(kind), || serde_json::from_str(&text).unwrap(), || J::Null);
            for geometry in [tree, streamed] {
                prop_assert_eq!(geometry.valid(), valid);
                prop_assert_eq!(&converted(geometry, &o), &expected);
            }
        }
    }

    /// Random values must not all end in the same answer.
    #[test]
    fn random_coordinates_reach_every_answer() {
        use proptest::{strategy::ValueTree, test_runner::TestRunner};
        let mut runner = TestRunner::deterministic();
        let o = options(false, false, false);
        for (kind, depth) in KINDS[..6].iter().zip([0, 1, 1, 2, 2, 3]) {
            let mut counts = [0; 3];
            for _ in 0..2000 {
                let value = coordinates().new_tree(&mut runner).unwrap().current();
                counts[0] += usize::from(Tree::valid(&value, depth));
                counts[1] += usize::from(!Tree::valid(&value, depth));
                let drawn = Tree(&o).convert(kind, &value).iter().any(|g| g.contains('.'));
                counts[2] += usize::from(drawn && !Tree::valid(&value, depth));
            }
            // A point and a line draw only if they are valid.
            let partial = !matches!(*kind, "Point" | "LineString");
            assert!(counts[0] > 20 && counts[1] > 20 && (counts[2] > 5) == partial, "{kind}: {counts:?}");
        }
    }

    #[test]
    fn numbers_out_of_range_are_errors_everywhere() {
        for text in ["[1e999,0]", "[[0,1],[2,3],{\"a\":1e999}]", "[1,2", "[1,2]]"] {
            assert!(serde_json::from_str::<Coords>(text).is_err(), "{text}");
            assert!(serde_json::from_str::<J>(text).is_err(), "{text}");
        }
    }
}
