//! Per-renderer changes to an inline collection. Static draws do not build a row table.
use super::{EXTENT, GFeature, GeoJsonIndex, J, Options, Parts, convert_feature, wrap};
use crate::{
    Error,
    hash::{HashMap, HashSet},
    tile::TileId,
};
use std::{collections::BTreeMap, ops::Range, rc::Rc};

fn numeric_key(n: f64) -> Option<String> {
    (n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.).then(|| (n as i64).to_string())
}

fn key(id: &J) -> Option<String> {
    id.as_str().map(str::to_owned).or_else(|| numeric_key(id.as_f64()?))
}

fn feature_key(f: &J, o: &Options) -> Option<String> {
    if f["type"] != "Feature" {
        return None;
    }
    let id = if let Some(name) = &o.promote_id {
        f["properties"].get(name)?
    } else {
        o.layer_promote_id.as_ref().and_then(|name| f["properties"].get(name)).unwrap_or(&f["id"])
    };
    key(id)
}

#[derive(Clone)]
enum Row {
    Base(Range<usize>),
    Changed(Vec<GFeature>),
}

impl Row {
    fn get<'a>(&'a self, base: &'a [GFeature]) -> &'a [GFeature] {
        match self {
            Self::Base(range) => &base[range.clone()],
            Self::Changed(features) => features,
        }
    }
}

// Stable ordinals preserve source order. Empty geometries have a position too.
// World copies sort before/after all center fragments, including after an edit.
#[derive(Clone)]
pub(super) struct Rows {
    positions: HashMap<String, usize>,
    fragments: BTreeMap<(usize, usize), Row>,
    next: usize,
}

impl Rows {
    fn new(hidden: &[(usize, String)], base: &Parts) -> Result<Self, Error> {
        let mut positions = HashMap::default();
        let mut insert = |id, row| {
            if positions.insert(id, row).is_some() {
                return Err(Error::Style("GeoJSON updates require unique feature IDs".into()));
            }
            Ok(())
        };
        for (row, id) in hidden {
            insert(id.clone(), *row)?;
        }
        let mut fragments = BTreeMap::new();
        for (world, features) in base.iter().enumerate() {
            let mut start = 0;
            for group in features.chunk_by(|a, b| a.row == b.row) {
                if world == 1 {
                    let id = group[0]
                        .id
                        .as_ref()
                        .and_then(|v| v.as_str().map(str::to_owned).or_else(|| numeric_key(v.as_f64()?)))
                        .ok_or_else(|| Error::Style("GeoJSON updates require stable IDs".into()))?;
                    insert(id, group[0].row)?;
                }
                let end = start + group.len();
                fragments.insert((world, group[0].row), Row::Base(start..end));
                start = end;
            }
        }
        Ok(Self { next: positions.len(), positions, fragments })
    }

    pub(super) fn features<'a>(&'a self, base: &'a Parts) -> impl Iterator<Item = &'a GFeature> {
        self.fragments.iter().flat_map(|(&(world, _), row)| row.get(&base[world]))
    }

    pub(super) fn features_with_ordinals<'a>(
        &'a self,
        base: &'a Parts,
    ) -> impl Iterator<Item = ((u8, usize), &'a GFeature)> {
        self.fragments
            .iter()
            .flat_map(|(&(world, ordinal), row)| row.get(&base[world]).iter().map(move |f| ((world as u8, ordinal), f)))
    }

    pub(super) fn row_features<'a>(&'a self, world: usize, ordinal: usize, base: &'a Parts) -> &'a [GFeature] {
        self.fragments.get(&(world, ordinal)).map_or(&[], |row| row.get(&base[world]))
    }

    fn replace(&mut self, i: usize, parts: Parts, base: &Parts, dirty: &mut Dirty) {
        for (world, features) in parts.into_iter().enumerate() {
            if let Some(old) = self.fragments.remove(&(world, i)) {
                dirty.add(old.get(&base[world]));
            }
            if !features.is_empty() {
                dirty.add(&features);
                self.fragments.insert((world, i), Row::Changed(features));
            }
        }
    }
}

pub(crate) struct Update {
    initial: Option<Box<Rows>>,
    remove: Vec<String>,
    upsert: Vec<(String, Parts)>,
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
        if self.cluster.is_some() || self.options.generate_id || data["type"] != "FeatureCollection" {
            return;
        }
        let Some(raw) = data["features"].as_array() else { return };
        let mut hidden = Vec::new();
        let mut next = 0;
        for i in self.features[1].iter().map(|f| f.row).chain([raw.len()]) {
            while next < i {
                let Some(id) = feature_key(&raw[next], &self.options) else { return };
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
            Some(rows) => rows.features(&self.features).take(limit + 1).map(bounds).collect(),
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
