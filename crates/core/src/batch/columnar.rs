//! Contiguous columnar input for projected batches (Rust slices and `MLCB` binary wire format).
//!
//! Validates all lengths, monotonic offsets, coordinate finiteness, ring closure, ID uniqueness,
//! and attribute encodings once per batch before mutating renderer state. Attributes are packed
//! into a single shared [`ex::TagTable`] per batch (or patch) while distinguishing missing keys
//! (`["has", k] == false`) from explicit JSON nulls (`["has", k] == true, ["get", k] == null`).
use super::{BatchUpdate, NOWHERE, P, Row, union};
use crate::{
    Error, Renderer,
    expression::{self as ex, TagTable, TagValue},
    hash::HashSet,
    mvt::{FeatureId, GeomType},
    render::BucketFeature,
};
use std::sync::Arc;

const MAGIC: &[u8; 4] = b"MLCB";
const VERSION: u8 = 1;
const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;

/// Geometry kind for features in a [`ColumnarBatch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ColumnarGeometryKind {
    LineString = 1,
    MultiLineString = 2,
    Polygon = 3,
    MultiPolygon = 4,
}

impl ColumnarGeometryKind {
    fn from_byte(b: u8) -> Result<Self, Error> {
        match b {
            1 => Ok(Self::LineString),
            2 => Ok(Self::MultiLineString),
            3 => Ok(Self::Polygon),
            4 => Ok(Self::MultiPolygon),
            _ => Err(Error::Style(format!("columnar batch: unknown geometry kind {b}"))),
        }
    }
}

/// Uniform or per-feature geometry kinds in a [`ColumnarBatch`].
#[derive(Clone, Copy, Debug)]
pub enum ColumnarGeomTypes<'a> {
    Uniform(ColumnarGeometryKind),
    /// One byte per feature matching [`ColumnarGeometryKind`] discriminants (`1..=4`).
    PerFeature(&'a [u8]),
}

/// Contiguous feature IDs (safe 53-bit integers or UTF-8 strings).
#[derive(Clone, Copy, Debug)]
pub enum ColumnarIds<'a> {
    /// Safe integer IDs (`|id| <= 2^53 - 1`, matching GeoJSON / JS safe integers).
    Int64(&'a [i64]),
    /// Monotonic `u32` byte offsets (`len == count + 1`, `offsets[0] == 0`) into `bytes`.
    Strings { offsets: &'a [u32], bytes: &'a [u8] },
}

impl<'a> ColumnarIds<'a> {
    pub const EMPTY: Self = Self::Int64(&[]);

    fn len(&self) -> usize {
        match self {
            Self::Int64(ids) => ids.len(),
            Self::Strings { offsets, .. } => offsets.len().saturating_sub(1),
        }
    }
}

/// Contiguous typed values for one attribute column.
#[derive(Clone, Copy, Debug)]
pub enum ColumnarValues<'a> {
    /// LSB-first packed bits (`ceil(feature_count / 8)` bytes).
    Bool(&'a [u8]),
    Int64(&'a [i64]),
    Float64(&'a [f64]),
    /// Monotonic `u32` byte offsets (`len == feature_count + 1`, `offsets[0] == 0`) into `bytes`.
    String {
        offsets: &'a [u32],
        bytes: &'a [u8],
    },
}

/// One typed attribute column with optional presence and null bitmaps.
///
/// For row `i`:
/// - `present` is `None` or bit `i` is `1` → key exists on the feature; bit `i == 0` → key is absent.
/// - When present, `nulls` is `Some` and bit `i` is `1` → explicit `null`; otherwise typed value.
#[derive(Clone, Copy, Debug)]
pub struct ColumnarColumn<'a> {
    pub name: &'a str,
    pub present: Option<&'a [u8]>,
    pub nulls: Option<&'a [u8]>,
    pub values: ColumnarValues<'a>,
}

/// Zero-copy borrowed columnar view of projected features in the output CRS (`[east, north]`).
#[derive(Clone, Copy, Debug)]
pub struct ColumnarBatch<'a> {
    pub feature_count: usize,
    pub geom_types: ColumnarGeomTypes<'a>,
    /// Optional feature-level offsets (`len == feature_count + 1`).
    /// When `None`, each feature owns exactly one entry in `polygon_offsets` (if present) or `path_offsets`.
    pub feature_offsets: Option<&'a [u32]>,
    /// Optional polygon-level offsets (`len == polygon_count + 1`) into `path_offsets`.
    /// Required when any feature is a `MultiPolygon`.
    pub polygon_offsets: Option<&'a [u32]>,
    /// Monotonic vertex offsets (`len == path_count + 1`, `path_offsets[0] == 0`) into `coords` (in points, not scalars).
    pub path_offsets: &'a [u32],
    /// Interleaved `[x0, y0, x1, y1, ...]` coordinates in output CRS units.
    pub coords: &'a [f64],
    pub ids: ColumnarIds<'a>,
    pub columns: &'a [ColumnarColumn<'a>],
}

#[inline]
fn bit(bytes: &[u8], i: usize) -> bool {
    (bytes[i >> 3] >> (i & 7)) & 1 != 0
}

fn check_offsets(name: &str, offsets: &[u32], expected_len: usize, max_end: usize) -> Result<(), Error> {
    if offsets.len() != expected_len {
        return Err(Error::Style(format!(
            "columnar batch: {name} length {} does not match expected {expected_len}",
            offsets.len()
        )));
    }
    if offsets[0] != 0 {
        return Err(Error::Style(format!("columnar batch: {name} must start at 0")));
    }
    let mut prev = 0u32;
    for &next in &offsets[1..] {
        if next < prev {
            return Err(Error::Style(format!("columnar batch: {name} must be monotonic")));
        }
        prev = next;
    }
    if prev as usize > max_end {
        return Err(Error::Style(format!("columnar batch: {name} end {prev} exceeds backing length {max_end}")));
    }
    Ok(())
}

fn decode_ids(ids: ColumnarIds<'_>, expected: Option<usize>) -> Result<Vec<FeatureId>, Error> {
    match ids {
        ColumnarIds::Int64(slice) => {
            if let Some(n) = expected
                && slice.len() != n
            {
                return Err(Error::Style(format!(
                    "columnar batch: id count {} does not match feature count {n}",
                    slice.len()
                )));
            }
            let mut out = Vec::with_capacity(slice.len());
            for &id in slice {
                if !(-MAX_SAFE_INT..=MAX_SAFE_INT).contains(&id) {
                    return Err(Error::Style("untiled features require string or safe integer IDs".into()));
                }
                out.push(FeatureId::Number(id as f64));
            }
            Ok(out)
        }
        ColumnarIds::Strings { offsets, bytes } => {
            if offsets.is_empty() {
                if expected.is_some_and(|n| n != 0) {
                    return Err(Error::Style("columnar batch: empty string id offsets".into()));
                }
                return Ok(Vec::new());
            }
            let count = offsets.len() - 1;
            if let Some(n) = expected
                && count != n
            {
                return Err(Error::Style(format!("columnar batch: id count {count} does not match feature count {n}")));
            }
            check_offsets("id_offsets", offsets, count + 1, bytes.len())?;
            let mut out = Vec::with_capacity(count);
            for w in offsets.windows(2) {
                let slice = &bytes[w[0] as usize..w[1] as usize];
                let s = std::str::from_utf8(slice)
                    .map_err(|_| Error::Style("columnar batch: invalid UTF-8 in string ID".into()))?;
                out.push(FeatureId::Other(Arc::new(ex::Value::String(Arc::from(s)))));
            }
            Ok(out)
        }
    }
}

/// Validate all slices/offsets once and materialize `Row`s backed by one shared [`TagTable`].
pub(super) fn build_rows(batch: &ColumnarBatch<'_>) -> Result<Vec<Arc<Row>>, Error> {
    let n = batch.feature_count;
    let bitmap_len = n.div_ceil(8);

    // 1. Validate geometry kinds and coordinate buffer.
    if !batch.coords.len().is_multiple_of(2) {
        return Err(Error::Style("columnar batch: coords length must be even".into()));
    }
    let point_count = batch.coords.len() / 2;
    if batch.coords.iter().any(|v| !v.is_finite()) {
        return Err(Error::Style("columnar batch: non-finite coordinate".into()));
    }
    if let ColumnarGeomTypes::PerFeature(kinds) = batch.geom_types {
        if kinds.len() != n {
            return Err(Error::Style(format!(
                "columnar batch: geom_types length {} does not match feature count {n}",
                kinds.len()
            )));
        }
        for &b in kinds {
            ColumnarGeometryKind::from_byte(b)?;
        }
    }

    // 2. Validate hierarchy offsets once.
    if n == 0 {
        if batch.ids.len() != 0 {
            return Err(Error::Style("columnar batch: non-empty IDs for empty batch".into()));
        }
        validate_columns(batch.columns, 0, 0)?;
        return Ok(Vec::new());
    }
    if batch.path_offsets.is_empty() {
        return Err(Error::Style("columnar batch: path_offsets must not be empty".into()));
    }
    let path_count = batch.path_offsets.len() - 1;
    check_offsets("path_offsets", batch.path_offsets, path_count + 1, point_count)?;

    if let Some(poly_offsets) = batch.polygon_offsets {
        if poly_offsets.is_empty() {
            return Err(Error::Style("columnar batch: polygon_offsets must not be empty".into()));
        }
        let poly_count = poly_offsets.len() - 1;
        check_offsets("polygon_offsets", poly_offsets, poly_count + 1, path_count)?;
        if let Some(feat_offsets) = batch.feature_offsets {
            check_offsets("feature_offsets", feat_offsets, n + 1, poly_count)?;
        } else if poly_count < n {
            return Err(Error::Style(format!(
                "columnar batch: implicit feature_offsets requires at least {n} polygon entries, got {poly_count}"
            )));
        }
    } else if let Some(feat_offsets) = batch.feature_offsets {
        check_offsets("feature_offsets", feat_offsets, n + 1, path_count)?;
    } else if path_count < n {
        return Err(Error::Style(format!(
            "columnar batch: implicit feature_offsets requires at least {n} paths, got {path_count}"
        )));
    }

    // 3. Validate IDs and columns once before building rows.
    let ids = decode_ids(batch.ids, Some(n))?;
    validate_columns(batch.columns, n, bitmap_len)?;

    // 4. Build one shared TagTable for the whole batch (zero per-feature Object/HashMap allocations).
    let (table, tag_ranges) = build_tag_table(batch.columns, n);

    // 5. Materialize rows with per-feature geometry checks (ring closure, min points).
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let kind = match batch.geom_types {
            ColumnarGeomTypes::Uniform(k) => k,
            ColumnarGeomTypes::PerFeature(kinds) => ColumnarGeometryKind::from_byte(kinds[i])?,
        };
        let (f_start, f_end) = match batch.feature_offsets {
            Some(off) => (off[i] as usize, off[i + 1] as usize),
            None => (i, i + 1),
        };
        if f_start >= f_end {
            return Err(Error::Style("columnar batch: empty feature geometry".into()));
        }

        let (ty, multi) = match kind {
            ColumnarGeometryKind::LineString => (GeomType::LineString, false),
            ColumnarGeometryKind::MultiLineString => (GeomType::LineString, true),
            ColumnarGeometryKind::Polygon => (GeomType::Polygon, false),
            ColumnarGeometryKind::MultiPolygon => (GeomType::Polygon, true),
        };

        let mut paths = Vec::new();
        let mut polygons = Vec::new();
        let mut bounds = NOWHERE;

        let read_path = |p_idx: usize, bounds: &mut [f64; 4]| -> Result<Vec<P>, Error> {
            let v0 = batch.path_offsets[p_idx] as usize;
            let v1 = batch.path_offsets[p_idx + 1] as usize;
            let count = v1 - v0;
            let min_pts = if ty == GeomType::Polygon { 4 } else { 2 };
            if count < min_pts {
                return Err(Error::Style("untiled features: expected a line or a closed polygon ring".into()));
            }
            let mut pts = Vec::with_capacity(count);
            for k in v0..v1 {
                let p = [batch.coords[2 * k], batch.coords[2 * k + 1]];
                *bounds = union(*bounds, [p[0], p[1], p[0], p[1]]);
                pts.push(p);
            }
            if ty == GeomType::Polygon && pts.first() != pts.last() {
                return Err(Error::Style("untiled features: expected a line or a closed polygon ring".into()));
            }
            Ok(pts)
        };

        if let Some(poly_offsets) = batch.polygon_offsets {
            match kind {
                ColumnarGeometryKind::LineString => {
                    if f_end - f_start != 1 {
                        return Err(Error::Style("columnar batch: LineString must have exactly 1 part".into()));
                    }
                    let p0 = poly_offsets[f_start] as usize;
                    let p1 = poly_offsets[f_start + 1] as usize;
                    if p1 - p0 != 1 {
                        return Err(Error::Style("columnar batch: LineString must have exactly 1 path".into()));
                    }
                    paths.push(read_path(p0, &mut bounds)?);
                }
                ColumnarGeometryKind::MultiLineString => {
                    for part in f_start..f_end {
                        let p0 = poly_offsets[part] as usize;
                        let p1 = poly_offsets[part + 1] as usize;
                        if p0 >= p1 {
                            return Err(Error::Style("columnar batch: empty MultiLineString part".into()));
                        }
                        for p_idx in p0..p1 {
                            paths.push(read_path(p_idx, &mut bounds)?);
                        }
                    }
                }
                ColumnarGeometryKind::Polygon => {
                    if f_end - f_start != 1 {
                        return Err(Error::Style("columnar batch: Polygon must have exactly 1 polygon part".into()));
                    }
                    let p0 = poly_offsets[f_start] as usize;
                    let p1 = poly_offsets[f_start + 1] as usize;
                    if p0 >= p1 {
                        return Err(Error::Style("untiled features: missing exterior ring".into()));
                    }
                    polygons.push(0);
                    paths.reserve(p1 - p0);
                    for p_idx in p0..p1 {
                        paths.push(read_path(p_idx, &mut bounds)?);
                    }
                }
                ColumnarGeometryKind::MultiPolygon => {
                    polygons.reserve(f_end - f_start);
                    for part in f_start..f_end {
                        let p0 = poly_offsets[part] as usize;
                        let p1 = poly_offsets[part + 1] as usize;
                        if p0 >= p1 {
                            return Err(Error::Style("untiled features: missing exterior ring".into()));
                        }
                        polygons.push(paths.len());
                        for p_idx in p0..p1 {
                            paths.push(read_path(p_idx, &mut bounds)?);
                        }
                    }
                }
            }
        } else {
            match kind {
                ColumnarGeometryKind::LineString => {
                    if f_end - f_start != 1 {
                        return Err(Error::Style("columnar batch: LineString must have exactly 1 path".into()));
                    }
                    paths.push(read_path(f_start, &mut bounds)?);
                }
                ColumnarGeometryKind::MultiLineString => {
                    paths.reserve(f_end - f_start);
                    for p_idx in f_start..f_end {
                        paths.push(read_path(p_idx, &mut bounds)?);
                    }
                }
                ColumnarGeometryKind::Polygon => {
                    polygons.push(0);
                    paths.reserve(f_end - f_start);
                    for p_idx in f_start..f_end {
                        paths.push(read_path(p_idx, &mut bounds)?);
                    }
                }
                ColumnarGeometryKind::MultiPolygon => {
                    return Err(Error::Style("columnar batch: MultiPolygon requires polygon_offsets".into()));
                }
            }
        }

        let properties = match (&table, &tag_ranges) {
            (Some(tbl), Some(ranges)) => {
                let (start, end) = ranges[i];
                if start == end { ex::Properties::default() } else { ex::Properties::tags(Arc::clone(tbl), start..end) }
            }
            _ => ex::Properties::default(),
        };
        let id = Some(ids[i].clone());
        let mut feature = ex::Feature::new(properties);
        feature.id = id.as_ref().map(FeatureId::to_value);
        feature.geometry_type =
            Some(if ty == GeomType::Polygon { ex::GeometryType::Polygon } else { ex::GeometryType::LineString });
        let feature = BucketFeature { spatial: None, feature, id, ty, sort_key: 0., index: 0 };
        rows.push(Arc::new(Row { feature, paths, polygons, multi, bounds }));
    }
    Ok(rows)
}

fn validate_columns(columns: &[ColumnarColumn<'_>], n: usize, bitmap_len: usize) -> Result<(), Error> {
    let mut names = HashSet::default();
    for col in columns {
        if !names.insert(col.name) {
            return Err(Error::Style(format!("columnar batch: duplicate column name '{}'", col.name)));
        }
        if let Some(p) = col.present
            && p.len() != bitmap_len
        {
            return Err(Error::Style(format!(
                "columnar batch: column '{}' present bitmap length {} != {bitmap_len}",
                col.name,
                p.len()
            )));
        }
        if let Some(nulls) = col.nulls
            && nulls.len() != bitmap_len
        {
            return Err(Error::Style(format!(
                "columnar batch: column '{}' null bitmap length {} != {bitmap_len}",
                col.name,
                nulls.len()
            )));
        }
        match col.values {
            ColumnarValues::Bool(bits) => {
                if bits.len() != bitmap_len {
                    return Err(Error::Style(format!(
                        "columnar batch: bool column '{}' length {} != {bitmap_len}",
                        col.name,
                        bits.len()
                    )));
                }
            }
            ColumnarValues::Int64(vals) => {
                if vals.len() != n {
                    return Err(Error::Style(format!(
                        "columnar batch: int64 column '{}' length {} != {n}",
                        col.name,
                        vals.len()
                    )));
                }
            }
            ColumnarValues::Float64(vals) => {
                if vals.len() != n {
                    return Err(Error::Style(format!(
                        "columnar batch: float64 column '{}' length {} != {n}",
                        col.name,
                        vals.len()
                    )));
                }
                for (i, &v) in vals.iter().enumerate() {
                    let present = col.present.is_none_or(|b| bit(b, i));
                    let is_null = col.nulls.is_some_and(|b| bit(b, i));
                    if present && !is_null && !v.is_finite() {
                        return Err(Error::Style(format!(
                            "columnar batch: non-finite float64 in column '{}' at row {i}",
                            col.name
                        )));
                    }
                }
            }
            ColumnarValues::String { offsets, bytes } => {
                if n == 0 {
                    if offsets.len() > 1 || (!offsets.is_empty() && offsets[0] != 0) {
                        return Err(Error::Style(format!(
                            "columnar batch: invalid empty string column '{}'",
                            col.name
                        )));
                    }
                } else {
                    check_offsets("string_offsets", offsets, n + 1, bytes.len())?;
                    for i in 0..n {
                        let present = col.present.is_none_or(|b| bit(b, i));
                        let is_null = col.nulls.is_some_and(|b| bit(b, i));
                        if present && !is_null {
                            let s = &bytes[offsets[i] as usize..offsets[i + 1] as usize];
                            if std::str::from_utf8(s).is_err() {
                                return Err(Error::Style(format!(
                                    "columnar batch: invalid UTF-8 in column '{}' at row {i}",
                                    col.name
                                )));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Pack validated attribute columns into one shared `TagTable`.
///
/// Reuses fixed slots for `Null`, `Bool(false)`, `Bool(true)` and deduplicates repeated string
/// values per column so large categorical columns (e.g. colors, zone names) allocate once per
/// distinct string instead of once per feature.
fn build_tag_table(columns: &[ColumnarColumn<'_>], n: usize) -> (Option<Arc<TagTable>>, Option<Vec<(u32, u32)>>) {
    if columns.is_empty() || n == 0 {
        return (None, None);
    }
    let keys: Vec<Arc<str>> = columns.iter().map(|c| Arc::from(c.name)).collect();
    // Fixed shared entries: 0 = Null, 1 = Bool(false), 2 = Bool(true).
    let mut values: Vec<TagValue> = vec![TagValue::Null, TagValue::Bool(false), TagValue::Bool(true)];
    const NULL_IDX: u32 = 0;
    const FALSE_IDX: u32 = 1;
    const TRUE_IDX: u32 = 2;

    // Pre-intern per-column value indices for non-bool columns so tags stay sequential per row.
    enum ColIndex {
        Bool,
        PerRow(Vec<u32>),
    }
    let mut col_indices = Vec::with_capacity(columns.len());
    for col in columns {
        match col.values {
            ColumnarValues::Bool(_) => col_indices.push(ColIndex::Bool),
            ColumnarValues::Int64(vals) => {
                let mut idx = vec![NULL_IDX; n];
                for (i, &v) in vals.iter().enumerate() {
                    if col.present.is_none_or(|b| bit(b, i)) && !col.nulls.is_some_and(|b| bit(b, i)) {
                        idx[i] = values.len() as u32;
                        values.push(TagValue::Number(v as f64));
                    }
                }
                col_indices.push(ColIndex::PerRow(idx));
            }
            ColumnarValues::Float64(vals) => {
                let mut idx = vec![NULL_IDX; n];
                for (i, &v) in vals.iter().enumerate() {
                    if col.present.is_none_or(|b| bit(b, i)) && !col.nulls.is_some_and(|b| bit(b, i)) {
                        idx[i] = values.len() as u32;
                        values.push(TagValue::Number(v));
                    }
                }
                col_indices.push(ColIndex::PerRow(idx));
            }
            ColumnarValues::String { offsets, bytes } => {
                let mut intern: crate::HashMap<&str, u32> = Default::default();
                let mut idx = vec![NULL_IDX; n];
                for i in 0..n {
                    if col.present.is_none_or(|b| bit(b, i)) && !col.nulls.is_some_and(|b| bit(b, i)) {
                        let s = std::str::from_utf8(&bytes[offsets[i] as usize..offsets[i + 1] as usize])
                            .expect("validated UTF-8");
                        let val_idx = *intern.entry(s).or_insert_with(|| {
                            let id = values.len() as u32;
                            values.push(TagValue::String(Arc::from(s)));
                            id
                        });
                        idx[i] = val_idx;
                    }
                }
                col_indices.push(ColIndex::PerRow(idx));
            }
        }
    }

    let mut tags: Vec<u32> = Vec::with_capacity(n * columns.len() * 2);
    let mut ranges = Vec::with_capacity(n);
    for i in 0..n {
        let start = tags.len() as u32;
        for (c, col) in columns.iter().enumerate() {
            if let Some(present) = col.present
                && !bit(present, i)
            {
                continue;
            }
            let val_idx = if col.nulls.is_some_and(|b| bit(b, i)) {
                NULL_IDX
            } else {
                match (&col.values, &col_indices[c]) {
                    (ColumnarValues::Bool(bits), ColIndex::Bool) => {
                        if bit(bits, i) {
                            TRUE_IDX
                        } else {
                            FALSE_IDX
                        }
                    }
                    (_, ColIndex::PerRow(idx)) => idx[i],
                    _ => unreachable!(),
                }
            };
            tags.push(c as u32);
            tags.push(val_idx);
        }
        ranges.push((start, tags.len() as u32));
    }
    values.shrink_to_fit();
    tags.shrink_to_fit();
    (Some(Arc::new(TagTable::from_tags(keys, values, tags))), Some(ranges))
}

impl Renderer {
    /// Attach projected features from contiguous columnar buffers for CPU and WebGPU frames.
    /// Returns the revision for the next edit.
    pub fn set_batch_columnar(
        &mut self,
        source: &str,
        projjson: &str,
        batch: &ColumnarBatch<'_>,
    ) -> Result<u32, Error> {
        let rows = build_rows(batch)?;
        self.install_batch(source, projjson, rows)
    }

    /// Apply a revision-checked patch from contiguous columnar upsert and remove buffers.
    /// All validation precedes mutation; a stale revision leaves the batch untouched.
    pub fn edit_batch_columnar(
        &mut self,
        source: &str,
        base: u32,
        upsert: &ColumnarBatch<'_>,
        remove: ColumnarIds<'_>,
    ) -> Result<u32, Error> {
        self.check_patch_target(source, base)?;
        let rows = build_rows(upsert)?;
        let remove_ids = decode_ids(remove, None)?;
        self.patch_batch_ids(source, base, rows, remove_ids)
    }

    /// Apply a binary `MLCB` v1 columnar batch message (snapshot, revisioned patch, detach,
    /// or streamed begin/append/commit/abort). Returns the new revision (or 0 for detach/intermediate parts).
    #[doc(hidden)]
    pub fn apply_batch_columnar(&mut self, bytes: &[u8]) -> Result<u32, Error> {
        // Take pending staged import before decoding so a malformed message aborts it cleanly.
        let pending = self.batch_state.take_importing();
        let mut cur = Cursor::new(bytes);
        let magic = cur.take_bytes(4)?;
        if magic != MAGIC {
            return Err(Error::Style("columnar batch: invalid magic".into()));
        }
        let version = cur.u8()?;
        if version != VERSION {
            return Err(Error::Style(format!("columnar batch: unsupported version {version}")));
        }
        let op = cur.u8()?;
        let flags = cur.u8()?;
        let reserved = cur.u8()?;
        if flags != 0 || reserved != 0 {
            return Err(Error::Style("columnar batch: non-zero header flags".into()));
        }
        let source = cur.str()?;
        match op {
            // Snapshot
            1 => {
                let crs = cur.str()?;
                let rows = decode_table(&mut cur)?;
                cur.finish()?;
                self.install_batch(source, crs, rows)
            }
            // Patch
            2 => {
                let base = cur.u32()?;
                let remove_ids = decode_id_list(&mut cur)?;
                let rows = decode_table(&mut cur)?;
                cur.finish()?;
                self.patch_batch_ids(source, base, rows, remove_ids)
            }
            // Detach
            3 => {
                cur.finish()?;
                if pending.is_some() {
                    return Err(Error::Style("invalid batch import sequence".into()));
                }
                self.remove_batch(source);
                Ok(0)
            }
            // Streamed Begin
            4 => {
                let crs = cur.str()?;
                cur.finish()?;
                if pending.is_some() {
                    return Err(Error::Style("invalid batch import sequence".into()));
                }
                self.batch_state.begin_import(source.to_string(), crs.to_string());
                Ok(0)
            }
            // Streamed Append
            5 => {
                let rows = decode_table(&mut cur)?;
                cur.finish()?;
                let Some(mut import) = pending.filter(|imp| imp.source == source) else {
                    return Err(Error::Style("invalid batch import sequence".into()));
                };
                import.rows.extend(rows);
                self.batch_state.set_importing(import);
                Ok(0)
            }
            // Streamed Commit
            6 => {
                cur.finish()?;
                let Some(import) = pending.filter(|imp| imp.source == source) else {
                    return Err(Error::Style("invalid batch import sequence".into()));
                };
                self.install_batch(source, &import.crs, import.rows)
            }
            // Streamed Abort
            7 => {
                cur.finish()?;
                Ok(0)
            }
            _ => Err(Error::Style(format!("columnar batch: unknown op {op}"))),
        }
    }
}

impl Renderer {
    fn check_patch_target(&self, source: &str, base: u32) -> Result<(), Error> {
        let Some(batch) = self.sources.get(source).and_then(|src| src.batch()) else {
            return Err(Error::Style(format!("no untiled features in {source}")));
        };
        if batch.revision != base {
            return Err(Error::Style(format!("stale batch revision for {source}")));
        }
        Ok(())
    }

    pub(super) fn patch_batch_ids(
        &mut self,
        source: &str,
        base: u32,
        rows: Vec<Arc<Row>>,
        remove_ids: Vec<FeatureId>,
    ) -> Result<u32, Error> {
        self.check_patch_target(source, base)?;
        let mut ids: HashSet<_> = rows.iter().filter_map(|r| super::key(r)).collect();
        if ids.len() != rows.len() {
            return Err(Error::Style("duplicate batch feature ID".into()));
        }
        let mut removed = Vec::with_capacity(remove_ids.len());
        for fid in remove_ids {
            let id = fid.state_key().into_owned();
            if !ids.insert(id.clone()) {
                return Err(Error::Style(format!("duplicate batch edit for ID {id}")));
            }
            removed.push(id);
        }
        let revision = self.batch_state.advance()?;
        self.batch_state.clear_importing();
        let Some(crate::source::SourceStorage::Batch(batch)) = self.sources.get_mut(source).map(|src| &mut src.storage)
        else {
            unreachable!("checked before");
        };
        batch.edit(BatchUpdate { upsert: rows, remove: removed });
        batch.revision = revision;
        self.invalidate_frame();
        Ok(revision)
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take_bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(n).ok_or_else(|| Error::Style("columnar batch: length overflow".into()))?;
        if end > self.bytes.len() {
            return Err(Error::Style("columnar batch: unexpected end of buffer".into()));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take_bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.take_bytes(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take_bytes(4)?.try_into().unwrap()))
    }

    fn str(&mut self) -> Result<&'a str, Error> {
        let len = self.u32()? as usize;
        let bytes = self.take_bytes(len)?;
        std::str::from_utf8(bytes).map_err(|_| Error::Style("columnar batch: invalid UTF-8 string".into()))
    }

    fn u32_vec(&mut self, count: usize) -> Result<Vec<u32>, Error> {
        let byte_len = count.checked_mul(4).ok_or_else(|| Error::Style("columnar batch: length overflow".into()))?;
        let raw = self.take_bytes(byte_len)?;
        Ok(raw.as_chunks::<4>().0.iter().copied().map(u32::from_le_bytes).collect())
    }

    fn i64_vec(&mut self, count: usize) -> Result<Vec<i64>, Error> {
        let byte_len = count.checked_mul(8).ok_or_else(|| Error::Style("columnar batch: length overflow".into()))?;
        let raw = self.take_bytes(byte_len)?;
        Ok(raw.as_chunks::<8>().0.iter().copied().map(i64::from_le_bytes).collect())
    }

    fn f64_vec(&mut self, count: usize) -> Result<Vec<f64>, Error> {
        let byte_len = count.checked_mul(8).ok_or_else(|| Error::Style("columnar batch: length overflow".into()))?;
        let raw = self.take_bytes(byte_len)?;
        Ok(raw.as_chunks::<8>().0.iter().copied().map(f64::from_le_bytes).collect())
    }

    fn finish(&self) -> Result<(), Error> {
        if self.pos != self.bytes.len() {
            return Err(Error::Style("columnar batch: trailing bytes in buffer".into()));
        }
        Ok(())
    }
}

fn decode_id_list(cur: &mut Cursor<'_>) -> Result<Vec<FeatureId>, Error> {
    let count = cur.u32()? as usize;
    let id_kind = cur.u8()?;
    if count == 0 {
        if !matches!(id_kind, 0..=2) {
            return Err(Error::Style(format!("columnar batch: invalid id kind {id_kind}")));
        }
        return Ok(Vec::new());
    }
    match id_kind {
        1 => {
            let vals = cur.i64_vec(count)?;
            decode_ids(ColumnarIds::Int64(&vals), Some(count))
        }
        2 => {
            let offsets = cur.u32_vec(count + 1)?;
            let byte_len = cur.u32()? as usize;
            let bytes = cur.take_bytes(byte_len)?;
            decode_ids(ColumnarIds::Strings { offsets: &offsets, bytes }, Some(count))
        }
        _ => Err(Error::Style(format!("columnar batch: invalid id kind {id_kind}"))),
    }
}

enum OwnedColValues<'a> {
    Bool(&'a [u8]),
    Int64(Vec<i64>),
    Float64(Vec<f64>),
    String { offsets: Vec<u32>, bytes: &'a [u8] },
}

struct OwnedColumn<'a> {
    name: &'a str,
    present: Option<&'a [u8]>,
    nulls: Option<&'a [u8]>,
    values: OwnedColValues<'a>,
}

fn decode_table(cur: &mut Cursor<'_>) -> Result<Vec<Arc<Row>>, Error> {
    let feature_count = cur.u32()? as usize;
    let geom_mode = cur.u8()?;
    let table_flags = cur.u8()?;
    let id_kind = cur.u8()?;
    let reserved = cur.u8()?;
    let col_count = cur.u16()? as usize;
    if (table_flags & !0x03) != 0 || reserved != 0 {
        return Err(Error::Style("columnar batch: invalid table flags".into()));
    }
    let has_feature_offsets = (table_flags & 0x01) != 0;
    let has_polygon_offsets = (table_flags & 0x02) != 0;

    let geom_types = match geom_mode {
        0 => ColumnarGeomTypes::PerFeature(cur.take_bytes(feature_count)?),
        1..=4 => ColumnarGeomTypes::Uniform(ColumnarGeometryKind::from_byte(geom_mode)?),
        _ => return Err(Error::Style(format!("columnar batch: invalid geom_mode {geom_mode}"))),
    };

    let (feature_offsets, polygon_offsets, path_offsets, coords) = if feature_count == 0 {
        (None, None, Vec::new(), Vec::new())
    } else {
        let f_off = if has_feature_offsets { Some(cur.u32_vec(feature_count + 1)?) } else { None };
        let p_off = if has_polygon_offsets {
            let poly_count = cur.u32()? as usize;
            Some(cur.u32_vec(poly_count + 1)?)
        } else {
            None
        };
        let path_count = cur.u32()? as usize;
        let paths = cur.u32_vec(path_count + 1)?;
        let point_count = cur.u32()? as usize;
        let coord_scalars =
            point_count.checked_mul(2).ok_or_else(|| Error::Style("columnar batch: point count overflow".into()))?;
        let coords = cur.f64_vec(coord_scalars)?;
        (f_off, p_off, paths, coords)
    };

    let (int_ids, str_id_offsets, str_id_bytes) = if feature_count == 0 {
        if !matches!(id_kind, 0..=2) {
            return Err(Error::Style(format!("columnar batch: invalid id kind {id_kind}")));
        }
        (Vec::new(), Vec::new(), &[][..])
    } else {
        match id_kind {
            1 => (cur.i64_vec(feature_count)?, Vec::new(), &[][..]),
            2 => {
                let offsets = cur.u32_vec(feature_count + 1)?;
                let byte_len = cur.u32()? as usize;
                let bytes = cur.take_bytes(byte_len)?;
                (Vec::new(), offsets, bytes)
            }
            _ => return Err(Error::Style(format!("columnar batch: invalid id kind {id_kind}"))),
        }
    };

    let bitmap_len = feature_count.div_ceil(8);
    let mut owned_cols = Vec::with_capacity(col_count);
    for _ in 0..col_count {
        let name = cur.str()?;
        let col_type = cur.u8()?;
        let col_flags = cur.u8()?;
        if (col_flags & !0x03) != 0 {
            return Err(Error::Style("columnar batch: invalid column flags".into()));
        }
        let present = if (col_flags & 0x01) != 0 { Some(cur.take_bytes(bitmap_len)?) } else { None };
        let nulls = if (col_flags & 0x02) != 0 { Some(cur.take_bytes(bitmap_len)?) } else { None };
        let values = match col_type {
            1 => OwnedColValues::Bool(cur.take_bytes(bitmap_len)?),
            2 => OwnedColValues::Int64(cur.i64_vec(feature_count)?),
            3 => OwnedColValues::Float64(cur.f64_vec(feature_count)?),
            4 => {
                if feature_count == 0 {
                    OwnedColValues::String { offsets: Vec::new(), bytes: &[] }
                } else {
                    let offsets = cur.u32_vec(feature_count + 1)?;
                    let byte_len = cur.u32()? as usize;
                    let bytes = cur.take_bytes(byte_len)?;
                    OwnedColValues::String { offsets, bytes }
                }
            }
            _ => return Err(Error::Style(format!("columnar batch: unknown column type {col_type}"))),
        };
        owned_cols.push(OwnedColumn { name, present, nulls, values });
    }

    let columns: Vec<ColumnarColumn<'_>> = owned_cols
        .iter()
        .map(|c| ColumnarColumn {
            name: c.name,
            present: c.present,
            nulls: c.nulls,
            values: match &c.values {
                OwnedColValues::Bool(b) => ColumnarValues::Bool(b),
                OwnedColValues::Int64(v) => ColumnarValues::Int64(v),
                OwnedColValues::Float64(v) => ColumnarValues::Float64(v),
                OwnedColValues::String { offsets, bytes } => ColumnarValues::String { offsets, bytes },
            },
        })
        .collect();

    let ids = if feature_count == 0 || id_kind == 1 {
        ColumnarIds::Int64(&int_ids)
    } else {
        ColumnarIds::Strings { offsets: &str_id_offsets, bytes: str_id_bytes }
    };

    let batch = ColumnarBatch {
        feature_count,
        geom_types,
        feature_offsets: feature_offsets.as_deref(),
        polygon_offsets: polygon_offsets.as_deref(),
        path_offsets: &path_offsets,
        coords: &coords,
        ids,
        columns: &columns,
    };
    build_rows(&batch)
}

#[cfg(test)]
mod tests;
