//! Glyphs shared by renderers on one thread, so that short-lived renderers do not fetch the same
//! characters again.

use super::glyphs::{Glyph, parse};
use crate::hash::HashMap;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

/// Estimated bytes of an entry besides its bitmap: the map slot, the `Rc` and the bitmap's allocation.
const ENTRY_BYTES: usize = 48;
const GLYPH_BYTES: usize = 96;

/// Decoded PBF glyphs, up to a size, for the renderers it is given to
/// ([`Renderer::set_glyph_cache`](crate::Renderer::set_glyph_cache)). Clones share the contents.
///
/// Entries are keyed by the style's `glyphs` URL, the font stack and the code point. Share a cache
/// only between hosts that would answer a URL with the same bytes. The cache has no clock: the host
/// decides when its contents are too old and calls [`clear`](Self::clear). A renderer keeps the glyphs
/// it has used, so evicting or clearing them does not affect a picture in progress.
#[derive(Clone)]
pub struct GlyphCache(Rc<RefCell<Store>>);

#[derive(Default)]
struct Store {
    /// By `glyphs` URL and font stack.
    fonts: HashMap<(String, String), HashMap<u32, Entry>>,
    limit: usize,
    size: usize,
    clock: u64,
}

struct Entry {
    /// `None`: the font has no such glyph.
    glyph: Option<Rc<Glyph>>,
    used: u64,
}

impl Entry {
    fn size(&self) -> usize {
        ENTRY_BYTES + self.glyph.as_ref().map_or(0, |g| GLYPH_BYTES + g.bitmap.capacity())
    }
}

fn font_size((url, stack): &(String, String)) -> usize {
    ENTRY_BYTES + url.len() + stack.len()
}

impl GlyphCache {
    /// A cache of about `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self(Rc::new(RefCell::new(Store { limit, ..Default::default() })))
    }

    /// Forget all glyphs.
    pub fn clear(&self) {
        let mut store = self.0.borrow_mut();
        store.fonts.clear();
        store.size = 0;
    }

    /// Estimated size in bytes, without glyphs that only renderers still hold.
    pub fn size(&self) -> usize {
        self.0.borrow().size
    }

    /// Add the answer to a request for `cps` before any text needs them. `url` is the style's `glyphs`
    /// URL. Those absent from the PBF are remembered as missing from the font. Characters already known
    /// stay as they are, and nothing is evicted: stops at the first that does not fit and returns false.
    /// The first of `cps` are kept longest when space runs out later.
    pub fn preload(&self, url: &str, stack: &str, cps: &[u32], pbf: &[u8]) -> bool {
        if cps.is_empty() {
            return true;
        }
        // Inspect the cache before decoding the PBF so already-cached code points and full caches
        // skip protobuf decoding and SDF bitmap allocations completely.
        let missing: BTreeSet<u32> = {
            let store = self.0.borrow();
            let existing = store.fonts.iter().find(|((u, s), _)| u == url && s == stack).map(|(_, f)| f);
            let mut missing = BTreeSet::new();
            for &cp in cps {
                if existing.is_none_or(|font| !font.contains_key(&cp)) {
                    missing.insert(cp);
                }
            }
            if missing.is_empty() {
                return true;
            }
            let font_overhead = if existing.is_none() { ENTRY_BYTES + url.len() + stack.len() } else { 0 };
            if store.size + font_overhead + ENTRY_BYTES > store.limit {
                return false;
            }
            missing
        };
        let mut glyphs = parse(pbf, &missing);
        let key = (url.to_owned(), stack.to_owned());
        let mut store = self.0.borrow_mut();
        let Store { fonts, limit, size, clock } = &mut *store;
        let mut font = fonts.remove(&key).unwrap_or_else(|| {
            *size += font_size(&key);
            Default::default()
        });
        let (mut added, mut fits) = (vec![], true);
        for &cp in cps {
            if let std::collections::hash_map::Entry::Vacant(slot) = font.entry(cp) {
                let entry = Entry { glyph: glyphs.remove(&cp), used: 0 };
                fits = *size + entry.size() <= *limit;
                if !fits {
                    break;
                }
                *size += entry.size();
                slot.insert(entry);
                added.push(cp);
            }
        }
        // A time for each, so that they are not all evicted together.
        for cp in added.iter().rev() {
            *clock += 1;
            font.get_mut(cp).unwrap().used = *clock;
        }
        if font.is_empty() {
            *size -= font_size(&key);
        } else {
            fonts.insert(key, font);
        }
        fits
    }

    /// Calls `found` with each of `cps` that has been looked up in the font.
    pub(super) fn get(
        &self,
        url: &str,
        stack: &str,
        cps: impl Iterator<Item = u32>,
        mut found: impl FnMut(u32, Option<Rc<Glyph>>),
    ) {
        let mut store = self.0.borrow_mut();
        store.clock += 1;
        let clock = store.clock;
        let Some(font) = store.fonts.get_mut(&(url.to_owned(), stack.to_owned())) else { return };
        for cp in cps {
            if let Some(entry) = font.get_mut(&cp) {
                entry.used = clock;
                found(cp, entry.glyph.clone());
            }
        }
    }

    pub(super) fn insert(&self, url: &str, stack: &str, glyphs: impl Iterator<Item = (u32, Option<Rc<Glyph>>)>) {
        let mut store = self.0.borrow_mut();
        let Store { fonts, limit, size, clock } = &mut *store;
        *clock += 1;
        let key = (url.to_owned(), stack.to_owned());
        let new_font = font_size(&key);
        let font = fonts.entry(key).or_insert_with(|| {
            *size += new_font;
            Default::default()
        });
        for (cp, glyph) in glyphs {
            let entry = Entry { glyph, used: *clock };
            *size += entry.size();
            if let Some(old) = font.insert(cp, entry) {
                *size -= old.size();
            }
        }
        if *size > *limit {
            store.evict();
        }
    }
}

impl Store {
    /// Drop the least recently used glyphs. Freeing an eighth more than necessary keeps the sort rare.
    fn evict(&mut self) {
        let target = self.limit - self.limit / 8;
        let mut entries: Vec<_> =
            self.fonts.values().flat_map(|font| font.values().map(|e| (e.used, e.size()))).collect();
        crate::sort_cold_by(&mut entries, |a, b| a.0.cmp(&b.0));
        // Glyphs of one request share a time and go together.
        let (mut size, mut oldest) = (self.size, 0);
        for (used, bytes) in entries {
            if size <= target && used != oldest {
                break;
            }
            size -= bytes;
            oldest = used;
        }
        self.fonts.retain(|key, font| {
            font.retain(|_, e| {
                let keep = e.used > oldest;
                if !keep {
                    self.size -= e.size();
                }
                keep
            });
            if font.is_empty() {
                self.size -= font_size(key);
            }
            !font.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::glyphs::Metrics;
    use super::*;

    fn glyph(bytes: usize) -> Option<Rc<Glyph>> {
        Some(Rc::new(Glyph {
            bitmap: vec![0; bytes],
            bw: bytes,
            bh: 1,
            double: false,
            reserved: false,
            metrics: Metrics::default(),
        }))
    }

    fn known(cache: &GlyphCache, url: &str, stack: &str) -> Vec<(u32, bool)> {
        let mut out = vec![];
        cache.get(url, stack, 0..100, |cp, g| out.push((cp, g.is_some())));
        out
    }

    #[test]
    fn keeps_fonts_apart_and_remembers_missing_glyphs() {
        let cache = GlyphCache::new(1 << 20);
        cache.insert("u", "A", [(1, glyph(10)), (2, None)].into_iter());
        assert_eq!(known(&cache, "u", "A"), [(1, true), (2, false)]);
        assert!(known(&cache, "u", "B").is_empty());
        assert!(known(&cache, "v", "A").is_empty());
        cache.clone().clear();
        assert!(known(&cache, "u", "A").is_empty());
        assert_eq!(cache.size(), 0);
    }

    #[test]
    fn preloaded_glyphs_never_evict_and_leave_one_by_one() {
        let varint = |mut n: usize| {
            let mut out = vec![];
            while n > 127 {
                out.push(n as u8 | 128);
                n >>= 7;
            }
            out.push(n as u8);
            out
        };
        let message = |field: u8, body: &[u8]| [vec![field << 3 | 2], varint(body.len()), body.to_vec()].concat();
        // Glyphs of 1 x 1 pixels with a border of 3.
        let pbf = |ids: std::ops::Range<u8>| {
            let glyphs: Vec<u8> = ids
                .flat_map(|id| {
                    let head = [vec![8, id], message(2, &[7; 49])].concat();
                    message(3, &[head, vec![24, 1, 32, 1, 40, 0, 48, 0, 56, 1]].concat())
                })
                .collect();
            message(1, &glyphs)
        };
        let cps: Vec<u32> = (1..41).collect();
        let all = GlyphCache::new(1 << 20);
        assert!(all.preload("u", "A", &cps, &pbf(1..41)));
        assert_eq!(known(&all, "u", "A").len(), 40);
        let full = all.size();
        assert!(all.preload("u", "A", &cps, &pbf(1..41)), "known glyphs take no space");
        assert_eq!(all.size(), full);

        let cache = GlyphCache::new(full / 2);
        cache.insert("u", "A", std::iter::once((90, glyph(10))));
        assert!(!cache.preload("u", "A", &cps, &pbf(1..41)));
        assert!(cache.size() <= full / 2);
        let before: Vec<_> = known(&cache, "u", "A").iter().map(|k| k.0).collect();
        assert!(before.contains(&1) && before.contains(&90) && !before.contains(&40), "{before:?}");

        // Later text pushes out the end of the list, not all of it.
        let cache = GlyphCache::new(full + 100);
        assert!(cache.preload("u", "A", &cps, &pbf(1..41)));
        cache.insert("u", "B", std::iter::once((1, glyph(200))));
        let left = known(&cache, "u", "A");
        assert!(left.len() > 25 && left.iter().any(|k| k.0 == 1) && left.iter().all(|k| k.0 != 40), "{left:?}");

        // Empty or already-cached code points short-circuit without touching PBF bytes or size.
        assert!(all.preload("u", "A", &[], &[]));
        assert!(all.preload("u", "A", &cps, &[0xff, 0xff, 0xff]));
        assert_eq!(all.size(), full);
    }

    #[test]
    fn preloading_remembers_what_the_font_lacks() {
        let cache = GlyphCache::new(1 << 20);
        cache.insert("u", "A", std::iter::once((5, glyph(10))));
        // An empty answer: none of these exist, but what is known stays.
        assert!(cache.preload("u", "A", &[7, 5, 6, 7], &[]));
        assert_eq!(known(&cache, "u", "A"), [(5, true), (6, false), (7, false)]);
        // Entries for missing characters count too, and those left out remain unknown.
        let small = GlyphCache::new(font_size(&("u".into(), "A".into())) + ENTRY_BYTES);
        assert!(!small.preload("u", "A", &[7, 6], &[]));
        assert_eq!(known(&small, "u", "A"), [(7, false)]);
        let none = GlyphCache::new(10);
        assert!(!none.preload("u", "A", &[7], &[]));
        assert_eq!(none.size(), 0);
    }

    #[test]
    fn evicts_the_least_recently_used_and_counts_what_is_left() {
        let cache = GlyphCache::new(10_000);
        for cp in 0..8 {
            cache.insert("u", "A", std::iter::once((cp, glyph(1000))));
        }
        cache.insert("u", "A", std::iter::once((7, glyph(1000))));
        cache.get("u", "A", std::iter::once(0), |_, _| {});
        cache.insert("u", "B", std::iter::once((50, glyph(1000))));
        let kept = known(&cache, "u", "A");
        assert!(kept.contains(&(0, true)) && !kept.contains(&(1, true)), "{kept:?}");
        assert_eq!(known(&cache, "u", "B"), [(50, true)]);
        assert!(cache.size() <= 10_000);
        let each = ENTRY_BYTES + GLYPH_BYTES + 1000;
        assert_eq!(cache.size(), (kept.len() + 1) * each + 2 * (ENTRY_BYTES + 2));

        // One request larger than the cache leaves nothing behind.
        cache.insert("u", "C", (0..100).map(|cp| (cp, glyph(1000))));
        assert_eq!(cache.size(), 0);
        GlyphCache::new(0).insert("u", "A", std::iter::once((1, glyph(1))));
    }
}
