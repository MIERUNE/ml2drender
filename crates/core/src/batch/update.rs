//! Transactional import and edits. Only committed rows live on the source.
use super::{Batch, BatchUpdate, P, Row, crs_key, key};
use crate::{Error, Renderer, expression as ex, mvt::FeatureId, source::SourceStorage};
use serde::{Deserialize, Deserializer};
use serde_json::Value as J;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct BatchState {
    /// A multi-part snapshot stays invisible until its final validation.
    importing: Option<Import>,
    /// Shared by replacements and edits, so an old patch cannot target a new batch.
    pub(super) serial: u32,
}

impl BatchState {
    pub(crate) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        if self.importing.as_ref().is_some_and(|import| !keep(&import.source)) {
            self.importing = None;
        }
    }

    fn advance(&mut self) -> Result<u32, Error> {
        self.serial = self.serial.checked_add(1).ok_or_else(|| Error::Style("batch revision exhausted".into()))?;
        Ok(self.serial)
    }
}

impl Renderer {
    /// Attach projected features to a GeoJSON source for CPU and WebGPU frames.
    /// Each feature has a unique string or safe integer ID. Coordinates use the
    /// projected view's CRS (east, north). Returns the revision for the next edit.
    pub fn set_batch(&mut self, source: &str, projjson: &str, features: &J) -> Result<u32, Error> {
        self.install_batch(source, projjson, parse(features)?)
    }

    fn install_batch(&mut self, source: &str, projjson: &str, rows: Vec<Arc<Row>>) -> Result<u32, Error> {
        let Some(src) = self
            .sources
            .get_mut(source)
            .filter(|s| matches!(s.storage, SourceStorage::GeoJson { .. } | SourceStorage::Batch(_)))
        else {
            return Err(Error::Style(format!("expected a GeoJSON source for untiled features: {source}")));
        };
        ml2d_projection::Projection::parse(projjson).map_err(|_| Error::Style("invalid batch CRS".into()))?;
        let batches = &mut self.batch_state;
        let mut batch = Batch::new(crs_key(projjson)?, rows);
        // The slot map already indexes every ID. Avoid a second full set of keys.
        if batch.slots.len() != batch.next {
            return Err(Error::Style("duplicate batch feature ID".into()));
        }
        batch.revision = batches.advance()?;
        let revision = batch.revision;
        batches.importing = None;
        src.storage = SourceStorage::Batch(Box::new(batch));
        self.batch_changed(source);
        Ok(revision)
    }

    /// Replace existing IDs in place, append new ones and remove IDs. All
    /// validation precedes mutation. A stale revision requires a fresh snapshot.
    pub fn edit_batch(&mut self, source: &str, base: u32, upsert: &J, remove: &J) -> Result<u32, Error> {
        self.patch_batch(source, base, parse(upsert)?, [], remove)
    }

    /// Move vertices of existing features in one revision, without sending the features again.
    /// Each has a feature ID, the number of its path, that of the vertex in the path, and the new
    /// position in the CRS. Paths are lines or rings, counted through all parts of the feature.
    /// The points of a feature are path 0.
    /// The closing position of a ring follows its first vertex and has no number of its own.
    pub fn move_batch_vertices<'a>(
        &mut self,
        source: &str,
        base: u32,
        moves: impl IntoIterator<Item = (&'a str, usize, usize, [f64; 2])>,
    ) -> Result<u32, Error> {
        self.patch_batch(source, base, Vec::new(), moves, &J::Array(Vec::new()))
    }

    fn patch_batch<'a>(
        &mut self,
        source: &str,
        base: u32,
        mut rows: Vec<Arc<Row>>,
        moves: impl IntoIterator<Item = (&'a str, usize, usize, P)>,
        remove: &J,
    ) -> Result<u32, Error> {
        let batches = &mut self.batch_state;
        let Some(SourceStorage::Batch(batch)) = self.sources.get_mut(source).map(|src| &mut src.storage) else {
            return Err(Error::Style(format!("no untiled features in {source}")));
        };
        if batch.revision != base {
            return Err(Error::Style(format!("stale batch revision for {source}")));
        }
        // From here on, a moved feature is a replaced one. One that is also replaced or removed is a duplicate.
        rows.extend(batch.moved(moves)?);
        let mut ids: crate::hash::HashSet<_> = rows.iter().filter_map(|r| key(r)).collect();
        if ids.len() != rows.len() {
            return Err(Error::Style("duplicate batch feature ID".into()));
        }
        let mut removed = Vec::new();
        for value in remove.as_array().ok_or_else(|| Error::Style("expected an array of IDs".into()))? {
            let id = feature_id(value)?.state_key().into_owned();
            if !ids.insert(id.clone()) {
                return Err(Error::Style(format!("duplicate batch edit for ID {id}")));
            }
            removed.push(id);
        }
        let revision = batches.advance()?;
        batches.importing = None;
        batch.edit(BatchUpdate { upsert: rows, remove: removed });
        batch.revision = revision;
        self.batch_changed(source);
        Ok(revision)
    }

    /// Read a snapshot or a revision-checked patch. A host can also send
    /// begin, append*, commit for one source. Intermediate revisions are zero.
    /// Dropping a renderer or interrupting the sequence discards staged rows.
    #[doc(hidden)]
    pub fn apply_batch_json(&mut self, json: &[u8]) -> Result<u32, Error> {
        // Take before decoding so even a malformed part aborts the import.
        let pending = self.batch_state.importing.take();
        let Request { source, crs, features, base, upsert, moves, remove, part } =
            serde_json::from_slice(json).map_err(|e| Error::Style(e.to_string()))?;
        if let Some(part) = part {
            let invalid = || Error::Style("invalid batch import sequence".into());
            if base.is_some() || upsert.is_some() || moves.is_some() || remove.is_some() {
                return Err(invalid());
            }
            match (part, pending, crs, features) {
                (Part::Begin, None, Some(crs), None) => {
                    self.batch_state.importing = Some(Import { source, crs, rows: Vec::new() });
                }
                (Part::Append, Some(mut import), None, Some(rows)) if import.source == source => {
                    import.rows.extend(rows);
                    self.batch_state.importing = Some(import);
                }
                (Part::Commit, Some(import), None, None) if import.source == source => {
                    return self.install_batch(&source, &import.crs, import.rows);
                }
                (Part::Abort, _, None, None) => {}
                (Part::Detach, None, None, None) => self.remove_batch(&source),
                _ => return Err(invalid()),
            }
            return Ok(0);
        }
        match (crs, features, base) {
            (Some(crs), Some(rows), None) if upsert.is_none() && moves.is_none() && remove.is_none() => {
                self.install_batch(&source, &crs, rows)
            }
            (None, None, Some(base)) if upsert.is_some() || moves.is_some() || remove.is_some() => {
                let remove = remove.unwrap_or_else(|| J::Array(Vec::new()));
                let moves = moves.unwrap_or_default();
                let moves = moves.iter().map(|(id, path, vertex, x, y)| (id.as_str(), *path, *vertex, [*x, *y]));
                self.patch_batch(&source, base, upsert.unwrap_or_default(), moves, &remove)
            }
            _ => Err(Error::Style("expected a batch snapshot or a revisioned edit".into())),
        }
    }

    fn batch_changed(&mut self, source: &str) {
        if self.style.symbols.iter().any(|&(i, _)| self.style.layers[i].source() == Some(source)) {
            self.glyphs.invalidate_plan();
        }
        self.invalidate_frame();
    }

    /// Restore the underlying GeoJSON source with fresh tile caches.
    pub fn remove_batch(&mut self, source: &str) {
        if let Some(src) = self.sources.get_mut(source) {
            src.remove_batch();
            self.batch_changed(source);
        }
        self.retain_batch_resources(|id| id != source);
    }

    #[cfg(test)]
    pub(crate) fn batch_revision(&self, source: &str) -> u32 {
        self.sources[source].batch().unwrap().revision
    }
}

pub(super) fn feature_id(id: &J) -> Result<FeatureId, Error> {
    if id.is_string() || id.as_f64().is_some_and(|n| n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.) {
        Ok(FeatureId::from(ex::Value::from_json(id)))
    } else {
        Err(Error::Style("untiled features require string or safe integer IDs".into()))
    }
}

fn parse(features: &J) -> Result<Vec<Arc<Row>>, Error> {
    let features = features.as_array().ok_or_else(|| Error::Style("expected an array of features".into()))?;
    features.iter().map(|feature| Row::parse(feature).map(Arc::new)).collect()
}

struct Import {
    source: String,
    crs: String,
    rows: Vec<Arc<Row>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Part {
    Begin,
    Append,
    Commit,
    Abort,
    Detach,
}

// Deserialize each feature straight into its final row. Only one temporary
// GeoJSON tree is live, even when the array comes before the CRS or source.
// No renderer state changes until the entire request has been validated.
#[derive(Deserialize)]
struct Request {
    source: String,
    #[serde(default, deserialize_with = "present")]
    part: Option<Part>,
    #[serde(default, deserialize_with = "present")]
    crs: Option<String>,
    #[serde(default, deserialize_with = "read_rows")]
    features: Option<Vec<Arc<Row>>>,
    #[serde(default, deserialize_with = "present")]
    base: Option<u32>,
    #[serde(default, deserialize_with = "read_rows")]
    upsert: Option<Vec<Arc<Row>>>,
    /// Feature ID, path, vertex, x and y.
    #[serde(default, rename = "move", deserialize_with = "present")]
    moves: Option<Vec<(String, usize, usize, f64, f64)>>,
    #[serde(default, deserialize_with = "present")]
    remove: Option<J>,
}

// An explicit null must not silently turn an invalid patch into a snapshot.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn read_rows<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<Arc<Row>>>, D::Error> {
    struct Features;

    impl<'de> serde::de::Visitor<'de> for Features {
        type Value = Vec<Arc<Row>>;

        fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            fmt.write_str("an array of features")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            while let Some(feature) = seq.next_element::<J>()? {
                rows.push(Arc::new(Row::parse(&feature).map_err(serde::de::Error::custom)?));
            }
            Ok(rows)
        }
    }

    d.deserialize_seq(Features).map(Some)
}

impl Renderer {
    pub(crate) fn retain_batch_resources(&mut self, keep: impl Fn(&str) -> bool) {
        self.batch_state.retain(&keep);
        #[cfg(feature = "gpu-prototype")]
        self.retain_batch_meshes(keep);
    }
}

// Compatibility with hosts using the original WebGPU-only API.
#[cfg(feature = "gpu-prototype")]
impl Renderer {
    pub fn set_gpu_batch(&mut self, source: &str, projjson: &str, features: &J) -> Result<u32, Error> {
        self.set_batch(source, projjson, features)
    }

    pub fn edit_gpu_batch(&mut self, source: &str, base: u32, upsert: &J, remove: &J) -> Result<u32, Error> {
        self.edit_batch(source, base, upsert, remove)
    }

    #[doc(hidden)]
    pub fn gpu_batch_json(&mut self, json: &[u8]) -> Result<u32, Error> {
        self.apply_batch_json(json)
    }

    pub fn remove_gpu_batch(&mut self, source: &str) {
        self.remove_batch(source)
    }
}
