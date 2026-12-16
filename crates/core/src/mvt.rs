//! Mapbox Vector Tile (protobuf) decoding and encoding.

use crate::expression::{Properties, TagTable, TagValue, Value};
use crate::pbf::Reader;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeomType {
    Unknown = 0,
    Point = 1,
    LineString = 2,
    Polygon = 3,
}

/// Keep numeric IDs inline. Share other GeoJSON values across tiles and clipped fragments.
#[derive(Debug, Clone)]
pub enum FeatureId {
    // Retain all 64 bits for export. Only style expressions use JS numbers.
    Mvt(u64),
    Number(f64),
    Other(Arc<Value>),
}

impl From<Value> for FeatureId {
    fn from(value: Value) -> Self {
        match value {
            Value::Number(x) => Self::Number(x),
            other => Self::Other(Arc::new(other)),
        }
    }
}

impl FeatureId {
    pub(crate) fn wire_id(&self) -> Option<u64> {
        match *self {
            Self::Mvt(id) => Some(id),
            Self::Number(n) if n >= 0.0 && n < u64::MAX as f64 && n.fract() == 0.0 => Some(n as u64),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Mvt(id) => Value::Number(*id as f64),
            Self::Number(n) => Value::Number(*n),
            Self::Other(v) => (**v).clone(),
        }
    }
}

/// A decoded feature in tile coordinates of its layer's extent. Rings/lines are explicit
/// (polygon rings closed by repeating the first point, like vector-tile-js).
#[derive(Debug, Clone)]
pub struct Feature {
    pub id: Option<FeatureId>,
    pub ty: GeomType,
    pub properties: Properties,
    pub geometry: Vec<Vec<[i32; 2]>>,
}

#[derive(Debug, Clone)]
pub struct Layer {
    pub name: String,
    pub extent: u32,
    pub features: Vec<Feature>,
}

/// Packed varints, into a reused buffer.
fn packed(data: &[u8], out: &mut Vec<u32>) -> Option<()> {
    let mut r = Reader { buf: data, pos: 0 };
    out.clear();
    while r.pos < data.len() {
        out.push(r.varint()? as u32);
    }
    Some(())
}

fn decode_value(data: &[u8]) -> Option<TagValue> {
    let mut r = Reader { buf: data, pos: 0 };
    let mut v = TagValue::Null;
    while let Some((f, w)) = r.field() {
        v = match (f, w) {
            (1, 2) => TagValue::String(std::str::from_utf8(r.bytes()?).ok()?.into()),
            (2, 5) => TagValue::Number(f32::from_le_bytes(r.fixed()?) as f64),
            (3, 1) => TagValue::Number(f64::from_le_bytes(r.fixed()?)),
            (4, 0) => TagValue::Number(r.varint()? as i64 as f64),
            (5, 0) => TagValue::Number(r.varint()? as f64),
            (6, 0) => {
                let n = r.varint()?;
                TagValue::Number(((n >> 1) as i64 ^ -((n & 1) as i64)) as f64)
            }
            (7, 0) => TagValue::Bool(r.varint()? != 0),
            _ => {
                r.skip(w)?;
                continue;
            }
        };
    }
    Some(v)
}

fn decode_geometry(cmds: &[u32]) -> Vec<Vec<[i32; 2]>> {
    let mut lines: Vec<Vec<[i32; 2]>> = Vec::new();
    let mut line: Option<Vec<[i32; 2]>> = None;
    let (mut x, mut y) = (0i32, 0i32);
    let mut i = 0;
    let zz = |v: u32| ((v >> 1) as i32) ^ -((v & 1) as i32);
    while i < cmds.len() {
        let cmd = cmds[i] & 7;
        let count = cmds[i] >> 3;
        i += 1;
        match cmd {
            1 | 2 => {
                for _ in 0..count {
                    let (Some(&dx), Some(&dy)) = (cmds.get(i), cmds.get(i + 1)) else { return lines };
                    i += 2;
                    x += zz(dx);
                    y += zz(dy);
                    if cmd == 1 {
                        lines.extend(line.take());
                        // Sized for the LineTo (and ClosePath) that usually follow: growing by
                        // doubling would leave up to half of each ring unused.
                        let mut n = 1;
                        if let Some(&next) = cmds.get(i)
                            && next & 7 == 2
                        {
                            n += (next >> 3) as usize;
                            let close = i + 1 + 2 * (next >> 3) as usize;
                            n += cmds.get(close).is_some_and(|&c| c & 7 == 7) as usize;
                        }
                        line = Some(Vec::with_capacity(n));
                    }
                    line.get_or_insert_with(Vec::new).push([x, y]);
                }
            }
            7 => {
                if let Some(l) = line.as_mut()
                    && let Some(&first) = l.first()
                {
                    l.push(first);
                }
            }
            _ => return lines,
        }
    }
    lines.extend(line);
    lines
}

fn layer_name(data: &[u8]) -> Option<&[u8]> {
    let mut r = Reader { buf: data, pos: 0 };
    while let Some((f, w)) = r.field() {
        if (f, w) == (1, 2) {
            return r.bytes();
        }
        r.skip(w)?;
    }
    Some(&[])
}

fn decode_layer(data: &[u8]) -> Option<Layer> {
    let mut r = Reader { buf: data, pos: 0 };
    let mut name = String::new();
    let mut extent = 4096;
    let (mut keys, mut values, mut layer_tags) = (Vec::new(), Vec::new(), Vec::new());
    let mut raw_features: Vec<&[u8]> = Vec::new();
    while let Some((f, w)) = r.field() {
        match (f, w) {
            (1, 2) => name = String::from_utf8_lossy(r.bytes()?).into_owned(),
            (2, 2) => raw_features.push(r.bytes()?),
            (3, 2) => keys.push(String::from_utf8_lossy(r.bytes()?).into()),
            (4, 2) => values.push(decode_value(r.bytes()?)?),
            (5, 0) => extent = r.varint()? as u32,
            _ => r.skip(w)?,
        }
    }
    let mut decoded = Vec::with_capacity(raw_features.len());
    let (mut tags, mut geom) = (Vec::new(), Vec::new());
    for fd in raw_features {
        let mut r = Reader { buf: fd, pos: 0 };
        let (mut id, mut ty) = (None, GeomType::Unknown);
        tags.clear();
        geom.clear();
        while let Some((f, w)) = r.field() {
            match (f, w) {
                (1, 0) => id = Some(FeatureId::Mvt(r.varint()?)),
                (2, 2) => packed(r.bytes()?, &mut tags)?,
                (3, 0) => {
                    ty = match r.varint()? {
                        1 => GeomType::Point,
                        2 => GeomType::LineString,
                        3 => GeomType::Polygon,
                        _ => GeomType::Unknown,
                    }
                }
                (4, 2) => packed(r.bytes()?, &mut geom)?,
                _ => r.skip(w)?,
            }
        }
        let start = layer_tags.len() as u32;
        layer_tags.extend_from_slice(&tags[..tags.len() & !1]);
        decoded.push((id, ty, start, layer_tags.len() as u32, decode_geometry(&geom)));
    }
    layer_tags.shrink_to_fit();
    let table = Arc::new(TagTable::from_tags(keys, values, layer_tags));
    let features = decoded
        .into_iter()
        .map(|(id, ty, start, end, geometry)| Feature {
            id,
            ty,
            properties: Properties::tags(table.clone(), start..end),
            geometry,
        })
        .collect();
    Some(Layer { name, extent, features })
}

/// Decode a (possibly gzip/zlib-compressed) vector tile, keeping only the layers whose name
/// passes `keep` (the others are skipped undecoded).
pub fn decode(data: &[u8], keep: impl Fn(&[u8]) -> bool) -> Option<Vec<Layer>> {
    let inflated;
    let data = if data.starts_with(&[0x1f, 0x8b]) {
        inflated = inflate_gzip(data)?;
        &inflated[..]
    } else {
        data
    };
    let mut r = Reader { buf: data, pos: 0 };
    let mut layers = Vec::new();
    while let Some((f, w)) = r.field() {
        if (f, w) == (3, 2) {
            let bytes = r.bytes()?;
            if keep(layer_name(bytes)?) {
                layers.push(decode_layer(bytes)?);
            }
        } else {
            r.skip(w)?;
        }
    }
    Some(layers)
}

fn inflate_gzip(data: &[u8]) -> Option<Vec<u8>> {
    // Header: magic(2) method(1) flags(1) mtime(4) xfl(1) os(1), then optional fields.
    let flags = *data.get(3)?;
    let mut pos = 10;
    if flags & 4 != 0 {
        let len = u16::from_le_bytes([*data.get(pos)?, *data.get(pos + 1)?]) as usize;
        pos += 2 + len;
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            pos += data.get(pos..)?.iter().position(|&b| b == 0)? + 1;
        }
    }
    if flags & 2 != 0 {
        pos += 2;
    }
    miniz_oxide::inflate::decompress_to_vec(data.get(pos..)?).ok()
}

/// A path can be rejected before allocating its transformed coordinates if all
/// vertices are outside the same edge. Points on the clip boundary are included.
fn may_intersect(path: &[[i32; 2]], scale: f64, ox: f64, oy: f64, lo: f64, hi: f64) -> bool {
    let mut outside = 0b1111;
    for &[x, y] in path {
        let x = x as f64 * scale - ox;
        let y = y as f64 * scale - oy;
        outside &= (x < lo) as u8 | ((x > hi) as u8) << 1 | ((y < lo) as u8) << 2 | ((y > hi) as u8) << 3;
        if outside == 0 {
            return true;
        }
    }
    false
}

/// MapLibre's overzoom slicing (`sliceVectorTileLayer`): a child tile below the source's
/// maxzoom is cut out of the parent tile, rescaled to the same extent and clipped with a buffer.
/// The buckets read these float coordinates (not the re-encoded MVT, which only feeds queries),
/// so they are rounded as `loadGeometry` does, at EXTENT to keep the precision of that rounding.
/// With `points` (a tile view, see `View::tiled`), points keep a buffer of a whole tile: point labels reaching
/// into the tile from its neighbors are placed from it.
pub fn slice_layer(layer: &Layer, parent: crate::tile::TileId, target: crate::tile::TileId, points: bool) -> Layer {
    const EXTENT: f64 = 8192.0;
    let extent = layer.extent as f64;
    let scale = (1u64 << (target.z - parent.z)) as f64;
    let ox = (target.x as f64 - parent.x as f64 * scale) * extent;
    let oy = (target.y as f64 - parent.y as f64 * scale) * extent;
    let buffer = 128f64.max((128.0 * extent / 4096.0).round());
    let (lo, hi) = (-buffer, extent + buffer);
    let to_extent = EXTENT / extent;
    let mut features = Vec::new();
    for f in &layer.features {
        let (lo, hi) = if points && f.ty == GeomType::Point { (-extent, 2.0 * extent) } else { (lo, hi) };
        let geom: Vec<Vec<[f64; 2]>> = f
            .geometry
            .iter()
            .filter(|path| may_intersect(path, scale, ox, oy, lo, hi))
            .map(|r| r.iter().map(|p| [p[0] as f64 * scale - ox, p[1] as f64 * scale - oy]).collect())
            .collect();
        if geom.is_empty() {
            continue;
        }
        let clipped = clip_axis(&clip_axis(&geom, f.ty, lo, hi, 0), f.ty, lo, hi, 1);
        if clipped.is_empty() {
            continue;
        }
        let round = |v: f64| crate::expression::js::round(v * to_extent) as i32;
        features.push(Feature {
            id: f.id.clone(),
            ty: f.ty,
            properties: f.properties.clone(),
            geometry: clipped.iter().map(|r| r.iter().map(|p| [round(p[0]), round(p[1])]).collect()).collect(),
        });
    }
    Layer { name: layer.name.clone(), extent: EXTENT as u32, features }
}

/// `clipGeometryOnAxis` (symbol/clip_line.ts).
pub(crate) fn clip_axis(geom: &[Vec<[f64; 2]>], ty: GeomType, start: f64, end: f64, axis: usize) -> Vec<Vec<[f64; 2]>> {
    let mut out = Vec::new();
    match ty {
        GeomType::Point => {
            for p in geom.iter().flatten() {
                if p[axis] >= start && p[axis] <= end {
                    out.push(vec![*p]);
                }
            }
        }
        GeomType::LineString | GeomType::Polygon => {
            let is_polygon = ty == GeomType::Polygon;
            let at = |p: [f64; 2], q: [f64; 2], v: f64| -> [f64; 2] {
                let t = (v - p[axis]) / (q[axis] - p[axis]);
                if axis == 0 { [v, p[1] + (q[1] - p[1]) * t] } else { [p[0] + (q[0] - p[0]) * t, v] }
            };
            for line in geom {
                let mut slice: Vec<[f64; 2]> = Vec::new();
                for w in line.windows(2) {
                    let (p1, p2) = (w[0], w[1]);
                    let (a, b) = (p1[axis], p2[axis]);
                    let mut exited = false;
                    if a < start {
                        if b >= start {
                            slice.push(at(p1, p2, start));
                        }
                    } else if a > end {
                        if b <= end {
                            slice.push(at(p1, p2, end));
                        }
                    } else {
                        slice.push(p1);
                    }
                    if b < start && a >= start {
                        slice.push(at(p1, p2, start));
                        exited = true;
                    }
                    if b > end && a <= end {
                        slice.push(at(p1, p2, end));
                        exited = true;
                    }
                    if !is_polygon && exited {
                        out.push(std::mem::take(&mut slice));
                    }
                }
                if let Some(&last) = line.last()
                    && last[axis] >= start
                    && last[axis] <= end
                {
                    slice.push(last);
                }
                if is_polygon && !slice.is_empty() && slice[0] != slice[slice.len() - 1] {
                    slice.push(slice[0]);
                }
                if !slice.is_empty() {
                    out.push(slice);
                }
            }
        }
        GeomType::Unknown => {}
    }
    out
}

/// Encodes `layers` as a vector tile (MVT 2), geometry as `decode` returns it. Like vt-pbf,
/// null properties are left out and arrays/objects written as JSON strings. Repeated points are
/// dropped, then lines under 2 points, rings under 3 and layers without features.
pub fn encode(layers: &[Layer]) -> Vec<u8> {
    let mut tile = Vec::new();
    for l in layers {
        let mut out = Vec::new();
        let (mut keys, mut key_ids) = (Vec::new(), crate::hash::HashMap::<Arc<str>, u32>::default());
        let (mut values, mut value_ids) = (Vec::new(), crate::hash::HashMap::<Vec<u8>, u32>::default());
        for f in &l.features {
            let geom = encode_geometry(&f.geometry, f.ty);
            if geom.is_empty() {
                continue;
            }
            let mut tags = Vec::new();
            for (k, v) in f.properties.to_object().iter() {
                let Some(v) = encode_value(v) else { continue };
                tags.push(*key_ids.entry(k.clone()).or_insert_with(|| {
                    keys.push(k.clone());
                    keys.len() as u32 - 1
                }));
                tags.push(*value_ids.entry(v).or_insert_with_key(|v| {
                    values.push(v.clone());
                    values.len() as u32 - 1
                }));
            }
            let mut feature = Vec::new();
            if let Some(id) = f.id.as_ref().and_then(FeatureId::wire_id) {
                put_varint(&mut feature, 1 << 3, id);
            }
            put_packed(&mut feature, 2, &tags);
            put_varint(&mut feature, 3 << 3, f.ty as u64);
            put_packed(&mut feature, 4, &geom);
            put_bytes(&mut out, 2, &feature);
        }
        if out.is_empty() {
            continue;
        }
        put_varint(&mut out, 15 << 3, 2);
        put_bytes(&mut out, 1, l.name.as_bytes());
        for k in &keys {
            put_bytes(&mut out, 3, k.as_bytes());
        }
        for v in &values {
            put_bytes(&mut out, 4, v);
        }
        put_varint(&mut out, 5 << 3, l.extent as u64);
        put_bytes(&mut tile, 3, &out);
    }
    tile
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A varint field; `key` is `field << 3` (wire type 0).
fn put_varint(out: &mut Vec<u8>, key: u64, v: u64) {
    varint(out, key);
    varint(out, v);
}

fn put_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    varint(out, field << 3 | 2);
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_packed(out: &mut Vec<u8>, field: u64, vs: &[u32]) {
    let mut b = Vec::with_capacity(vs.len());
    for &v in vs {
        varint(&mut b, v as u64);
    }
    put_bytes(out, field, &b);
}

fn encode_value(v: &Value) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match v {
        Value::Null => return None,
        Value::Bool(b) => put_varint(&mut out, 7 << 3, *b as u64),
        Value::String(s) => put_bytes(&mut out, 1, s.as_bytes()),
        &Value::Number(n) if n.fract() == 0.0 && n.abs() < 9.2e18 => match n >= 0.0 {
            true => put_varint(&mut out, 5 << 3, n as u64),
            false => put_varint(&mut out, 6 << 3, ((n as i64) << 1 ^ (n as i64) >> 63) as u64),
        },
        Value::Number(n) => {
            out.push(3 << 3 | 1);
            out.extend_from_slice(&n.to_le_bytes());
        }
        v => put_bytes(&mut out, 1, v.to_json().to_string().as_bytes()),
    }
    Some(out)
}

fn encode_geometry(geom: &[Vec<[i32; 2]>], ty: GeomType) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cursor = [0i32; 2];
    let mut to = |out: &mut Vec<u32>, p: [i32; 2]| {
        for k in 0..2 {
            let d = p[k].wrapping_sub(cursor[k]);
            out.push(((d << 1) ^ (d >> 31)) as u32);
        }
        cursor = p;
    };
    if ty == GeomType::Point {
        let points: Vec<[i32; 2]> = geom.iter().flatten().copied().collect();
        if !points.is_empty() {
            out.push(1 | (points.len() as u32) << 3);
            points.into_iter().for_each(|p| to(&mut out, p));
        }
        return out;
    }
    let polygon = ty == GeomType::Polygon;
    for ring in geom {
        let mut pts = ring.clone();
        pts.dedup();
        if polygon && pts.len() > 1 && pts[0] == pts[pts.len() - 1] {
            pts.pop();
        }
        if pts.len() < if polygon { 3 } else { 2 } {
            continue;
        }
        out.push(1 | 1 << 3);
        to(&mut out, pts[0]);
        out.push(2 | ((pts.len() - 1) as u32) << 3);
        pts[1..].iter().for_each(|&p| to(&mut out, p));
        if polygon {
            out.push(7 | 1 << 3);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expression::Object;

    #[test]
    fn overzoom_keeps_crossings_clip_edges_and_tile_label_buffer() {
        use crate::tile::TileId;
        let parent = TileId { z: 0, x: 0, y: 0 };
        let child = TileId { z: 1, x: 1, y: 0 };
        // In the parent's coordinates this child's clip is [1984,4160] × [-64,2112].
        // No vertex of the crossing line or surrounding polygon is inside.
        let feature = |ty, geometry| Feature { id: None, ty, properties: Properties::default(), geometry };
        let layer = Layer {
            name: "l".into(),
            extent: 4096,
            features: vec![
                feature(GeomType::LineString, vec![vec![[0, 50], [10, 100]], vec![[1000, 100], [5000, 100]]]),
                feature(GeomType::Polygon, vec![vec![[0, -100], [5000, -100], [5000, 3000], [0, 3000], [0, -100]]]),
                feature(GeomType::Point, vec![vec![[1984, -64]], vec![[4160, 2112]], vec![[0, 0]], vec![[-1, 0]]]),
            ],
        };
        let camera = slice_layer(&layer, parent, child, false);
        assert_eq!(camera.features.len(), 3);
        assert_eq!(camera.features[0].geometry, vec![vec![[-256, 400], [8448, 400]]]);
        assert_eq!(camera.features[1].geometry[0].len(), 5);
        assert_eq!(camera.features[2].geometry, vec![vec![[-256, -256]], vec![[8448, 8448]]]);
        let tiled = slice_layer(&layer, parent, child, true);
        assert_eq!(tiled.features[0].geometry, camera.features[0].geometry);
        assert_eq!(tiled.features[2].geometry, vec![vec![[-256, -256]], vec![[8448, 8448]], vec![[-8192, 0]]]);
    }

    #[test]
    fn ids_preserve_wire_precision_and_expression_types() {
        let ids = [0, (1 << 53) + 1, u64::MAX];
        let layer = Layer {
            name: "ids".into(),
            extent: 4096,
            features: ids
                .into_iter()
                .map(|id| Feature {
                    id: Some(FeatureId::Mvt(id)),
                    ty: GeomType::Point,
                    properties: Properties::default(),
                    geometry: vec![vec![[1, 2]]],
                })
                .collect(),
        };
        let decoded = decode(&encode(&[layer]), |_| true).unwrap();
        for (f, expected) in decoded[0].features.iter().zip(ids) {
            let id = f.id.as_ref().unwrap();
            assert_eq!(id.wire_id(), Some(expected));
            assert!(matches!(id.to_value(), Value::Number(n) if n == expected as f64));
        }
        assert_eq!(decoded[0].features.len(), ids.len());
        let text = FeatureId::from(Value::from("007"));
        assert!(matches!(text.to_value(), Value::String(s) if &*s == "007"));
        assert_eq!(text.wire_id(), None);
        for x in [-1., 0.5, f64::NAN, f64::INFINITY, u64::MAX as f64] {
            assert_eq!(FeatureId::Number(x).wire_id(), None);
        }
    }

    #[test]
    fn encode_roundtrips_through_decode() {
        let mut props = Object::default();
        props.insert("name".into(), Value::String("a".into()));
        props.insert("n".into(), Value::Number(-3.0));
        props.insert("f".into(), Value::Number(1.5));
        props.insert("skip".into(), Value::Null);
        let feature = |ty, geometry| Feature {
            id: Some(FeatureId::Number(7.0)),
            ty,
            properties: Properties::Object(Arc::new(props.clone())),
            geometry,
        };
        let layer = Layer {
            name: "l".into(),
            extent: 4096,
            features: vec![
                feature(GeomType::Point, vec![vec![[1, 2]], vec![[-5, 6]]]),
                feature(GeomType::LineString, vec![vec![[0, 0], [0, 0], [10, 10]], vec![[3, 3]]]),
                feature(GeomType::Polygon, vec![vec![[0, 0], [10, 0], [10, 10], [0, 0]]]),
            ],
        };
        let decoded = decode(&encode(&[layer]), |_| true).unwrap();
        let l = &decoded[0];
        assert_eq!((l.name.as_str(), l.extent, l.features.len()), ("l", 4096, 3));
        assert_eq!(l.features[0].geometry, vec![vec![[1, 2]], vec![[-5, 6]]]);
        assert_eq!(l.features[1].geometry, vec![vec![[0, 0], [10, 10]]]);
        assert_eq!(l.features[2].geometry, vec![vec![[0, 0], [10, 0], [10, 10], [0, 0]]]);
        let p = &l.features[2].properties;
        assert!(matches!(p.get("name").map(|v| v.to_value()), Some(Value::String(s)) if &*s == "a"));
        assert!(matches!(p.get("n").map(|v| v.to_value()), Some(Value::Number(-3.0))));
        assert!(matches!(p.get("f").map(|v| v.to_value()), Some(Value::Number(1.5))));
        assert!(p.get("skip").is_none());
        assert!(matches!(l.features[0].id, Some(FeatureId::Mvt(7))));
    }
}
