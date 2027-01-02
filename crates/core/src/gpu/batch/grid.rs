//! Where the features of a batch are, so that a hit test does not ask all of them.
use super::{NOWHERE, Parts, union};
use std::sync::Arc;

/// A feature in more cells than this is a candidate everywhere.
const MOST_CELLS: usize = 64;

/// Squares of the CRS with the slots whose bounds meet them. What lies outside belongs to the nearest cells.
/// Copies share all but the edited cells.
#[derive(Clone)]
pub(crate) struct Grid {
    corner: [f64; 2],
    side: f64,
    size: [usize; 2],
    cells: Parts<Vec<u32>>,
    large: Arc<Vec<u32>>,
    /// How many features it was made for.
    pub(super) made_for: usize,
}

impl Grid {
    /// For `bounds` by slot, which are `NOWHERE` for empty slots.
    pub(crate) fn new(bounds: impl Iterator<Item = [f64; 4]> + Clone) -> Self {
        let (mut all, mut count) = (NOWHERE, 0_usize);
        for b in bounds.clone().filter(|b| b[0] <= b[2]) {
            (all, count) = (union(all, b), count + 1);
        }
        let all = if count == 0 { [0.; 4] } else { all };
        let (w, h) = (all[2] - all[0], all[3] - all[1]);
        // About four features for each cell, and not too many cells if all are in a row.
        let side = (w * h * 4. / count.max(1) as f64).sqrt().max(w.max(h) / 1024.);
        let side = if side > 0. { side } else { 1. };
        let size = [w, h].map(|v| ((v / side).ceil() as usize).max(1));
        let mut grid = Self {
            corner: [all[0], all[1]],
            side,
            size,
            cells: Parts::new(vec![Vec::new(); size[0] * size[1]]),
            large: Arc::default(),
            made_for: count,
        };
        bounds.enumerate().for_each(|(slot, b)| grid.insert(slot, b));
        grid
    }

    /// The first and the last column and row.
    fn range(&self, b: [f64; 4]) -> [usize; 4] {
        let at = |v: f64, k: usize| (((v - self.corner[k]) / self.side).max(0.) as usize).min(self.size[k] - 1);
        [at(b[0], 0), at(b[1], 1), at(b[2], 0), at(b[3], 1)]
    }

    fn cells_of(&self, [l, t, r, b]: [usize; 4]) -> impl Iterator<Item = usize> + use<> {
        let width = self.size[0];
        (t..=b).flat_map(move |y| (l..=r).map(move |x| y * width + x))
    }

    fn change(&mut self, b: [f64; 4], f: impl Fn(&mut Vec<u32>)) {
        if b[0] > b[2] {
            return;
        }
        let range = self.range(b);
        if area(range) > MOST_CELLS {
            return f(Arc::make_mut(&mut self.large));
        }
        self.cells_of(range).for_each(|i| f(self.cells.edit(i)));
    }

    pub(crate) fn insert(&mut self, slot: usize, bounds: [f64; 4]) {
        self.change(bounds, |cell| cell.push(slot as u32));
    }

    pub(crate) fn remove(&mut self, slot: usize, bounds: [f64; 4]) {
        self.change(bounds, |cell| cell.retain(|&s| s != slot as u32));
    }

    /// All slots that may be in `bounds`, the last one first. `None` if asking every slot costs no more.
    pub(crate) fn candidates(&self, bounds: [f64; 4]) -> Option<Vec<u32>> {
        let range = self.range(bounds);
        if area(range) * 2 > self.cells.len() {
            return None;
        }
        let mut out = (*self.large).clone();
        self.cells_of(range).for_each(|i| out.extend(self.cells.get(i)));
        out.sort_unstable_by(|a, b| b.cmp(a));
        out.dedup();
        Some(out)
    }
}

fn area([l, t, r, b]: [usize; 4]) -> usize {
    (r - l + 1) * (b - t + 1)
}
