//! What changed in a bucket since a consumer last read it.
//!
//! Asking changes nothing, so a consumer whose frame failed, or a second consumer, gets the same
//! answer again. A consumer keeps only the revision, never the bucket.
use std::sync::atomic::{AtomicU64, Ordering};

/// Edits further back than this many features read the whole bucket again.
const MAX_LOGGED: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GeometryRevision {
    /// Never reused, so that a rebuilt bucket cannot pass for the old one.
    generation: u64,
    revision: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GeometryChanges {
    Unchanged,
    /// Positions in `FillBucket::groups`. The other features kept their geometry and position.
    Updated(Vec<usize>),
    Rebuilt,
}

pub(super) struct ChangeLog {
    now: GeometryRevision,
    /// The last revision that `slots` no longer covers.
    forgotten: u64,
    /// Each changed slot once, with its last revision, oldest first.
    slots: Vec<(u64, usize)>,
}

impl Default for ChangeLog {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { now: GeometryRevision { generation, revision: 0 }, forgotten: 0, slots: Vec::new() }
    }
}

impl ChangeLog {
    pub(super) fn record(&mut self, changed: &[usize]) {
        if changed.is_empty() {
            return;
        }
        self.now.revision += 1;
        self.slots.retain(|(_, slot)| !changed.contains(slot));
        self.slots.extend(changed.iter().map(|&slot| (self.now.revision, slot)));
        let extra = self.slots.len().saturating_sub(MAX_LOGGED);
        if let Some((revision, _)) = self.slots.drain(..extra).next_back() {
            self.forgotten = revision;
        }
    }

    pub(super) fn now(&self) -> GeometryRevision {
        self.now
    }

    pub(super) fn since(&self, seen: GeometryRevision) -> GeometryChanges {
        if seen.generation != self.now.generation || seen.revision < self.forgotten {
            return GeometryChanges::Rebuilt;
        }
        if seen == self.now {
            return GeometryChanges::Unchanged;
        }
        let mut slots: Vec<_> = self.slots.iter().filter(|(r, _)| *r > seen.revision).map(|&(_, s)| s).collect();
        slots.sort_unstable();
        GeometryChanges::Updated(slots)
    }
}

#[cfg(test)]
mod tests {
    use super::{GeometryChanges::*, *};

    #[test]
    fn consumers_catch_up_from_any_revision_that_is_still_logged() {
        let mut log = ChangeLog::default();
        let start = log.now();
        assert_eq!(log.since(start), Unchanged);
        log.record(&[]);
        assert_eq!(log.now(), start);
        log.record(&[7, 3]);
        let middle = log.now();
        log.record(&[3, 5]);
        assert_eq!(log.since(start), Updated(vec![3, 5, 7]));
        assert_eq!(log.since(middle), Updated(vec![3, 5]));
        assert_eq!(log.since(log.now()), Unchanged);
        assert_eq!(ChangeLog::default().since(start), Rebuilt);

        // Fill the log until it forgets the first entries.
        log.record(&(100..100 + MAX_LOGGED - 2).collect::<Vec<_>>());
        assert_eq!(log.since(start), Rebuilt);
        assert!(matches!(log.since(middle), Updated(slots) if slots.len() == MAX_LOGGED));
        let last = log.now();
        log.record(&[1]);
        assert_eq!(log.since(middle), Rebuilt);
        assert_eq!(log.since(last), Updated(vec![1]));
    }
}
