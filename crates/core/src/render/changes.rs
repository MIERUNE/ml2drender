//! What changed in a bucket, or in the feature states, since a consumer last read it.
//!
//! Asking changes nothing, so a consumer whose frame failed, or a second consumer, gets the same
//! answer again. A consumer keeps only the revision, never the bucket.
use std::sync::atomic::{AtomicU64, Ordering};

/// Edits further back than this many features read the whole bucket again.
const MAX_LOGGED: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    /// Never reused, so that a rebuilt bucket cannot pass for the old one.
    generation: u64,
    revision: u64,
}

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "gpu-prototype"), allow(dead_code))]
pub(crate) enum Changes<T> {
    Unchanged,
    /// For a bucket, positions in `FillBucket::groups`. The other features kept their geometry and
    /// position.
    Updated(Vec<T>),
    Rebuilt,
}

pub(crate) struct ChangeLog<T> {
    now: Revision,
    /// The last revision that `slots` no longer covers.
    forgotten: u64,
    /// Each changed slot once, with its last revision, oldest first.
    slots: Vec<(u64, T)>,
}

impl<T> Default for ChangeLog<T> {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { now: Revision { generation, revision: 0 }, forgotten: 0, slots: Vec::new() }
    }
}

impl<T: Clone + Ord> ChangeLog<T> {
    pub(crate) fn record(&mut self, changed: &[T]) {
        if changed.is_empty() {
            return;
        }
        self.now.revision += 1;
        let mut sorted: Vec<&T> = changed.iter().collect();
        sorted.sort_unstable();
        self.slots.retain(|(_, slot)| sorted.binary_search(&slot).is_err());
        self.slots.extend(changed.iter().map(|slot| (self.now.revision, slot.clone())));
        let extra = self.slots.len().saturating_sub(MAX_LOGGED);
        if let Some((revision, _)) = self.slots.drain(..extra).next_back() {
            self.forgotten = revision;
        }
    }

    #[cfg_attr(not(feature = "gpu-prototype"), allow(dead_code))]
    pub(crate) fn now(&self) -> Revision {
        self.now
    }

    #[cfg_attr(not(feature = "gpu-prototype"), allow(dead_code))]
    pub(crate) fn since(&self, seen: Revision) -> Changes<T> {
        if seen.generation != self.now.generation || seen.revision < self.forgotten {
            return Changes::Rebuilt;
        }
        if seen == self.now {
            return Changes::Unchanged;
        }
        let mut slots: Vec<_> = self.slots.iter().filter(|(r, _)| *r > seen.revision).map(|(_, s)| s.clone()).collect();
        slots.sort_unstable();
        Changes::Updated(slots)
    }
}

#[cfg(test)]
mod tests {
    use super::{Changes::*, *};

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
        assert_eq!(ChangeLog::<usize>::default().since(start), Rebuilt);

        // Fill the log until it forgets the first entries.
        log.record(&(100..100 + MAX_LOGGED - 2).collect::<Vec<_>>());
        assert_eq!(log.since(start), Rebuilt);
        std::assert_matches!(log.since(middle), Updated(slots) if slots.len() == MAX_LOGGED);
        let last = log.now();
        log.record(&[1]);
        assert_eq!(log.since(middle), Rebuilt);
        assert_eq!(log.since(last), Updated(vec![1]));
    }
}
