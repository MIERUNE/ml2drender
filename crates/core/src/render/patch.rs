//! What edits of single features leave behind in a bucket that keeps the others.

/// More edited features than this rebuild the bucket.
const MAX_STALE: usize = 1024;
/// Replaced data that may stay in a bucket whatever its size, in elements.
pub(super) const MIN_UNUSED: usize = 4096;

#[derive(Default)]
pub(crate) struct Edits {
    /// Whether features can be replaced: the bucket keeps every feature, in source order, and its
    /// geometry does not depend on a projection.
    patchable: bool,
    /// Features of the source layer that changed since they were last read.
    stale: std::cell::RefCell<Vec<usize>>,
    /// Elements that nothing refers to any more.
    pub(crate) unused: usize,
    /// Positions in the drawing order of the bucket.
    #[cfg(feature = "gpu-prototype")]
    pub(super) log: super::changes::ChangeLog<usize>,
}

impl Edits {
    pub(crate) fn new(patchable: bool) -> Self {
        Self { patchable, ..Default::default() }
    }

    /// Note that `features` of the source layer changed in place. Returns `false` if the bucket
    /// must be rebuilt.
    pub(super) fn mark_stale(&self, features: &[usize]) -> bool {
        if !self.patchable {
            return false;
        }
        let mut stale = self.stale.borrow_mut();
        let known = stale.len();
        for &feature in features {
            if !stale[..known].contains(&feature) {
                stale.push(feature);
            }
        }
        stale.len() <= MAX_STALE
    }

    pub(crate) fn is_stale(&self) -> bool {
        !self.stale.borrow().is_empty()
    }

    pub(crate) fn stale(&self) -> std::cell::Ref<'_, [usize]> {
        std::cell::Ref::map(self.stale.borrow(), Vec::as_slice)
    }

    /// In the order of the source layer, so that added features come last.
    pub(crate) fn take_stale(&self) -> Vec<usize> {
        let mut stale = self.stale.take();
        stale.sort_unstable();
        stale
    }

    /// Whether what is left unused among `len` elements takes up too much.
    pub(crate) fn is_sparse(&self, len: usize) -> bool {
        self.unused > MIN_UNUSED.max(len / 4)
    }
}

/// Overwrite `range` if `new` fits, and append it otherwise. Returns its place, and how many
/// elements of the old one are left unused.
pub(super) fn replace<T: Copy>(
    storage: &mut Vec<T>,
    range: std::ops::Range<usize>,
    len: usize,
    new: impl Iterator<Item = T>,
) -> (std::ops::Range<usize>, usize) {
    if len <= range.len() {
        let place = range.start..range.start + len;
        storage[place.clone()].iter_mut().zip(new).for_each(|(old, new)| *old = new);
        return (place, range.len() - len);
    }
    if storage.capacity() - storage.len() < len {
        // Doubling a large bucket for one feature would waste more than it saves.
        storage.reserve_exact(len + storage.len() / 16);
    }
    let start = storage.len();
    storage.extend(new);
    (start..storage.len(), range.len())
}
