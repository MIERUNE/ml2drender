//! Mapbox Vector Tile (protobuf) decoding and encoding.

use crate::expression::{Properties, PropertyRef, TagTable, TagValue, Value, analysis::PropertyKeys};
use crate::hash::IndexSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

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

    /// Key used by `feature-state` lookups (`String(id)` in MapLibre GL JS), keeping full 64-bit
    /// integer precision for MVT IDs and exact string IDs for promoted properties.
    pub(crate) fn state_key(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Mvt(id) => std::borrow::Cow::Owned(id.to_string()),
            Self::Number(n) => std::borrow::Cow::Owned(crate::expression::js::number_to_string(*n)),
            Self::Other(v) => match v.as_ref() {
                Value::String(s) => std::borrow::Cow::Borrowed(s),
                other => std::borrow::Cow::Owned(other.to_js_string()),
            },
        }
    }
}

/// Geometry stays in layer coordinates. Iterating a feature expands packed
/// paths on demand and closes polygon rings by repeating their first point.
#[derive(Debug, Clone)]
pub struct Feature {
    pub id: Option<FeatureId>,
    pub ty: GeomType,
    pub properties: Properties,
    pub geometry: Geometry,
}

impl Feature {
    /// What an edit leaves in place of a feature that is gone, so that the others keep their index.
    pub(crate) fn vacant() -> Self {
        Self {
            id: None,
            ty: GeomType::Unknown,
            properties: Default::default(),
            geometry: Geometry::Ready(Default::default()),
        }
    }

    pub(crate) fn is_vacant(&self) -> bool {
        self.ty == GeomType::Unknown && matches!(&self.geometry, Geometry::Ready(paths) if paths.points.is_empty())
    }
}

#[derive(Debug, Clone)]
pub struct Layer {
    pub name: String,
    pub extent: u32,
    pub features: Vec<Feature>,
}

/// Shared by the tile cache, its overzoom children and query snapshots.
/// Count fixed storage once. Packed geometry can grow after the first draw.
#[derive(Clone, Default)]
pub(crate) struct CachedLayers {
    layers: Vec<Layer>,
    usage: OnceLock<(usize, Vec<Arc<LayerCommands>>)>,
}

impl From<Vec<Layer>> for CachedLayers {
    fn from(layers: Vec<Layer>) -> Self {
        Self { layers, usage: OnceLock::new() }
    }
}

impl std::ops::Deref for CachedLayers {
    type Target = [Layer];
    fn deref(&self) -> &[Layer] {
        &self.layers
    }
}

impl CachedLayers {
    pub(crate) fn layers_mut(&mut self) -> &mut [Layer] {
        self.usage.take();
        &mut self.layers
    }

    pub(crate) fn first_mut(&mut self) -> Option<&mut Layer> {
        self.usage.take();
        self.layers.first_mut()
    }

    pub(crate) fn bytes(&self) -> usize {
        let (base, packed) = self.usage.get_or_init(|| {
            let mut total = crate::vec_bytes(&self.layers);
            let mut packed = Vec::new();
            for layer in &self.layers {
                total += layer.owned_bytes();
                // A decoded MVT layer shares a single dictionary and command
                // buffer. GeoJSON properties belong to the source index.
                if let Some(Feature { properties: Properties::Tags(tags), .. }) = layer.features.first() {
                    let table = tags.table();
                    total += size_of::<TagTable>()
                        + table.keys().len() * size_of::<Arc<str>>()
                        + table.values().len() * size_of::<TagValue>()
                        + table.keys().map(str::len).sum::<usize>()
                        + table.values().filter_map(|v| v.as_str().map(str::len)).sum::<usize>();
                }
                let mut commands = None;
                for f in &layer.features {
                    if let Properties::Tags(tags) = &f.properties {
                        total += tags.pairs().len() * size_of::<[u32; 2]>();
                    }
                    if let Geometry::Packed(g) = &f.geometry {
                        commands = Some(&g.layer);
                    }
                }
                if let Some(c) = commands {
                    packed.push(Arc::clone(c));
                }
            }
            (total, packed)
        });
        *base
            + packed
                .iter()
                .map(|c| {
                    c.bytes.len()
                        + c.decoded_bytes.load(Ordering::Relaxed)
                        + c.bounds.get().map_or(0, |b| size_of_val(&**b))
                        + c.cache.get().map_or(0, |b| size_of_val(&**b))
                })
                .sum::<usize>()
    }
}

impl Layer {
    /// Drop the features that are not in `keep`, with the values and commands only they use.
    pub(crate) fn retain(&mut self, keep: &[bool]) {
        let count = keep.iter().filter(|k| **k).count();
        let old = std::mem::take(&mut self.features);
        let old_commands = old.iter().find_map(|f| match &f.geometry {
            Geometry::Packed(g) => Some(Arc::clone(&g.layer)),
            _ => None,
        });
        let old_table = old.iter().find_map(|f| match &f.properties {
            Properties::Tags(tags) => Some(Arc::clone(tags.table())),
            _ => None,
        });
        let kept = || old.iter().zip(keep).filter(|(_, k)| **k).map(|(f, _)| f);
        let (mut tags, mut values) = (Vec::new(), Vec::new());
        if let Some(table) = &old_table {
            let mut moved = vec![u32::MAX; table.values().len()];
            for f in kept() {
                let Properties::Tags(t) = &f.properties else { continue };
                for (key, value) in t.pairs() {
                    let to = &mut moved[value as usize];
                    if *to == u32::MAX {
                        *to = values.len() as u32;
                        values.push(value);
                    }
                    tags.extend([key, *to]);
                }
            }
        }
        let table = old_table.map(|table| {
            let keys = table.keys().map(Arc::from).collect();
            let value = |&i: &u32| match table.value(i) {
                Some(PropertyRef::String(s)) => TagValue::String(s.to_shared()),
                Some(PropertyRef::Number(n)) => TagValue::Number(n),
                Some(PropertyRef::Bool(b)) => TagValue::Bool(b),
                _ => TagValue::Null,
            };
            tags.shrink_to_fit();
            Arc::new(TagTable::from_tags(keys, values.iter().map(value).collect(), tags))
        });
        let mut slots = 0;
        let mut bytes = Vec::new();
        for f in kept() {
            if let Geometry::Packed(g) = &f.geometry {
                bytes.extend_from_slice(&g.layer.bytes[g.start as usize..g.end as usize]);
                slots += 1;
            }
        }
        let commands = old_commands.map(|_| {
            Arc::new(LayerCommands {
                bytes: bytes.into_boxed_slice(),
                slots,
                decoded_bytes: Default::default(),
                cache: OnceLock::new(),
                bounds: OnceLock::new(),
            })
        });
        let (mut tag, mut command, mut slot) = (0, 0, 0);
        let mut features = Vec::with_capacity(count);
        for (mut f, _) in old.into_iter().zip(keep).filter(|(_, k)| **k) {
            if let (Properties::Tags(t), Some(table)) = (&f.properties, &table) {
                let end = tag + 2 * t.pairs().len() as u32;
                f.properties = Properties::tags(Arc::clone(table), tag..end);
                tag = end;
            }
            if let (Geometry::Packed(g), Some(commands)) = (&mut f.geometry, &commands) {
                let end = command + (g.end - g.start);
                (g.layer, g.start, g.end, g.slot) = (Arc::clone(commands), command, end, slot);
                command = end;
                slot += 1;
            }
            features.push(f);
        }
        self.features = features;
    }

    /// Storage private to a layer, excluding dictionaries shared with its parent.
    pub(crate) fn owned_bytes(&self) -> usize {
        self.name.capacity()
            + crate::vec_bytes(&self.features)
            + self
                .features
                .iter()
                .map(|f| match &f.geometry {
                    Geometry::Ready(paths) => paths.bytes(),
                    _ => 0,
                })
                .sum::<usize>()
    }
}

// A layer owns a single command buffer. Buckets and overzoom siblings read
// the same cached paths. GeoJSON and clipped features already have coordinates.
#[derive(Debug, Clone)]
pub enum Geometry {
    Point([i32; 2]),
    Ready(FlatPaths),
    Packed(PackedGeometry),
}

// Sentinel with `min_x > max_x`, impossible for any valid nonempty geometry.
const BOUNDS_UNSET: u64 = ((i16::MAX as u16) as u64) | (((i16::MIN as u16) as u64) << 32);
// Sentinel for empty/malformed geometry (also `min_x > max_x`, distinct from `BOUNDS_UNSET`).
const BOUNDS_EMPTY: u64 = ((i16::MAX as u16) as u64) | ((((i16::MIN + 1) as u16) as u64) << 32);

#[inline]
fn pack_bounds(min: [i32; 2], max: [i32; 2]) -> Option<u64> {
    if min[0] > max[0] || min[1] > max[1] {
        return Some(BOUNDS_EMPTY);
    }
    let min_x = i16::try_from(min[0]).ok()?;
    let min_y = i16::try_from(min[1]).ok()?;
    let max_x = i16::try_from(max[0]).ok()?;
    let max_y = i16::try_from(max[1]).ok()?;
    Some(
        (min_x as u16 as u64)
            | ((min_y as u16 as u64) << 16)
            | ((max_x as u16 as u64) << 32)
            | ((max_y as u16 as u64) << 48),
    )
}

#[inline]
fn unpack_bounds(word: u64) -> Option<([i32; 2], [i32; 2])> {
    if word == BOUNDS_UNSET {
        return None;
    }
    if word == BOUNDS_EMPTY {
        return Some(([i32::MAX; 2], [i32::MIN; 2]));
    }
    let min_x = (word as u16 as i16) as i32;
    let min_y = ((word >> 16) as u16 as i16) as i32;
    let max_x = ((word >> 32) as u16 as i16) as i32;
    let max_y = ((word >> 48) as u16 as i16) as i32;
    Some(([min_x, min_y], [max_x, max_y]))
}

// Allocate bounds and decoded-path cache tables lazily per layer so tiles that
// only slice or only stream into buckets never pay for unused cache slots.
#[derive(Debug)]
struct LayerCommands {
    decoded_bytes: std::sync::atomic::AtomicUsize,
    bytes: Box<[u8]>,
    slots: usize,
    cache: OnceLock<Box<[OnceLock<DecodedPaths>]>>,
    bounds: OnceLock<Box<[AtomicU64]>>,
}

#[derive(Debug, Clone)]
pub struct PackedGeometry {
    layer: Arc<LayerCommands>,
    kind: tinymvt::codec::GeometryType,
    start: u32,
    end: u32,
    slot: u32,
}

impl PackedGeometry {
    pub fn raw(&self) -> tinymvt::codec::GeometryRef<'_> {
        tinymvt::codec::GeometryRef::from_packed(self.kind, &self.layer.bytes[self.start as usize..self.end as usize])
    }

    pub fn cached(&self) -> Option<&DecodedPaths> {
        self.layer.cache.get().and_then(|cache| cache[self.slot as usize].get())
    }

    fn cached_bounds(&self) -> Option<([i32; 2], [i32; 2])> {
        self.cached().map(|decoded| (decoded.min, decoded.max)).or_else(|| {
            self.layer.bounds.get().and_then(|bounds| unpack_bounds(bounds[self.slot as usize].load(Ordering::Relaxed)))
        })
    }

    fn store_bounds(&self, min: [i32; 2], max: [i32; 2]) {
        if let Some(packed) = pack_bounds(min, max) {
            let bounds =
                self.layer.bounds.get_or_init(|| (0..self.layer.slots).map(|_| AtomicU64::new(BOUNDS_UNSET)).collect());
            bounds[self.slot as usize].store(packed, Ordering::Relaxed);
        }
    }

    fn decoded(&self) -> &DecodedPaths {
        let cache = self.layer.cache.get_or_init(|| (0..self.layer.slots).map(|_| OnceLock::new()).collect());
        cache[self.slot as usize].get_or_init(|| {
            let decoded = match self.raw().decode_compact() {
                Ok(decoded) => DecodedPaths {
                    paths: FlatPaths {
                        points: decoded.points,
                        offsets: decoded.offsets,
                        #[cfg(feature = "gpu-prototype")]
                        z: Default::default(),
                        line_length: 0.0,
                    },
                    min: decoded.min,
                    max: decoded.max,
                },
                Err(_) => DecodedPaths { paths: FlatPaths::default(), min: [i32::MAX; 2], max: [i32::MIN; 2] },
            };
            self.layer.decoded_bytes.fetch_add(decoded.paths.bytes(), Ordering::Relaxed);
            decoded
        })
    }
}

// Bounds stay in source coordinates so siblings at any zoom can reuse them.
#[derive(Debug)]
pub struct DecodedPaths {
    paths: FlatPaths,
    min: [i32; 2],
    max: [i32; 2],
}

#[derive(Debug, Default, Clone)]
pub struct FlatPaths {
    #[cfg(feature = "gpu-prototype")]
    pub(crate) z: Box<[f32]>,
    points: Box<[[i32; 2]]>,
    offsets: Box<[u32]>,
    /// Tile units of the whole line that a `lineMetrics` part was cut from, or 0 if unknown.
    pub(crate) line_length: f64,
}

impl FlatPaths {
    pub(crate) fn bytes(&self) -> usize {
        let bytes = size_of_val(&*self.points) + size_of_val(&*self.offsets);
        #[cfg(feature = "gpu-prototype")]
        let bytes = bytes + size_of_val(&*self.z);
        bytes
    }

    // A nonempty single path needs no offsets. Explicit boundaries also
    // distinguish one empty path from an empty geometry.
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &[[i32; 2]]> {
        Self::parts(&self.points, &self.offsets)
    }

    fn parts<'a>(points: &'a [[i32; 2]], offsets: &'a [u32]) -> impl ExactSizeIterator<Item = &'a [[i32; 2]]> {
        flatgeom::MultiLineStringView::try_iter_compact_paths(points, offsets).expect("valid decoded path offsets")
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.iter().len() == 0
    }
}

#[derive(Default)]
pub(crate) struct PathBuilder {
    points: Vec<[i32; 2]>,
    offsets: Vec<u32>,
}

impl PathBuilder {
    pub(crate) fn push(&mut self, path: impl IntoIterator<Item = [i32; 2]>) {
        let start = self.points.len();
        let path = path.into_iter();
        if start == 0 {
            self.points.reserve_exact(path.size_hint().0);
        }
        self.points.extend(path);
        self.end_path(start);
    }

    fn end_path(&mut self, start: usize) {
        if self.offsets.is_empty() {
            if start == 0 && !self.points.is_empty() {
                return;
            }
            self.offsets.push(0);
            if start != 0 {
                self.offsets.push(u32::try_from(start).expect("path exceeds u32 offsets"));
            }
        }
        self.offsets.push(u32::try_from(self.points.len()).expect("geometry exceeds u32 offsets"));
    }

    pub(crate) fn finish(self) -> FlatPaths {
        FlatPaths {
            points: self.points.into_boxed_slice(),
            offsets: self.offsets.into_boxed_slice(),
            #[cfg(feature = "gpu-prototype")]
            z: Default::default(),
            line_length: 0.0,
        }
    }
}

impl<P: IntoIterator<Item = [i32; 2]>> FromIterator<P> for FlatPaths {
    fn from_iter<I: IntoIterator<Item = P>>(paths: I) -> Self {
        let mut out = PathBuilder::default();
        for path in paths {
            out.push(path);
        }
        out.finish()
    }
}

impl Geometry {
    #[cfg(test)]
    pub fn from_paths(paths: Vec<Vec<[i32; 2]>>) -> Self {
        Self::Ready(paths.into_iter().collect())
    }

    fn parts(&self) -> (&[[i32; 2]], &[u32]) {
        let flat = match self {
            Self::Point(p) => return (std::slice::from_ref(p), &[]),
            Self::Ready(paths) => paths,
            Self::Packed(packed) => &packed.decoded().paths,
        };
        (&flat.points, &flat.offsets)
    }

    /// See [`FlatPaths::line_length`].
    pub(crate) fn line_length(&self) -> f64 {
        if let Self::Ready(paths) = self { paths.line_length } else { 0.0 }
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[[i32; 2]]> {
        let (points, offsets) = self.parts();
        FlatPaths::parts(points, offsets)
    }

    /// Vertices in source order for layers that do not need path boundaries.
    pub(crate) fn points(&self) -> &[[i32; 2]] {
        self.parts().0
    }

    /// Inclusive tile-coordinate bounds `[min, max]`, or `None` if empty.
    pub(crate) fn bounds(&self) -> Option<([i32; 2], [i32; 2])> {
        match self {
            Self::Point(p) => Some((*p, *p)),
            Self::Packed(packed) => {
                if let Some((min, max)) = packed.cached_bounds() {
                    return (min[0] <= max[0] && min[1] <= max[1]).then_some((min, max));
                }
                let (min, max) = packed.raw().bounds().unwrap_or(([i32::MAX; 2], [i32::MIN; 2]));
                packed.store_bounds(min, max);
                (min[0] <= max[0] && min[1] <= max[1]).then_some((min, max))
            }
            Self::Ready(paths) => {
                let mut iter = paths.points.iter().copied();
                let first = iter.next()?;
                let (mut min, mut max) = (first, first);
                for [x, y] in iter {
                    min = [min[0].min(x), min[1].min(y)];
                    max = [max[0].max(x), max[1].max(y)];
                }
                Some((min, max))
            }
        }
    }

    /// Whether any raw vertex lies inside inclusive tile-coordinate bounds `[min_x, min_y, max_x, max_y]`.
    #[inline]
    pub(crate) fn any_point_in(&self, b: [i32; 4]) -> bool {
        match self {
            Self::Point([x, y]) => *x >= b[0] && *x <= b[2] && *y >= b[1] && *y <= b[3],
            Self::Ready(paths) => paths.points.iter().any(|&[x, y]| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3]),
            Self::Packed(packed) => {
                if let Some(decoded) = packed.cached() {
                    let (min, max) = (decoded.min, decoded.max);
                    if min[0] > max[0] || max[0] < b[0] || min[0] > b[2] || max[1] < b[1] || min[1] > b[3] {
                        return false;
                    }
                    if min[0] >= b[0] && max[0] <= b[2] && min[1] >= b[1] && max[1] <= b[3] {
                        return true;
                    }
                    return decoded.paths.points.iter().any(|&[x, y]| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3]);
                }
                if let Some((min, max)) = packed.cached_bounds() {
                    if min[0] > max[0] || max[0] < b[0] || min[0] > b[2] || max[1] < b[1] || min[1] > b[3] {
                        return false;
                    }
                    if min[0] >= b[0] && max[0] <= b[2] && min[1] >= b[1] && max[1] <= b[3] {
                        return true;
                    }
                }
                let mut min = [i32::MAX; 2];
                let mut max = [i32::MIN; 2];
                let mut hit = false;
                let mut zst = Vec::<()>::new();
                let mut offsets = Vec::<u32>::new();
                let ok = packed
                    .raw()
                    .append_paths_with_transform(&mut zst, &mut offsets, |[x, y]| {
                        min[0] = min[0].min(x);
                        min[1] = min[1].min(y);
                        max[0] = max[0].max(x);
                        max[1] = max[1].max(y);
                        if x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3] {
                            hit = true;
                        }
                    })
                    .is_ok();
                if ok {
                    packed.store_bounds(min, max);
                    hit
                } else {
                    packed.store_bounds([i32::MAX; 2], [i32::MIN; 2]);
                    false
                }
            }
        }
    }

    /// Decode and scale paths using reusable scratch buffers without populating the per-layer
    /// `OnceLock<DecodedPaths>` cache for packed geometries. If `reject` returns `true` for the
    /// scaled vertices, returns `None` before allocating the per-path vectors.
    pub(crate) fn scaled_paths_unless(
        &self,
        scale: f64,
        scratch_pts: &mut Vec<[f64; 2]>,
        scratch_offsets: &mut Vec<u32>,
        reject: Option<fn(&[[f64; 2]]) -> bool>,
    ) -> Option<Vec<Vec<[f64; 2]>>> {
        let int_scale = scale.trunc() == scale;
        let scale_pt = |p: [i32; 2]| {
            let q = [p[0] as f64 * scale, p[1] as f64 * scale];
            if int_scale { q } else { q.map(f64::round) }
        };
        let from_flat = |paths: &FlatPaths, scratch: &mut Vec<[f64; 2]>| -> Option<Vec<Vec<[f64; 2]>>> {
            if let Some(reject) = reject {
                scratch.clear();
                scratch.extend(paths.points.iter().map(|&p| scale_pt(p)));
                if reject(scratch) {
                    return None;
                }
                let mut out = Vec::with_capacity(paths.iter().len());
                if paths.offsets.is_empty() {
                    if !scratch.is_empty() {
                        out.push(scratch.clone());
                    }
                } else {
                    for &[start, end] in paths.offsets.array_windows() {
                        out.push(scratch[start as usize..end as usize].to_vec());
                    }
                }
                Some(out)
            } else {
                Some(paths.iter().map(|line| line.iter().map(|&p| scale_pt(p)).collect()).collect())
            }
        };
        match self {
            Self::Point(p) => {
                let pt = scale_pt(*p);
                if reject.is_some_and(|r| r(std::slice::from_ref(&pt))) {
                    return None;
                }
                Some(vec![vec![pt]])
            }
            Self::Ready(paths) => from_flat(paths, scratch_pts),
            Self::Packed(packed) => {
                if let Some(decoded) = packed.cached() {
                    return from_flat(&decoded.paths, scratch_pts);
                }
                scratch_pts.clear();
                scratch_offsets.clear();
                if packed.raw().append_paths_with_transform(scratch_pts, scratch_offsets, scale_pt).is_err() {
                    scratch_pts.clear();
                    scratch_offsets.clear();
                }
                if reject.is_some_and(|r| r(scratch_pts)) {
                    return None;
                }
                let mut out = Vec::with_capacity(scratch_offsets.len().saturating_sub(1));
                for &[start, end] in scratch_offsets.array_windows() {
                    out.push(scratch_pts[start as usize..end as usize].to_vec());
                }
                Some(out)
            }
        }
    }

    #[cfg(test)]
    pub fn to_vec(&self) -> Vec<Vec<[i32; 2]>> {
        self.iter().map(<[_]>::to_vec).collect()
    }
}

fn decode_layer<'a>(
    entry: tinymvt::codec::LayerEntry<'a>,
    keys: &PropertyKeys,
) -> Result<Layer, tinymvt::codec::Error> {
    use tinymvt::codec::{GeometryType as Kind, ValueRef as V};
    let mut tags = Vec::new();
    enum Storage<'a> {
        Point([i32; 2]),
        Commands { geometry: tinymvt::codec::GeometryRef<'a>, slot: u32 },
    }
    let mut total_cmd_bytes = 0usize;
    let mut packed_count = 0u32;
    let mut row = |id, geometry: tinymvt::codec::GeometryRef<'a>, tags| {
        let kind = geometry.kind();
        let storage = if let Some(point) = geometry.single_point() {
            Storage::Point(point)
        } else {
            total_cmd_bytes += geometry.packed_commands().len();
            let slot = packed_count;
            packed_count = packed_count.checked_add(1).ok_or(tinymvt::codec::Error::Geometry)?;
            Storage::Commands { geometry, slot }
        };
        Ok((id, kind, tags, storage))
    };
    let layer = if let PropertyKeys::Known(keep) = keys {
        // Parse only values referenced by kept keys (matching GL JS lazy value decoding).
        // Clip metrics are also read by the line renderer outside style expressions.
        entry.decode_selected_lazy_values(
            &mut tags,
            |key| matches!(key, crate::geojson::CLIP_START | crate::geojson::CLIP_END) || keep.contains(key),
            row,
        )?
    } else {
        entry.decode_into(&mut tags, |f, range| row(f.id, f.into_geometry(), range))?
    };
    let keys = layer.keys.into_iter().map(Arc::from).collect();
    let mut values: Vec<_> = layer
        .values
        .into_iter()
        .map(|v| match v {
            V::String(s) => TagValue::String(Arc::from(s)),
            V::Float(x) => TagValue::Number(f64::from(x)),
            V::Double(x) => TagValue::Number(x),
            V::Int(x) | V::Sint(x) => TagValue::Number(x as f64),
            V::Uint(x) => TagValue::Number(x as f64),
            V::Bool(x) => TagValue::Bool(x),
            V::Null => TagValue::Null,
        })
        .collect();
    // Their final sizes were unknown, and the tile cache keeps them.
    values.shrink_to_fit();
    tags.shrink_to_fit();
    let table = Arc::new(TagTable::from_tags(keys, values, tags));
    let data = if packed_count > 0 {
        let _ = u32::try_from(total_cmd_bytes).map_err(|_| tinymvt::codec::Error::Geometry)?;
        let mut commands = Vec::with_capacity(total_cmd_bytes);
        for (_, _, _, storage) in &layer.features {
            if let Storage::Commands { geometry, .. } = storage {
                commands.extend_from_slice(geometry.packed_commands());
            }
        }
        Some(Arc::new(LayerCommands {
            bytes: commands.into_boxed_slice(),
            slots: packed_count as usize,
            decoded_bytes: Default::default(),
            cache: OnceLock::new(),
            bounds: OnceLock::new(),
        }))
    } else {
        None
    };
    let mut features = Vec::with_capacity(layer.features.len());
    let mut cmd_offset = 0u32;
    for (id, kind, tags, storage) in layer.features {
        let ty = match kind {
            Kind::Unknown => GeomType::Unknown,
            Kind::Point => GeomType::Point,
            Kind::LineString => GeomType::LineString,
            Kind::Polygon => GeomType::Polygon,
        };
        let start = u32::try_from(tags.start).map_err(|_| tinymvt::codec::Error::Tag)?;
        let end = u32::try_from(tags.end).map_err(|_| tinymvt::codec::Error::Tag)?;
        features.push(Feature {
            id: id.map(FeatureId::Mvt),
            ty,
            properties: Properties::tags(table.clone(), start..end),
            geometry: match storage {
                Storage::Point(p) => Geometry::Point(p),
                Storage::Commands { geometry, slot } => {
                    let cmd_start = cmd_offset;
                    cmd_offset += geometry.packed_commands().len() as u32;
                    Geometry::Packed(PackedGeometry {
                        kind,
                        layer: Arc::clone(data.as_ref().unwrap()),
                        start: cmd_start,
                        end: cmd_offset,
                        slot,
                    })
                }
            },
        });
    }
    Ok(Layer { name: layer.name.to_owned(), extent: layer.extent, features })
}

/// Decode a raw or gzip-compressed vector tile, keeping only the layers whose name
/// passes `keep` (the others are skipped undecoded).
#[cfg(test)]
pub fn decode(data: &[u8], keep: impl Fn(&[u8]) -> bool) -> Option<Vec<Layer>> {
    decode_selected(data, |name| keep(name.as_bytes()).then_some(&PropertyKeys::All))
}

pub fn decode_selected<'a>(data: &[u8], select: impl Fn(&str) -> Option<&'a PropertyKeys>) -> Option<Vec<Layer>> {
    let inflated;
    let data = if data.starts_with(&[0x1f, 0x8b]) {
        inflated = inflate_gzip(data)?;
        &inflated[..]
    } else {
        data
    };
    let mut layers = Vec::new();
    tinymvt::codec::TileRef::visit_layers(data, |entry| {
        if let Some(keys) = select(entry.name) {
            layers.push(decode_layer(entry, keys)?);
        }
        Ok(())
    })
    .ok()?;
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
fn may_intersect(path: &[[i32; 2]], px_lo: i64, px_hi: i64, py_lo: i64, py_hi: i64) -> bool {
    let mut outside = 0b1111;
    for &[x, y] in path {
        let (x, y) = (i64::from(x), i64::from(y));
        outside &= (x < px_lo) as u8 | ((x > px_hi) as u8) << 1 | ((y < py_lo) as u8) << 2 | ((y > py_hi) as u8) << 3;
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
/// In a tile view (`View::tiled`), points keep the buffer `points`, in tiles: point labels reaching
/// into the tile from its neighbors are placed from it.
pub fn slice_layer(
    layer: &Layer,
    parent: crate::tile::TileId,
    target: crate::tile::TileId,
    points: Option<f64>,
) -> Layer {
    const EXTENT: f64 = 8192.0;
    let extent = layer.extent as f64;
    let dz = target.z - parent.z;
    let scale_u = 1u64 << dz;
    let scale = scale_u as f64;
    let ox = (target.x as f64 - parent.x as f64 * scale) * extent;
    let oy = (target.y as f64 - parent.y as f64 * scale) * extent;
    let buffer = 128f64.max((128.0 * extent / 4096.0).round());
    let (lo_geom, hi_geom) = (-buffer, extent + buffer);
    let (lo_pt, hi_pt) = points.map_or((lo_geom, hi_geom), |tiles| (-tiles * extent, (1.0 + tiles) * extent));
    let to_extent = EXTENT / extent;
    // Exact integer transform for power-of-two extents dividing EXTENT (e.g. 4096, 512).
    let exact_int = dz <= 20 && layer.extent > 0 && (EXTENT as u32).is_multiple_of(layer.extent);
    let int_mult = if exact_int { (scale_u as i64) * (EXTENT as i64 / i64::from(layer.extent)) } else { 0 };
    let ox_i =
        if exact_int { (i64::from(target.x) - i64::from(parent.x) * (scale_u as i64)) * (EXTENT as i64) } else { 0 };
    let oy_i =
        if exact_int { (i64::from(target.y) - i64::from(parent.y) * (scale_u as i64)) * (EXTENT as i64) } else { 0 };
    // Exact parent-coordinate clip intervals `[p_lo, p_hi]` so integer bounds checks avoid f64.
    let parent_box = |lo: f64, hi: f64| {
        let bound = |v: f64, o: f64, ceil: bool| -> i64 {
            let q = (v + o) / scale;
            let r = if ceil { q.ceil() } else { q.floor() };
            r.clamp((i64::from(i32::MIN) - 1) as f64, (i64::from(i32::MAX) + 1) as f64) as i64
        };
        [bound(lo, ox, true), bound(hi, ox, false), bound(lo, oy, true), bound(hi, oy, false)]
    };
    let pbox_geom = parent_box(lo_geom, hi_geom);
    let pbox_pt = if points.is_some() { parent_box(lo_pt, hi_pt) } else { pbox_geom };
    let mut features = Vec::new();
    let round = |v: f64| crate::expression::js::round(v * to_extent) as i32;
    let to_child = |p: &[i32; 2]| [p[0] as f64 * scale - ox, p[1] as f64 * scale - oy];
    let to_child_i = |p: &[i32; 2]| -> [i32; 2] {
        if exact_int {
            [(i64::from(p[0]) * int_mult - ox_i) as i32, (i64::from(p[1]) * int_mult - oy_i) as i32]
        } else {
            let [x, y] = to_child(p);
            [round(x), round(y)]
        }
    };
    // Scratch storage belongs to this slice, never to the cached child.
    let mut scratch_pts: Vec<[i32; 2]> = Vec::new();
    let mut scratch_offsets: Vec<u32> = Vec::new();
    let mut input = Vec::new();
    let mut horizontal = Vec::new();
    let mut vertical = Vec::new();
    let mut out = PathBuilder::default();
    for f in &layer.features {
        if f.ty == GeomType::Unknown {
            continue;
        }
        let (lo, hi, pbox) =
            if f.ty == GeomType::Point { (lo_pt, hi_pt, pbox_pt) } else { (lo_geom, hi_geom, pbox_geom) };
        let (px_lo, px_hi, py_lo, py_hi) = (pbox[0], pbox[1], pbox[2], pbox[3]);
        // Fast path for inline points (avoiding any scratch or path setup).
        if let Geometry::Point(p) = &f.geometry {
            let (x, y) = (i64::from(p[0]), i64::from(p[1]));
            if x >= px_lo && x <= px_hi && y >= py_lo && y <= py_hi {
                features.push(Feature {
                    id: f.id.clone(),
                    ty: f.ty,
                    properties: f.properties.clone(),
                    geometry: Geometry::Point(to_child_i(p)),
                });
            }
            continue;
        }
        // For packed geometries, reject outside features using cached bounds (or a single
        // scratch-buffer decode on first slice) without allocating per-feature `DecodedPaths`.
        let (src_pts, src_offsets, all_inside, is_packed): (&[[i32; 2]], &[u32], bool, bool) = match &f.geometry {
            Geometry::Packed(packed) => {
                if let Some(decoded) = packed.cached() {
                    let (min, max) = (decoded.min, decoded.max);
                    if i64::from(max[0]) < px_lo
                        || i64::from(min[0]) > px_hi
                        || i64::from(max[1]) < py_lo
                        || i64::from(min[1]) > py_hi
                    {
                        continue;
                    }
                    let all_in = i64::from(min[0]) >= px_lo
                        && i64::from(max[0]) <= px_hi
                        && i64::from(min[1]) >= py_lo
                        && i64::from(max[1]) <= py_hi;
                    (&decoded.paths.points, &decoded.paths.offsets, all_in, true)
                } else if let Some((min, max)) = packed.cached_bounds() {
                    if i64::from(max[0]) < px_lo
                        || i64::from(min[0]) > px_hi
                        || i64::from(max[1]) < py_lo
                        || i64::from(min[1]) > py_hi
                    {
                        continue;
                    }
                    scratch_pts.clear();
                    scratch_offsets.clear();
                    if packed.raw().append_paths_with_offsets(&mut scratch_pts, &mut scratch_offsets).is_err() {
                        continue;
                    }
                    let all_in = i64::from(min[0]) >= px_lo
                        && i64::from(max[0]) <= px_hi
                        && i64::from(min[1]) >= py_lo
                        && i64::from(max[1]) <= py_hi;
                    (&scratch_pts, &scratch_offsets, all_in, true)
                } else {
                    scratch_pts.clear();
                    scratch_offsets.clear();
                    let mut min = [i32::MAX; 2];
                    let mut max = [i32::MIN; 2];
                    let ok = packed
                        .raw()
                        .append_paths_with_transform(&mut scratch_pts, &mut scratch_offsets, |p| {
                            min[0] = min[0].min(p[0]);
                            min[1] = min[1].min(p[1]);
                            max[0] = max[0].max(p[0]);
                            max[1] = max[1].max(p[1]);
                            p
                        })
                        .is_ok();
                    let bounds = if ok { (min, max) } else { ([i32::MAX; 2], [i32::MIN; 2]) };
                    packed.store_bounds(bounds.0, bounds.1);
                    if !ok
                        || i64::from(bounds.1[0]) < px_lo
                        || i64::from(bounds.0[0]) > px_hi
                        || i64::from(bounds.1[1]) < py_lo
                        || i64::from(bounds.0[1]) > py_hi
                    {
                        continue;
                    }
                    let all_in = i64::from(bounds.0[0]) >= px_lo
                        && i64::from(bounds.1[0]) <= px_hi
                        && i64::from(bounds.0[1]) >= py_lo
                        && i64::from(bounds.1[1]) <= py_hi;
                    (&scratch_pts, &scratch_offsets, all_in, true)
                }
            }
            Geometry::Ready(paths) => (&paths.points, &paths.offsets, false, false),
            Geometry::Point(_) => unreachable!(),
        };
        // Fast path: packed geometry completely inside the clip box needs no clipping,
        // no `f64` scratch buffer, and no intermediate `PathBuilder` copy.
        if all_inside && is_packed && !src_pts.is_empty() {
            let geometry = if f.ty == GeomType::Point && src_pts.len() == 1 {
                Geometry::Point(to_child_i(&src_pts[0]))
            } else {
                let points: Box<[[i32; 2]]> = src_pts.iter().map(to_child_i).collect();
                let offsets: Box<[u32]> = if src_offsets.len() <= 2 { Box::default() } else { src_offsets.into() };
                Geometry::Ready(FlatPaths {
                    points,
                    offsets,
                    #[cfg(feature = "gpu-prototype")]
                    z: Default::default(),
                    line_length: 0.0,
                })
            };
            features.push(Feature { id: f.id.clone(), ty: f.ty, properties: f.properties.clone(), geometry });
            continue;
        }
        let paths = FlatPaths::parts(src_pts, src_offsets);
        let check_path = paths.len() != 1 || !is_packed;
        out.points.clear();
        out.offsets.clear();
        let rounded = |p: &[f64; 2]| [round(p[0]), round(p[1])];
        for path in paths {
            if f.ty == GeomType::Point {
                for p in path {
                    let (x, y) = (i64::from(p[0]), i64::from(p[1]));
                    if x >= px_lo && x <= px_hi && y >= py_lo && y <= py_hi {
                        out.push([to_child_i(p)]);
                    }
                }
                continue;
            }
            if check_path && !may_intersect(path, px_lo, px_hi, py_lo, py_hi) {
                continue;
            }
            let polygon = f.ty == GeomType::Polygon;
            if path.iter().all(|&[x, y]| {
                let (x, y) = (i64::from(x), i64::from(y));
                x >= px_lo && x <= px_hi && y >= py_lo && y <= py_hi
            }) {
                let start = out.points.len();
                out.points.reserve(path.len() + usize::from(polygon));
                out.points.extend(path.iter().map(to_child_i));
                if polygon && !path.is_empty() && path.first() != path.last() {
                    out.points.push(to_child_i(&path[0]));
                }
                out.end_path(start);
            } else {
                input.clear();
                input.extend(path.iter().map(to_child));
                // A line can exit and re-enter. Clip each fragment independently
                // on the second axis and round only after both intersections.
                clip_path(&input, polygon, lo, hi, 0, &mut horizontal, |part| {
                    clip_path(part, polygon, lo, hi, 1, &mut vertical, |line| {
                        out.push(line.iter().map(rounded));
                    });
                });
            }
        }
        let geometry = match out.points.as_slice() {
            [] => continue,
            [p] if f.ty == GeomType::Point => Geometry::Point(*p),
            coords => Geometry::Ready(FlatPaths {
                points: coords.into(),
                offsets: out.offsets.as_slice().into(),
                #[cfg(feature = "gpu-prototype")]
                z: Default::default(),
                line_length: 0.0,
            }),
        };
        features.push(Feature { id: f.id.clone(), ty: f.ty, properties: f.properties.clone(), geometry });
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
            let mut scratch = Vec::new();
            for line in geom {
                clip_path(line, ty == GeomType::Polygon, start, end, axis, &mut scratch, |part| {
                    out.push(std::mem::take(part));
                });
            }
        }
        GeomType::Unknown => {}
    }
    out
}

// Emit one path per line fragment, or one closed ring for a polygon.
fn clip_path(
    line: &[[f64; 2]],
    is_polygon: bool,
    start: f64,
    end: f64,
    axis: usize,
    slice: &mut Vec<[f64; 2]>,
    mut emit: impl FnMut(&mut Vec<[f64; 2]>),
) {
    slice.clear();
    let at = |p: [f64; 2], q: [f64; 2], v: f64| -> [f64; 2] {
        let t = (v - p[axis]) / (q[axis] - p[axis]);
        if axis == 0 { [v, p[1] + (q[1] - p[1]) * t] } else { [p[0] + (q[0] - p[0]) * t, v] }
    };
    for &[p1, p2] in line.array_windows() {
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
            emit(slice);
            slice.clear();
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
        emit(slice);
    }
}

/// Encodes `layers` as a vector tile (MVT 2), geometry as `decode` returns it. Like vt-pbf,
/// null properties are left out and arrays/objects written as JSON strings. Repeated points are
/// dropped, then lines under 2 points, rings under 3 and layers without features.
pub fn encode(layers: &[Layer]) -> Vec<u8> {
    let mut tile = Vec::new();
    let mut geom = Vec::new();
    let mut tags = Vec::new();
    let mut feature = Vec::new();
    let mut value = Vec::new();
    let mut seen_keys: Vec<&str> = Vec::new();
    for l in layers {
        let mut out = Vec::new();
        // MVT tag indices are the insertion positions in the layer's dictionaries.
        let mut keys: IndexSet<Arc<str>> = IndexSet::default();
        let mut values = IndexSet::default();
        let intern_key = |keys: &mut IndexSet<Arc<str>>, k: &str| -> usize {
            keys.get_index_of(k).unwrap_or_else(|| keys.insert_full(Arc::from(k)).0)
        };
        for f in &l.features {
            geom.clear();
            encode_geometry(&mut geom, &f.geometry, f.ty);
            if geom.is_empty() {
                continue;
            }
            tags.clear();
            match &f.properties {
                Properties::Object(obj) => {
                    for (k, v) in obj.iter() {
                        let Some(index) = intern_value(&mut values, &mut value, PropertyRef::from(v)) else {
                            continue;
                        };
                        let key_idx = keys.get_index_of(k.as_ref()).unwrap_or_else(|| keys.insert_full(k.clone()).0);
                        varint(&mut tags, key_idx as u64);
                        varint(&mut tags, index as u64);
                    }
                }
                Properties::Tags(tr) => {
                    let table = tr.table();
                    let pairs = tr.pairs();
                    if pairs.len() <= 1 {
                        for (ki, vi) in pairs {
                            let (Some(k), Some(v)) = (table.key(ki), table.value(vi)) else { continue };
                            let Some(index) = intern_value(&mut values, &mut value, v) else { continue };
                            varint(&mut tags, intern_key(&mut keys, k) as u64);
                            varint(&mut tags, index as u64);
                        }
                    } else {
                        // Match `to_object()`: keep the first position of each key while taking
                        // the last valid value for duplicate keys without allocating a map.
                        seen_keys.clear();
                        let mut has_dup = false;
                        for (ki, vi) in pairs.clone() {
                            let (Some(k), Some(_)) = (table.key(ki), table.value(vi)) else { continue };
                            if seen_keys.contains(&k) {
                                has_dup = true;
                                break;
                            }
                            seen_keys.push(k);
                        }
                        if !has_dup {
                            for (ki, vi) in pairs {
                                let (Some(k), Some(v)) = (table.key(ki), table.value(vi)) else { continue };
                                let Some(index) = intern_value(&mut values, &mut value, v) else { continue };
                                varint(&mut tags, intern_key(&mut keys, k) as u64);
                                varint(&mut tags, index as u64);
                            }
                        } else {
                            for (k, v) in f.properties.to_object().iter() {
                                let Some(index) = intern_value(&mut values, &mut value, PropertyRef::from(v)) else {
                                    continue;
                                };
                                let key_idx =
                                    keys.get_index_of(k.as_ref()).unwrap_or_else(|| keys.insert_full(k.clone()).0);
                                varint(&mut tags, key_idx as u64);
                                varint(&mut tags, index as u64);
                            }
                        }
                    }
                }
                _ => {
                    for (k, v) in f.properties.to_object().iter() {
                        let Some(index) = intern_value(&mut values, &mut value, PropertyRef::from(v)) else {
                            continue;
                        };
                        let key_idx = keys.get_index_of(k.as_ref()).unwrap_or_else(|| keys.insert_full(k.clone()).0);
                        varint(&mut tags, key_idx as u64);
                        varint(&mut tags, index as u64);
                    }
                }
            }
            feature.clear();
            if let Some(id) = f.id.as_ref().and_then(FeatureId::wire_id) {
                put_varint(&mut feature, 1 << 3, id);
            }
            put_bytes(&mut feature, 2, &tags);
            put_varint(&mut feature, 3 << 3, f.ty as u64);
            put_bytes(&mut feature, 4, &geom);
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

fn intern_value(values: &mut IndexSet<Vec<u8>>, out: &mut Vec<u8>, v: PropertyRef<'_>) -> Option<usize> {
    out.clear();
    match v {
        PropertyRef::Null => return None,
        PropertyRef::Bool(b) => put_varint(out, 7 << 3, b as u64),
        PropertyRef::String(s) => put_bytes(out, 1, s.as_str().as_bytes()),
        PropertyRef::Number(n) if n.fract() == 0.0 && n.abs() < 9.2e18 => match n >= 0.0 {
            true => put_varint(out, 5 << 3, n as u64),
            false => put_varint(out, 6 << 3, ((n as i64) << 1 ^ (n as i64) >> 63) as u64),
        },
        PropertyRef::Number(n) => {
            out.push(3 << 3 | 1);
            out.extend_from_slice(&n.to_le_bytes());
        }
        PropertyRef::Other(v) => put_bytes(out, 1, v.to_json().to_string().as_bytes()),
        _ => put_bytes(out, 1, v.to_value().to_json().to_string().as_bytes()),
    }
    // Keep the scratch buffer for repeated values. New entries take ownership of the bytes.
    Some(values.get_index_of(out.as_slice()).unwrap_or_else(|| values.insert_full(std::mem::take(out)).0))
}

fn encode_geometry(out: &mut Vec<u8>, geom: &Geometry, ty: GeomType) {
    let mut cursor = [0i32; 2];
    let mut to = |out: &mut Vec<u8>, p: [i32; 2]| {
        for k in 0..2 {
            let d = p[k].wrapping_sub(cursor[k]);
            varint(out, u64::from(((d << 1) ^ (d >> 31)) as u32));
        }
        cursor = p;
    };
    if ty == GeomType::Point {
        let (points, _) = geom.parts();
        if !points.is_empty() {
            varint(out, 1 | (points.len() as u64) << 3);
            for &p in points {
                to(out, p);
            }
        }
        return;
    }
    let polygon = ty == GeomType::Polygon;
    for ring in geom.iter() {
        let Some(&first) = ring.first() else { continue };
        let mut steps = ring.array_windows().filter_map(|&[a, b]| (a != b).then_some(b));
        // ClosePath supplies the final step even if the closing point was repeated.
        if polygon && ring.last() == Some(&first) {
            steps.next_back();
        }
        let count = steps.clone().count();
        if count < if polygon { 2 } else { 1 } {
            continue;
        }
        varint(out, 1 | 1 << 3);
        to(out, first);
        varint(out, 2 | (count as u64) << 3);
        for p in steps {
            to(out, p);
        }
        if polygon {
            varint(out, 7 | 1 << 3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expression::Object;

    #[test]
    fn ready_preserves_empty_and_single_path_boundaries() {
        for paths in [
            vec![],
            vec![vec![]],
            vec![vec![[1, 2], [3, 4]]],
            vec![vec![], vec![[1, 2]], vec![]],
            vec![vec![[1, 2]], vec![], vec![[3, 4], [5, 6]]],
        ] {
            let geometry = Geometry::from_paths(paths.clone());
            assert_eq!(geometry.iter().len(), paths.len());
            assert_eq!(geometry.to_vec(), paths);
        }
    }

    #[test]
    fn overzoom_fast_path_matches_clipping_every_path() {
        use crate::tile::TileId;
        // The slicing before the fast path for unclipped features.
        fn reference(layer: &Layer, parent: TileId, target: TileId, points: Option<f64>) -> Vec<Vec<Vec<[i32; 2]>>> {
            let extent = layer.extent as f64;
            let scale = (1u64 << (target.z - parent.z)) as f64;
            let ox = (target.x as f64 - parent.x as f64 * scale) * extent;
            let oy = (target.y as f64 - parent.y as f64 * scale) * extent;
            let buffer = 128f64.max((128.0 * extent / 4096.0).round());
            let to_extent = 8192.0 / extent;
            let mut out = Vec::new();
            for f in &layer.features {
                let (lo, hi) = match points {
                    Some(b) if f.ty == GeomType::Point => (-b * extent, (1.0 + b) * extent),
                    _ => (-buffer, extent + buffer),
                };
                let geom: Vec<Vec<[f64; 2]>> = f
                    .geometry
                    .iter()
                    .filter(|path| {
                        let px_lo = ((lo + ox) / scale).ceil() as i64;
                        let px_hi = ((hi + ox) / scale).floor() as i64;
                        let py_lo = ((lo + oy) / scale).ceil() as i64;
                        let py_hi = ((hi + oy) / scale).floor() as i64;
                        may_intersect(path, px_lo, px_hi, py_lo, py_hi)
                    })
                    .map(|r| r.iter().map(|p| [p[0] as f64 * scale - ox, p[1] as f64 * scale - oy]).collect())
                    .collect();
                let clipped = clip_axis(&clip_axis(&geom, f.ty, lo, hi, 0), f.ty, lo, hi, 1);
                if !clipped.is_empty() {
                    let round = |v: f64| crate::expression::js::round(v * to_extent) as i32;
                    out.push(clipped.iter().map(|r| r.iter().map(|p| [round(p[0]), round(p[1])]).collect()).collect());
                }
            }
            out
        }
        // Small deterministic paths around and across the children of a z12 tile.
        let mut seed = 0x2545_f491_u32;
        let mut next = |n: i32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed % n as u32) as i32
        };
        let mut features = Vec::new();
        for i in 0..600 {
            let ty = [GeomType::Point, GeomType::LineString, GeomType::Polygon][i % 3];
            let (cx, cy, r) = (next(4400) - 150, next(4400) - 150, 1 + next(if i % 2 == 0 { 40 } else { 700 }));
            let paths = (0..1 + next(3))
                .map(|_| {
                    let mut path: Vec<[i32; 2]> =
                        (0..1 + next(6)).map(|_| [cx + next(2 * r) - r, cy + next(2 * r) - r]).collect();
                    if ty == GeomType::Polygon && next(2) == 0 {
                        path.push(path[0]);
                    }
                    path
                })
                .collect();
            features.push(Feature {
                id: None,
                ty,
                properties: Properties::default(),
                geometry: Geometry::from_paths(paths),
            });
        }
        for extent in [4096, 512] {
            let layer = Layer { name: "l".into(), extent, features: features.clone() };
            let parent = TileId { z: 12, x: 5, y: 9 };
            for (z, x, y) in [(13, 10, 18), (13, 11, 19), (14, 21, 37), (16, 87, 151)] {
                for points in [None, Some(0.5), Some(1.0)] {
                    let child = TileId { z, x, y };
                    let fast: Vec<_> = slice_layer(&layer, parent, child, points)
                        .features
                        .into_iter()
                        .map(|f| f.geometry.to_vec())
                        .collect();
                    assert_eq!(fast, reference(&layer, parent, child, points), "{child:?} {points:?}");
                }
            }
        }
    }

    #[test]
    fn property_selection_compacts_shared_values_and_empty_feature_ranges() {
        let features = [Some(1.), None, Some(2.), Some(1.)].map(|value| {
            let mut props = crate::expression::Object::default();
            props.insert("unused".into(), Value::Number(9.));
            if let Some(x) = value {
                props.insert("n".into(), Value::Number(x));
            }
            Feature {
                id: None,
                ty: GeomType::Point,
                properties: Properties::Object(Arc::new(props)),
                geometry: Geometry::Point([100, 200]),
            }
        });
        let bytes = encode(&[Layer { name: "p".into(), extent: 4096, features: features.into() }]);
        for keep in [true, false] {
            let keys = PropertyKeys::Known(if keep { ["n".to_owned()].into() } else { Default::default() });
            let layers = decode_selected(&bytes, |_| Some(&keys)).unwrap();
            let features = &layers[0].features;
            let Properties::Tags(first) = &features[0].properties else { panic!() };
            assert_eq!(first.table().values().len(), if keep { 2 } else { 0 });
            for (feature, count) in features.iter().zip([1, 0, 1, 1]) {
                let Properties::Tags(tags) = &feature.properties else { panic!() };
                assert_eq!(tags.pairs().len(), if keep { count } else { 0 });
            }
            let actual = features.iter().map(|f| f.properties.get("n").and_then(|v| v.as_f64())).collect::<Vec<_>>();
            assert_eq!(actual, if keep { [Some(1.), None, Some(2.), Some(1.)] } else { [None; 4] });
        }
    }

    #[test]
    fn selection_keeps_clip_metrics_and_packed_lines() {
        use crate::geojson::{CLIP_END, CLIP_START};
        let mut bytes = Vec::new();
        let line = [[1, 2], [3, 4]];
        tinymvt::codec::TileWriter::new(&mut bytes).layer("lines", 2, None, |layer| {
            for (i, key) in ["unused", CLIP_START, CLIP_END].into_iter().enumerate() {
                layer.key(key);
                layer.value(&tinymvt::vector_tile::tile::Value {
                    double_value: Some(i as f64 / 4.0),
                    ..Default::default()
                });
            }
            layer.feature_paths(None, tinymvt::codec::GeometryType::LineString, &[0, 0, 1, 1, 2, 2], [line]).unwrap();
        });
        let keys = PropertyKeys::Known(Default::default());
        let layers = decode_selected(&bytes, |_| Some(&keys)).unwrap();
        let f = &layers[0].features[0];
        assert!(f.properties.get("unused").is_none());
        assert_eq!(f.properties.get(CLIP_START).and_then(|v| v.as_f64()), Some(0.25));
        assert_eq!(f.properties.get(CLIP_END).and_then(|v| v.as_f64()), Some(0.5));
        assert_eq!(f.geometry.iter().next().unwrap(), line);
        let full = decode(&bytes, |_| true).unwrap();
        assert!(full[0].features[0].properties.get("unused").is_some());
    }

    #[test]
    fn cached_bounds_keep_edges_and_respect_each_child_buffer() {
        use crate::tile::TileId;
        let parent = TileId { z: 0, x: 0, y: 0 };
        let layer = Layer {
            name: "labels".into(),
            extent: 4096,
            features: [0, 1983, 1984, 2048, 3000]
                .map(|x| Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: Properties::default(),
                    // Multipoints exercise the packed cache. Single points stay inline.
                    geometry: Geometry::from_paths(vec![vec![[x, 100]], vec![[x, 200]]]),
                })
                .into(),
        };
        let packed = decode(&encode(std::slice::from_ref(&layer)), |_| true).unwrap();
        for (x, points) in [(0, None), (1, None), (1, Some(1.0)), (0, Some(1.0))] {
            let child = TileId { z: 1, x, y: 0 };
            let slice = |source| {
                slice_layer(source, parent, child, points)
                    .features
                    .into_iter()
                    .map(|f| f.geometry.to_vec())
                    .collect::<Vec<_>>()
            };
            assert_eq!(slice(&packed[0]), slice(&layer));
            assert!(packed[0].features.iter().all(
                |f| matches!(&f.geometry, Geometry::Packed(p) if p.cached_bounds().is_some() && p.cached().is_none())
            ));
        }
    }

    #[test]
    fn overzoom_keeps_reentered_fragments_separate_across_both_axes() {
        use crate::tile::TileId;
        let parent = TileId { z: 0, x: 0, y: 0 };
        let child = TileId { z: 1, x: 0, y: 0 };
        // The clip box in parent coordinates is [-64, 2112] on each axis.
        let line = |path| Feature {
            id: None,
            ty: GeomType::LineString,
            properties: Properties::default(),
            geometry: Geometry::from_paths(vec![path]),
        };
        let layer = Layer {
            name: "road".into(),
            extent: 4096,
            features: vec![
                line(vec![[0, 0], [3000, 0], [3000, 100], [0, 100], [0, 3000], [100, 3000], [100, 100]]),
                line(vec![[0, 0], [1, 1]]),
            ],
        };
        let sliced = slice_layer(&layer, parent, child, None);
        assert_eq!(
            sliced.features[0].geometry.to_vec(),
            vec![vec![[0, 0], [8448, 0]], vec![[8448, 400], [0, 400], [0, 8448]], vec![[400, 8448], [400, 400]],]
        );
        assert_eq!(sliced.features[1].geometry.to_vec(), vec![vec![[0, 0], [4, 4]]]);
    }

    #[test]
    fn overzoom_keeps_crossings_clip_edges_and_tile_label_buffer() {
        use crate::tile::TileId;
        let parent = TileId { z: 0, x: 0, y: 0 };
        let child = TileId { z: 1, x: 1, y: 0 };
        // In the parent's coordinates this child's clip is [1984,4160] × [-64,2112].
        // No vertex of the crossing line or surrounding polygon is inside.
        let feature = |ty, geometry| Feature {
            id: None,
            ty,
            properties: Properties::default(),
            geometry: Geometry::from_paths(geometry),
        };
        let layer = Layer {
            name: "l".into(),
            extent: 4096,
            features: vec![
                feature(GeomType::LineString, vec![vec![[0, 50], [10, 100]], vec![[1000, 100], [5000, 100]]]),
                feature(GeomType::Polygon, vec![vec![[0, -100], [5000, -100], [5000, 3000], [0, 3000], [0, -100]]]),
                feature(GeomType::Point, vec![vec![[1984, -64]], vec![[4160, 2112]], vec![[0, 0]], vec![[-1, 0]]]),
            ],
        };
        // Exercise the bounds check on both the first decode and a cached
        // sibling. The ready geometry below clips without the packed bounds.
        let packed = decode(&encode(std::slice::from_ref(&layer)), |_| true).unwrap();
        for tile in [child, TileId { x: 0, ..child }] {
            let sliced = |source: &Layer| {
                slice_layer(source, parent, tile, None)
                    .features
                    .into_iter()
                    .map(|f| f.geometry.to_vec())
                    .collect::<Vec<_>>()
            };
            assert_eq!(sliced(&packed[0]), sliced(&layer));
        }
        let camera = slice_layer(&layer, parent, child, None);
        assert_eq!(camera.features.len(), 3);
        assert_eq!(camera.features[0].geometry.to_vec(), vec![vec![[-256, 400], [8448, 400]]]);
        assert_eq!(camera.features[1].geometry.iter().next().unwrap().len(), 5);
        assert_eq!(camera.features[2].geometry.to_vec(), vec![vec![[-256, -256]], vec![[8448, 8448]]]);
        let tiled = slice_layer(&layer, parent, child, Some(1.0));
        assert_eq!(tiled.features[0].geometry.to_vec(), camera.features[0].geometry.to_vec());
        assert_eq!(tiled.features[2].geometry.to_vec(), vec![vec![[-256, -256]], vec![[8448, 8448]], vec![[-8192, 0]]]);
    }

    #[test]
    fn inline_points_do_not_shift_packed_neighbors() {
        let features = [vec![vec![[1, 2]], vec![[3, 4]]], vec![vec![[-65, 128]]], vec![vec![[5, 6]], vec![[7, 8]]]]
            .map(|paths| Feature {
                id: None,
                ty: GeomType::Point,
                properties: Properties::default(),
                geometry: Geometry::from_paths(paths),
            });
        let layer = Layer { name: "points".into(), extent: 4096, features: features.into() };
        let decoded = decode(&encode(std::slice::from_ref(&layer)), |_| true).unwrap();
        let output = &decoded[0].features;
        assert_eq!(output.len(), 3);
        std::assert_matches!(output[1].geometry, Geometry::Point([-65, 128]));
        for i in [0, 2] {
            std::assert_matches!(&output[i].geometry, Geometry::Packed(packed) if packed.cached().is_none());
        }
        let Geometry::Packed(first) = &output[0].geometry else { unreachable!() };
        let Geometry::Packed(last) = &output[2].geometry else { unreachable!() };
        assert_eq!(first.layer.slots, 2);
        let copy = output[0].geometry.clone();
        assert_eq!(copy.to_vec(), layer.features[0].geometry.to_vec());
        assert!(first.cached().is_some());
        assert!(last.cached().is_none());
        assert!(std::ptr::eq(copy.iter().next().unwrap(), output[0].geometry.iter().next().unwrap()));
        let parent = crate::tile::TileId { z: 0, x: 0, y: 0 };
        let child = crate::tile::TileId { z: 1, x: 0, y: 0 };
        let sliced = slice_layer(&decoded[0], parent, child, Some(1.0));
        std::assert_matches!(sliced.features[1].geometry, Geometry::Point([-260, 512]));
        for (expected, actual) in layer.features.iter().zip(output) {
            assert!(expected.geometry.iter().eq(actual.geometry.iter()));
        }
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
                    geometry: Geometry::Point([1, 2]),
                })
                .collect(),
        };
        let decoded = decode(&encode(&[layer]), |_| true).unwrap();
        for (f, expected) in decoded[0].features.iter().zip(ids) {
            let id = f.id.as_ref().unwrap();
            assert_eq!(id.wire_id(), Some(expected));
            std::assert_matches!(id.to_value(), Value::Number(n) if n == expected as f64);
        }
        assert_eq!(decoded[0].features.len(), ids.len());
        let text = FeatureId::from(Value::from("007"));
        std::assert_matches!(text.to_value(), Value::String(s) if &*s == "007");
        assert_eq!(text.wire_id(), None);
        for x in [-1., 0.5, f64::NAN, f64::INFINITY, u64::MAX as f64] {
            assert_eq!(FeatureId::Number(x).wire_id(), None);
        }
    }

    #[test]
    fn encoding_keeps_dictionary_order_and_resets_feature_tags() {
        let point = |key: &str, value: Value| {
            let mut props = Object::default();
            props.insert(key.into(), value);
            Feature {
                id: None,
                ty: GeomType::Point,
                properties: Properties::Object(Arc::new(props)),
                geometry: Geometry::Point([1, 2]),
            }
        };
        let layer = Layer {
            name: "tags".into(),
            extent: 4096,
            features: vec![
                point("z", Value::from("1")),
                point("a", Value::Number(1.)),
                point("a", Value::from("1")),
                point("skip", Value::Null),
                point("z", Value::Number(1.)),
            ],
        };
        let bytes = encode(&[layer]);
        let decoded = decode(&bytes, |_| true).unwrap();
        let tags = decoded[0].features.iter().map(|f| {
            let Properties::Tags(tags) = &f.properties else { panic!() };
            tags
        });
        let table = tags.clone().next().unwrap().table();
        assert_eq!(table.keys().collect::<Vec<_>>(), ["z", "a"]);
        assert_eq!(table.values().len(), 2);
        let pairs: Vec<_> = tags.map(|tags| tags.pairs().collect::<Vec<_>>()).collect();
        assert_eq!(pairs, [vec![(0, 0)], vec![(1, 1)], vec![(1, 0)], vec![], vec![(0, 1)]]);
        assert_eq!(encode(&decoded), bytes);
    }

    #[test]
    fn repeated_ring_closures_and_degenerate_paths_preserve_the_delta_cursor() {
        let [a, b, c, d] = [[0, 0], [10, 0], [10, 10], [0, 10]];
        let geom = Geometry::from_paths(vec![vec![], vec![a, a, b, b, c, a, a], vec![b, c, c, b], vec![d, a, c]]);
        let mut bytes = Vec::new();
        encode_geometry(&mut bytes, &geom, GeomType::Polygon);
        // The second MoveTo is relative to c. ClosePath and the discarded ring leave it there.
        assert_eq!(bytes, [9, 0, 0, 18, 20, 0, 0, 20, 15, 9, 19, 0, 18, 0, 19, 20, 20, 15]);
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
            geometry: Geometry::from_paths(geometry),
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
        assert_eq!(l.features[0].geometry.to_vec(), vec![vec![[1, 2]], vec![[-5, 6]]]);
        assert_eq!(l.features[1].geometry.to_vec(), vec![vec![[0, 0], [10, 10]]]);
        assert_eq!(l.features[2].geometry.to_vec(), vec![vec![[0, 0], [10, 0], [10, 10], [0, 0]]]);
        let p = &l.features[2].properties;
        std::assert_matches!(p.get("name").map(|v| v.to_value()), Some(Value::String(s)) if &*s == "a");
        std::assert_matches!(p.get("n").map(|v| v.to_value()), Some(Value::Number(-3.0)));
        std::assert_matches!(p.get("f").map(|v| v.to_value()), Some(Value::Number(1.5)));
        assert!(p.get("skip").is_none());
        std::assert_matches!(l.features[0].id, Some(FeatureId::Mvt(7)));
    }

    #[test]
    fn packed_bounds_any_point_in_and_store_avoid_full_decode() {
        let layer = Layer {
            name: "geom".into(),
            extent: 4096,
            features: vec![
                Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[100, 200], [500, 600], [900, 250]]]),
                },
                Feature {
                    id: None,
                    ty: GeomType::Polygon,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[10, 10], [40, 10], [40, 40], [10, 40], [10, 10]]]),
                },
                Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[700, 800]]]),
                },
            ],
        };
        let decoded = decode(&encode(&[layer]), |_| true).unwrap();
        let line = &decoded[0].features[0].geometry;
        let poly = &decoded[0].features[1].geometry;
        let pt = &decoded[0].features[2].geometry;

        // `bounds()` and `any_point_in()` stream packed commands without populating `LayerCommands::cache`.
        assert_eq!(line.bounds(), Some(([100, 200], [900, 600])));
        assert!(!line.any_point_in([0, 0, 99, 199]));
        assert!(line.any_point_in([100, 200, 900, 600]));
        assert!(!line.any_point_in([200, 300, 400, 500]));
        assert!(line.any_point_in([450, 550, 550, 650]));
        std::assert_matches!(line, Geometry::Packed(p) if p.cached().is_none() && p.cached_bounds().is_some());

        assert!(poly.any_point_in([0, 0, 50, 50]));
        assert!(!poly.any_point_in([15, 15, 35, 35]));
        assert_eq!(poly.bounds(), Some(([10, 10], [40, 40])));
        std::assert_matches!(poly, Geometry::Packed(p) if p.cached().is_none() && p.cached_bounds().is_some());

        // `HostShape::store()` keeps `Point` and `Packed` without eager decoding.
        let canonical = crate::expression::CanonicalTileId { z: 1, x: 0, y: 0 };
        let stored_line =
            crate::render::HostShape { geometry: line, ty: GeomType::LineString, scale: 2.0, tile: canonical }.store();
        let stored_pt =
            crate::render::HostShape { geometry: pt, ty: GeomType::Point, scale: 2.0, tile: canonical }.store();
        std::assert_matches!(stored_line.geometry, Geometry::Packed(ref p) if p.cached().is_none());
        std::assert_matches!(stored_pt.geometry, Geometry::Point([700, 800]));
    }

    #[test]
    fn scaled_paths_unless_streams_packed_without_caching_and_matches_iter() {
        let layer = Layer {
            name: "mix".into(),
            extent: 4096,
            features: vec![
                Feature {
                    id: None,
                    ty: GeomType::LineString,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[10, 20], [30, 40]], vec![[50, 60], [70, 80]]]),
                },
                Feature {
                    id: None,
                    ty: GeomType::Polygon,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[1, 1], [4, 1], [4, 4], [1, 4], [1, 1]]]),
                },
                Feature {
                    id: None,
                    ty: GeomType::Point,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[5, 6]]]),
                },
            ],
        };
        let decoded = decode(&encode(&[layer]), |_| true).unwrap();
        let mut pts = Vec::new();
        let mut offsets = Vec::new();
        for f in &decoded[0].features {
            let got = f.geometry.scaled_paths_unless(2.0, &mut pts, &mut offsets, None).unwrap();
            let was_uncached = matches!(&f.geometry, Geometry::Packed(p) if p.cached().is_none());
            let expected: Vec<Vec<[f64; 2]>> = f
                .geometry
                .iter()
                .map(|line| line.iter().map(|p| [p[0] as f64 * 2.0, p[1] as f64 * 2.0]).collect())
                .collect();
            assert_eq!(got, expected);
            if matches!(f.geometry, Geometry::Packed(_)) {
                assert!(was_uncached, "scaled_paths_unless must not populate LayerCommands::cache");
            }
            // Cached path produces identical output and respects rejection.
            assert_eq!(f.geometry.scaled_paths_unless(2.0, &mut pts, &mut offsets, None).unwrap(), expected);
            assert!(f.geometry.scaled_paths_unless(2.0, &mut pts, &mut offsets, Some(|_| true)).is_none());
        }
        // Pure-point layer skips allocating LayerCommands while keeping all points intact.
        let pts_only = Layer {
            name: "pts".into(),
            extent: 4096,
            features: vec![
                Feature {
                    id: Some(FeatureId::Mvt(1)),
                    ty: GeomType::Point,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[12, 34]]]),
                },
                Feature {
                    id: Some(FeatureId::Mvt(2)),
                    ty: GeomType::Point,
                    properties: Properties::default(),
                    geometry: Geometry::from_paths(vec![vec![[56, 78]]]),
                },
            ],
        };
        let decoded_pts = decode(&encode(&[pts_only]), |_| true).unwrap();
        assert_eq!(decoded_pts[0].features.len(), 2);
        std::assert_matches!(decoded_pts[0].features[0].geometry, Geometry::Point([12, 34]));
        std::assert_matches!(decoded_pts[0].features[1].geometry, Geometry::Point([56, 78]));
    }
}
