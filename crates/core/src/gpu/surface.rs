//! Packed vertex records shared by uploads and immutable picking snapshots.
use crate::hash::HashMap;
use std::{borrow::Cow, ops::Range, sync::Arc};

type Row = [u32; 4];
pub(crate) type Surface = Arc<SurfaceRows>;

// Each building owns disjoint, fixed ranges in a packed buffer. Replace
// complete ranges only. Any change of their boundaries repacks the mesh.
#[derive(Clone)]
pub(crate) struct SurfaceRows {
    pub(super) base: Arc<Vec<Row>>,
    replacements: HashMap<usize, Arc<[Row]>>,
}

impl From<Vec<Row>> for SurfaceRows {
    fn from(rows: Vec<Row>) -> Self {
        Self { base: Arc::new(rows), replacements: HashMap::default() }
    }
}

impl SurfaceRows {
    pub(crate) fn len(&self) -> usize {
        self.base.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.base.is_empty()
    }

    /// One whole building, shadow or contact range. Empty ranges can share a
    /// start offset with the next nonempty one.
    pub(crate) fn section(&self, range: &Range<usize>) -> &[Row] {
        if !range.is_empty()
            && let Some(rows) = self.replacements.get(&range.start)
        {
            debug_assert_eq!(rows.len(), range.len());
            return rows;
        }
        &self.base[range.clone()]
    }

    pub(crate) fn replace(&mut self, range: &Range<usize>, rows: &[Row]) {
        assert_eq!(range.len(), rows.len());
        if range.is_empty() {
            return;
        }
        if self.base[range.clone()] == *rows {
            self.replacements.remove(&range.start);
        } else {
            self.replacements.insert(range.start, Arc::from(rows));
        }
    }

    // No chains of old frames. Bound the number of entries cloned on
    // subsequent edits, even if every update targets a different building.
    pub(crate) fn finish(self) -> Surface {
        if self.replacements.len() > 3 * crate::retained::MAX_QUERY_DELTA {
            Surface::new(self.packed().into_owned().into())
        } else {
            Surface::new(self)
        }
    }

    pub(super) fn packed(&self) -> Cow<'_, [Row]> {
        if self.replacements.is_empty() {
            return Cow::Borrowed(&self.base);
        }
        let mut rows = self.base.as_ref().clone();
        for (&start, changed) in &self.replacements {
            rows[start..start + changed.len()].copy_from_slice(changed);
        }
        Cow::Owned(rows)
    }
}

#[cfg(feature = "gpu-prototype")]
impl super::Writer {
    pub(super) fn update_surface(&mut self, id: u32, capacity: usize, old: &[Row], rows: &[Row], base: &Arc<Vec<Row>>) {
        let mut runs = super::changed_records(old, rows);
        if runs.len() > 32 {
            // A wall color or elevation can change at thousands of isolated
            // locations. Send the differing words in one compute dispatch.
            if let Some(pairs) = scatter(capacity, old, rows, &runs) {
                let start = self.len();
                let offset = runs[0].start * size_of::<Row>();
                let end = runs.last().unwrap().end * size_of::<Row>();
                self.run(super::Run::Words(pairs));
                self.record(id, "vertex", offset, start);
                self.writes.last_mut().unwrap().scatter_end = Some(end);
                return;
            }
            // For dense edits, bridge at most 1 KiB of unchanged vertices.
            runs.dedup_by(|b, a| {
                if b.start - a.end > 64 {
                    return false;
                }
                a.end = b.end;
                true
            });
        }
        for run in runs {
            if std::ptr::eq(rows, base.as_slice()) {
                self.surface(id, base, run);
            } else {
                self.words(id, "vertex", run.start * 4, rows[run].as_flattened());
            }
        }
    }
}

// Absolute word offsets are unique, so all stores can run independently.
// Stay within WebGPU's default storage binding and workgroup limits. Stop
// collecting if pairs would exceed the byte count of the original runs.
#[cfg(feature = "gpu-prototype")]
fn scatter(capacity: usize, old: &[Row], new: &[Row], runs: &[Range<usize>]) -> Option<Vec<u32>> {
    if capacity > (128 << 20) / size_of::<Row>() {
        return None;
    }
    let changed = runs.iter().map(Range::len).sum::<usize>();
    let limit = (2 * changed).min(65_535 * 64);
    let mut pairs = Vec::with_capacity(2 * changed.min(limit));
    for run in runs {
        for i in run.clone() {
            for j in 0..4 {
                let word = new[i][j];
                if old.get(i).is_none_or(|row| row[j] != word) {
                    if pairs.len() / 2 >= limit {
                        return None;
                    }
                    pairs.extend([(i * 4 + j) as u32, word]);
                }
            }
        }
    }
    Some(pairs)
}

#[test]
fn surface_snapshots_share_the_base_until_compaction() {
    let n = 3 * crate::retained::MAX_QUERY_DELTA + 1;
    let initial = Surface::new(vec![[0; 4]; n].into());
    let mut edited = initial.as_ref().clone();
    edited.replace(&(0..1), &[[7; 4]]);
    let edited = edited.finish();
    assert!(Arc::ptr_eq(&initial.base, &edited.base));
    assert_eq!(initial.section(&(0..1)), &[[0; 4]]);
    assert!(edited.section(&(0..0)).is_empty());
    let mut next = edited.as_ref().clone();
    next.replace(&(0..1), &[[0; 4]]);
    assert!(next.replacements.is_empty());
    for i in 0..n {
        next.replace(&(i..i + 1), &[[i as u32 + 1; 4]]);
    }
    let packed = next.packed().into_owned();
    let next = next.finish();
    assert!(next.replacements.is_empty());
    assert_eq!(&*next.packed(), packed);
    assert_eq!(edited.section(&(0..1)), &[[7; 4]]);
}
