//! Per-renderer changes to an inline collection. Static draws do not build a row table.
use super::{EXTENT, GFeature, GeoJsonIndex, J, Options, Parts, convert_feature, wrap};
use crate::{
    Error,
    hash::{HashMap, HashSet},
    tile::TileId,
};
use std::{collections::BTreeMap, rc::Rc};

// Match feature-state ID equivalence without allocating a decimal string for
// every numeric ID. "7" aliases 7, while "07", "+7" and "-0" remain distinct.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Id {
    Integer(i64),
    Text(String),
}

fn text_key(s: &str) -> Id {
    if let Ok(i) = s.parse::<i64>()
        && i.to_string() == s
    {
        Id::Integer(i)
    } else {
        Id::Text(s.to_owned())
    }
}

fn numeric_key(n: f64) -> Option<Id> {
    (n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.).then_some(Id::Integer(n as i64))
}

fn key(id: &J) -> Option<Id> {
    id.as_str().map(text_key).or_else(|| numeric_key(id.as_f64()?))
}

fn feature_key(f: &J, o: &Options) -> Option<Id> {
    if f["type"] != "Feature" {
        return None;
    }
    key(selected_id(f.get("id"), |name| f["properties"].get(name), o)?)
}

fn selected_id<'a, T>(raw: Option<&'a T>, get: impl Fn(&str) -> Option<&'a T>, o: &Options) -> Option<&'a T> {
    if let Some(name) = &o.promote_id { get(name) } else { o.layer_promote_id.as_deref().and_then(get).or(raw) }
}

fn value_key(value: &super::Value) -> Option<Id> {
    value.as_str().map(text_key).or_else(|| numeric_key(value.as_f64()?))
}

pub(super) fn point_key(f: &GFeature, o: &Options) -> Option<Id> {
    selected_id(f.id.as_ref(), |name| f.props.get(name), o).and_then(value_key)
}

// Edits are often close together, so widen the search from the start.
fn first_row(features: &[GFeature], row: usize) -> usize {
    let mut end = 1;
    while end < features.len() && features[end].row < row {
        end *= 2;
    }
    let start = end / 2;
    start + features[start..features.len().min(end + 1)].partition_point(|f| f.row < row)
}

// The projected features already form a sorted row table. Keep just the edited
// rows here. An empty replacement hides the original, including its world copies.
#[derive(Clone)]
pub(super) struct Rows {
    positions: HashMap<Id, usize>,
    changes: BTreeMap<usize, Parts>,
    next: usize,
}

impl Rows {
    fn new(hidden: &[(usize, Id)], base: &Parts) -> Result<Self, Error> {
        let mut positions = HashMap::default();
        // Several projected geometries can come from a single input feature.
        let groups = base[1].chunk_by(|a, b| a.row == b.row);
        let last = base[1].last().map(|f| f.row).max(hidden.last().map(|(row, _)| *row));
        positions.reserve(last.map_or(0, |i| i + 1));
        let mut insert = |id, row| {
            if positions.insert(id, row).is_some() {
                return Err(Error::Style("GeoJSON updates require unique feature IDs".into()));
            }
            Ok(())
        };
        for (row, id) in hidden {
            insert(id.clone(), *row)?;
        }
        for group in groups {
            let id = group[0]
                .id
                .as_ref()
                .and_then(value_key)
                .ok_or_else(|| Error::Style("GeoJSON updates require stable IDs".into()))?;
            insert(id, group[0].row)?;
        }
        Ok(Self { next: positions.len(), positions, changes: BTreeMap::new() })
    }

    /// Runs of unchanged features and replacements, in source order for each world. A replacement
    /// hides the original row even when it has no geometry in that world. Unchanged runs also give
    /// their position in `base`.
    pub(super) fn runs<'a>(&'a self, base: &'a Parts) -> impl Iterator<Item = (usize, Option<usize>, &'a [GFeature])> {
        base.iter().enumerate().flat_map(|(world, features)| {
            let mut rest = features.as_slice();
            let mut edits = self.changes.iter();
            let mut replacement = None;
            std::iter::from_fn(move || {
                if let Some(run) = replacement.take() {
                    return Some((world, None, run));
                }
                let Some((&row, parts)) = edits.next() else {
                    return (!rest.is_empty())
                        .then(|| (world, Some(features.len() - rest.len()), std::mem::take(&mut rest)));
                };
                let start = features.len() - rest.len();
                let (run, tail) = rest.split_at(first_row(rest, row));
                rest = &tail[tail.iter().take_while(|f| f.row == row).count()..];
                replacement = Some(parts[world].as_slice());
                Some((world, Some(start), run))
            })
        })
    }

    pub(super) fn row_features<'a>(&'a self, world: usize, ordinal: usize, base: &'a Parts) -> &'a [GFeature] {
        if let Some(parts) = self.changes.get(&ordinal) {
            return &parts[world];
        }
        let features = &base[world];
        let start = features.partition_point(|f| f.row < ordinal);
        let count = features[start..].partition_point(|f| f.row == ordinal);
        &features[start..start + count]
    }

    fn replace(&mut self, i: usize, mut parts: Parts, base: &Parts, dirty: &mut Dirty) {
        parts.iter_mut().flatten().for_each(|f| f.row = i);
        for (world, features) in parts.iter().enumerate() {
            dirty.add(self.row_features(world, i, base));
            dirty.add(features);
        }
        // A removed insertion has no base geometry to mask.
        if parts.iter().all(Vec::is_empty) && base.iter().all(|fs| fs.binary_search_by_key(&i, |f| f.row).is_err()) {
            self.changes.remove(&i);
        } else {
            self.changes.insert(i, parts);
        }
    }
}

pub(crate) struct Update {
    initial: Option<Box<Rows>>,
    remove: Vec<Id>,
    upsert: Vec<(Id, Parts)>,
}

pub(crate) struct Dirty {
    buffer: f64,
    bounds: Vec<[f64; 4]>,
    changed_rows: Vec<usize>,
    had_removals: bool,
}

impl Dirty {
    fn add(&mut self, features: &[GFeature]) {
        self.bounds.extend(features.iter().map(|f| [f.min_x, f.min_y, f.max_x, f.max_y]));
    }

    pub(crate) fn bounds(&self) -> &[[f64; 4]] {
        &self.bounds
    }

    pub(crate) fn changed_rows(&self) -> &[usize] {
        &self.changed_rows
    }

    pub(crate) fn had_removals(&self) -> bool {
        self.had_removals
    }

    pub(crate) fn touches(&self, tile: TileId) -> bool {
        let scale = (1u64 << tile.z) as f64;
        let (x, y, b) = (tile.x as f64, tile.y as f64, self.buffer);
        let (x0, x1) = ((x - b) / scale, (x + 1. + b) / scale);
        let (y0, y1) = ((y - b) / scale, (y + 1. + b) / scale);
        self.bounds.iter().any(|&[west, south, east, north]| east >= x0 && west < x1 && north >= y0 && south < y1)
    }
}

impl GeoJsonIndex {
    // Delay building the ID table until the first edit. In the common case
    // all IDs already live in projected features, even for multi-geometries.
    pub(crate) fn enable_updates(&mut self, data: &J) {
        if data["type"] != "FeatureCollection" {
            return;
        }
        let Some(raw) = data["features"].as_array() else { return };
        self.enable_rows(raw.len(), |i, options| feature_key(&raw[i], options));
    }

    pub(super) fn enable_rows(&mut self, len: usize, key: impl Fn(usize, &Options) -> Option<Id>) {
        if self.cluster.is_some() || self.options.generate_id {
            return;
        }
        let mut hidden = Vec::new();
        let mut next = 0;
        for i in self.features[1].iter().map(|f| f.row).chain([len]) {
            while next < i {
                let Some(id) = key(next, &self.options) else { return };
                hidden.push((next, id));
                next += 1;
            }
            next = i + 1;
        }
        self.hidden = Some(Rc::new(hidden));
    }

    /// The bounds of every feature, unless there are more than `limit`. Clusters depend on the zoom
    /// and have no fixed bounds.
    pub(crate) fn all_bounds(&self, limit: usize) -> Option<Vec<[f64; 4]>> {
        if self.cluster.is_some() {
            return None;
        }
        let bounds = |f: &GFeature| [f.min_x, f.min_y, f.max_x, f.max_y];
        let bounds: Vec<_> = match &self.edits {
            None => self.features.iter().flatten().take(limit + 1).map(bounds).collect(),
            Some(rows) => rows.runs(&self.features).flat_map(|(_, _, fs)| fs).take(limit + 1).map(bounds).collect(),
        };
        (bounds.len() <= limit).then_some(bounds)
    }

    pub(crate) fn prepare_update(&self, upsert: &[J], remove: &[J]) -> Result<Update, Error> {
        let initial = if self.edits.is_none() {
            let hidden = self.hidden.as_ref().ok_or_else(|| Error::Style(
                "GeoJSON updates require an inline FeatureCollection with stable IDs and no filter, generateId or clustering".into()
            ))?;
            Some(Box::new(Rows::new(hidden, &self.features)?))
        } else {
            None
        };
        let remove = remove
            .iter()
            .map(|id| key(id).ok_or_else(|| Error::Style("Invalid GeoJSON removal ID".into())))
            .collect::<Result<_, _>>()?;
        let o = &self.options;
        let tolerance = (o.tolerance / ((1u64 << o.maxzoom) as f64 * EXTENT)).powi(2);
        let mut seen = HashSet::default();
        let mut converted = Vec::with_capacity(upsert.len());
        for f in upsert {
            let id =
                feature_key(f, o).ok_or_else(|| Error::Style("Expected a GeoJSON Feature with a stable ID".into()))?;
            if !seen.insert(id.clone()) {
                return Err(Error::Style("Duplicate GeoJSON upsert ID".into()));
            }
            if !f.get("geometry").is_some_and(|g| {
                g.is_null()
                    || match g["type"].as_str() {
                        Some("GeometryCollection") => g["geometries"].is_array(),
                        Some("Point") => super::position(&g["coordinates"]).is_some(),
                        Some("MultiPoint" | "LineString" | "MultiLineString" | "Polygon" | "MultiPolygon") => {
                            g["coordinates"].is_array()
                        }
                        _ => false,
                    }
            }) {
                return Err(Error::Style("Expected a GeoJSON geometry or null".into()));
            }
            let mut features = Vec::new();
            convert_feature(&mut features, f, &f["geometry"], 0, tolerance, o);
            converted.push((id, wrap(features, o)));
        }
        Ok(Update { initial, remove, upsert: converted })
    }

    pub(crate) fn commit_update(&mut self, update: Update) -> Dirty {
        if let Some(rows) = update.initial {
            self.edits = Some(rows);
            self.hidden = None;
        }
        let rows = self.edits.as_mut().unwrap();
        let mut dirty = Dirty {
            buffer: self.options.buffer / EXTENT,
            bounds: Vec::new(),
            changed_rows: Vec::new(),
            had_removals: false,
        };
        for id in update.remove {
            if let Some(i) = rows.positions.remove(&id) {
                dirty.had_removals = true;
                rows.replace(i, Parts::default(), &self.features, &mut dirty);
            }
        }
        for (id, parts) in update.upsert {
            let i = *rows.positions.entry(id).or_insert_with(|| {
                let i = rows.next;
                rows.next += 1;
                i
            });
            if !dirty.changed_rows.contains(&i) {
                dirty.changed_rows.push(i);
            }
            rows.replace(i, parts, &self.features, &mut dirty);
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_keys_match_only_canonical_strings() {
        assert!(key(&json!(7)) == key(&json!("7")));
        assert!(key(&json!(-0.0)) == key(&json!("0")));
        assert!(key(&json!(0)) != key(&json!("-0")));
        for s in ["07", "+7", "7.0", "7e0"] {
            assert!(key(&json!(s)) != key(&json!(7)));
        }
        assert!(key(&json!(9007199254740992i64)).is_none());
        assert!(key(&json!("9007199254740992")).is_some());
    }

    #[test]
    fn first_row_matches_a_linear_search() {
        // Rows repeat for multi-geometries and skip features without geometry.
        let rows = [0, 0, 1, 4, 4, 4, 5, 9, 10, 11];
        let features = rows.map(|row| {
            let geom = super::super::Geom::Point([0.5, 0.5]);
            super::super::with_bbox(row, None, geom, Default::default())
        });
        for len in 0..=rows.len() {
            for row in 0..13 {
                let expected = rows[..len].iter().take_while(|&&r| r < row).count();
                assert_eq!(first_row(&features[..len], row), expected, "{len} {row}");
            }
        }
    }

    #[test]
    fn sparse_changes_mask_original_world_copies_and_keep_source_order() {
        let point = |id: i32, lon: i32| {
            json!({"type":"Feature","id":id,"properties":{},
            "geometry":{"type":"Point","coordinates":[lon,0]}})
        };
        let data = json!({"type":"FeatureCollection","features":[point(1,-179),
            {"type":"Feature","id":2,"properties":{},"geometry":null}, point(3,179)]});
        let mut index = crate::geojson_index(&data, &json!({}));
        index.enable_updates(&data);
        let ordinals = |idx: &GeoJsonIndex| {
            let runs = idx.edits.as_ref().unwrap().runs(&idx.features);
            runs.flat_map(|(world, _, fs)| fs.iter().map(move |f| (world, f.row))).collect::<Vec<_>>()
        };
        index.commit_update(index.prepare_update(&[], &[]).unwrap());
        assert!(index.edits.as_ref().unwrap().changes.is_empty());
        assert_eq!(ordinals(&index), [(0, 0), (1, 0), (1, 2), (2, 2)]);

        index.commit_update(index.prepare_update(&[point(1, 0), point(2, 1), point(4, 2)], &[]).unwrap());
        assert_eq!(ordinals(&index), [(1, 0), (1, 1), (1, 2), (1, 3), (2, 2)]);
        index.commit_update(index.prepare_update(&[], &[json!("3"), json!(4)]).unwrap());
        assert_eq!(ordinals(&index), [(1, 0), (1, 1)]);
        let rows = index.edits.as_ref().unwrap();
        assert!(rows.changes.contains_key(&2) && !rows.changes.contains_key(&3));
        assert!(rows.row_features(2, 2, &index.features).is_empty());
        index.commit_update(index.prepare_update(&[point(3, -179)], &[]).unwrap());
        assert_eq!(ordinals(&index), [(0, 4), (1, 0), (1, 1), (1, 4)]);
    }
}
