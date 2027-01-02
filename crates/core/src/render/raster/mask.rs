//! Packed bitset and pixel coverage masks for tile clipping.

use std::ops::Range;
use std::sync::Arc;

use super::scan::for_each_run;

/// Packed bitset (`Vec<u64>`), 8× smaller than `Vec<bool>`.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    pub fn zeroed(len: usize) -> Self {
        Self { words: vec![0; len.div_ceil(64)] }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    #[inline(always)]
    pub fn get(&self, i: usize) -> bool {
        (self.words[i >> 6] >> (i & 63)) & 1 != 0
    }

    #[inline(always)]
    pub fn set(&mut self, i: usize) {
        self.words[i >> 6] |= 1u64 << (i & 63);
    }

    #[inline(always)]
    pub fn clear(&mut self, i: usize) {
        self.words[i >> 6] &= !(1u64 << (i & 63));
    }

    #[inline]
    pub fn set_range(&mut self, range: Range<usize>) {
        if range.start >= range.end {
            return;
        }
        let first = range.start >> 6;
        let last = (range.end - 1) >> 6;
        let start_mask = !0u64 << (range.start & 63);
        let end_mask = !0u64 >> ((64 - (range.end & 63)) & 63);
        if first == last {
            self.words[first] |= start_mask & end_mask;
        } else {
            self.words[first] |= start_mask;
            self.words[first + 1..last].fill(!0u64);
            self.words[last] |= end_mask;
        }
    }

    #[inline]
    pub fn clear_range(&mut self, range: Range<usize>) {
        if range.start >= range.end {
            return;
        }
        let first = range.start >> 6;
        let last = (range.end - 1) >> 6;
        let start_mask = !0u64 << (range.start & 63);
        let end_mask = !0u64 >> ((64 - (range.end & 63)) & 63);
        if first == last {
            self.words[first] &= !(start_mask & end_mask);
        } else {
            self.words[first] &= !start_mask;
            self.words[first + 1..last].fill(0);
            self.words[last] &= !end_mask;
        }
    }

    #[inline]
    pub fn any(&self) -> bool {
        self.words.iter().any(|&w| w != 0)
    }

    #[inline]
    pub fn any_in_range(&self, range: Range<usize>) -> bool {
        if range.start >= range.end {
            return false;
        }
        let first = range.start >> 6;
        let last = (range.end - 1) >> 6;
        let start_mask = !0u64 << (range.start & 63);
        let end_mask = !0u64 >> ((64 - (range.end & 63)) & 63);
        if first == last {
            (self.words[first] & start_mask & end_mask) != 0
        } else {
            (self.words[first] & start_mask) != 0
                || self.words[first + 1..last].iter().any(|&w| w != 0)
                || (self.words[last] & end_mask) != 0
        }
    }

    #[inline]
    pub fn difference_with(&mut self, other: &Self) {
        for (a, &b) in self.words.iter_mut().zip(&other.words) {
            *a &= !b;
        }
    }

    #[inline]
    pub fn words(&self) -> &[u64] {
        &self.words
    }
}

/// The index of the mask each pixel belongs to, row by row. Up to 255 masks take one byte per pixel,
/// a quarter of the picture the map is made for.
#[derive(Clone, Debug)]
pub(crate) enum Owners {
    Bytes(Vec<u8>),
    Words(Vec<u32>),
}

impl Owners {
    /// A map of `len` pixels without a mask, for the indexes below `count`.
    fn new(len: usize, count: usize) -> Self {
        // The largest value means no mask.
        if count <= u8::MAX as usize { Self::Bytes(vec![u8::MAX; len]) } else { Self::Words(vec![u32::MAX; len]) }
    }

    fn fill(&mut self, range: Range<usize>, id: u32) {
        match self {
            Self::Bytes(map) => map[range].fill(id as u8),
            Self::Words(map) => map[range].fill(id),
        }
    }

    #[inline(always)]
    fn is(&self, i: usize, id: u32) -> bool {
        match self {
            Self::Bytes(map) => map[i] == id as u8,
            Self::Words(map) => map[i] == id,
        }
    }

    fn contains(&self, range: Range<usize>, id: u32) -> bool {
        match self {
            Self::Bytes(map) => map[range].contains(&(id as u8)),
            Self::Words(map) => map[range].contains(&id),
        }
    }

    fn for_each(&self, id: u32, f: impl FnMut(usize)) {
        let len = match self {
            Self::Bytes(map) => map.len(),
            Self::Words(map) => map.len(),
        };
        (0..len).filter(|&i| self.is(i, id)).for_each(f);
    }
}

/// Pixel coverage mask (like the stencil clip of a tile).
#[derive(Clone, Debug)]
pub struct Mask {
    w: usize,
    h: usize,
    coverage: Coverage,
}

#[derive(Clone, Debug)]
enum Coverage {
    Rectangle {
        x: [usize; 2],
        y: [usize; 2],
    },
    /// One contiguous interval per scanline, including empty rows, plus their tight bounding box
    /// and a verified inscribed rectangle (empty `[0; 4]` when none) where every pixel is covered.
    Rows {
        rows: Arc<Vec<Range<usize>>>,
        bounds: [usize; 4],
        inner: [usize; 4],
    },
    Pixels(Arc<BitSet>),
    /// The pixels whose entry in a row-major map shared by disjoint masks is this one's index.
    // Presented fill indexes can outlive the renderer and move to the host thread.
    Owner(Arc<Owners>, u32),
}

impl Mask {
    /// Dense projected masks already share a complete tile ownership map.
    #[cfg(feature = "gpu-prototype")]
    pub(crate) fn owners(&self) -> Option<&Owners> {
        match &self.coverage {
            Coverage::Owner(map, _) => Some(map),
            _ => None,
        }
    }

    /// Intersect rectangular coverage with the target clip once per tile.
    /// Other masks still require per-row or per-pixel coverage tests.
    pub(crate) fn rectangle_clip(&self, [left, top, right, bottom]: [usize; 4]) -> Option<[usize; 4]> {
        let Coverage::Rectangle { x, y } = &self.coverage else { return None };
        Some([left.max(x[0]), top.max(y[0]), right.min(x[1]), bottom.min(y[1])])
    }

    /// A rectangular tile needs only a scissor. Other shapes still need a coverage test.
    pub(crate) fn draw_clip(&self, clip: [usize; 4]) -> Option<([usize; 4], Option<&Self>)> {
        let (bounds, mask) = match self.rectangle_clip(clip) {
            Some(rect) => (rect, None),
            None => (self.bounding_clip(clip), Some(self)),
        };
        (bounds[0] < bounds[2] && bounds[1] < bounds[3]).then_some((bounds, mask))
    }

    /// Tight bounding rectangle `[left, top, right, bottom]` of covered pixels inside `clip`.
    /// Every covered pixel in `clip` lies within the returned box; non-rectangular masks still
    /// need per-row or per-pixel coverage checks.
    pub(crate) fn bounding_clip(&self, [left, top, right, bottom]: [usize; 4]) -> [usize; 4] {
        let (x1, y1) = (right.min(self.w), bottom.min(self.h));
        if left >= x1 || top >= y1 {
            return [0; 4];
        }
        match &self.coverage {
            Coverage::Rectangle { x, y } => {
                let (l, t, r, b) = (left.max(x[0]), top.max(y[0]), x1.min(x[1]), y1.min(y[1]));
                if l < r && t < b { [l, t, r, b] } else { [0; 4] }
            }
            Coverage::Rows { rows, bounds, .. } => {
                let (l, t, r, b) = (left.max(bounds[0]), top.max(bounds[1]), x1.min(bounds[2]), y1.min(bounds[3]));
                if l >= r || t >= b {
                    return [0; 4];
                }
                if left <= bounds[0] && x1 >= bounds[2] && top <= bounds[1] && y1 >= bounds[3] {
                    return *bounds;
                }
                let (mut min_x, mut min_y, mut max_x, mut max_y) = (usize::MAX, usize::MAX, 0usize, 0usize);
                for (y, span) in rows[t..b].iter().enumerate() {
                    let s = span.start.max(l);
                    let e = span.end.min(r);
                    if s < e {
                        let row = t + y;
                        min_x = min_x.min(s);
                        max_x = max_x.max(e);
                        if min_y == usize::MAX {
                            min_y = row;
                        }
                        max_y = row + 1;
                    }
                }
                if min_x < max_x && min_y < max_y { [min_x, min_y, max_x, max_y] } else { [0; 4] }
            }
            Coverage::Pixels(_) | Coverage::Owner(..) => [left, top, x1, y1],
        }
    }

    fn compute_inner(rows: &[Range<usize>], bounds: [usize; 4]) -> [usize; 4] {
        let mut inner = [0usize; 4];
        if bounds[0] < bounds[2] && bounds[1] < bounds[3] {
            let span_y = bounds[3] - bounds[1];
            let mut best_area = 0usize;
            for margin in [0, span_y / 16, span_y / 8, span_y / 5] {
                let t = bounds[1] + margin;
                let b = bounds[3].saturating_sub(margin);
                if t >= b {
                    continue;
                }
                let (mut l, mut r) = (0usize, usize::MAX);
                for row in &rows[t..b] {
                    if row.start >= row.end {
                        l = r;
                        break;
                    }
                    l = l.max(row.start);
                    r = r.min(row.end);
                    if l >= r {
                        break;
                    }
                }
                if l < r {
                    let area = (r - l) * (b - t);
                    if area > best_area {
                        best_area = area;
                        inner = [l, t, r, b];
                    }
                }
            }
        }
        inner
    }

    #[cfg(test)]
    fn rows_mask(w: usize, h: usize, rows: Vec<Range<usize>>) -> Mask {
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (usize::MAX, usize::MAX, 0usize, 0usize);
        for (y, span) in rows.iter().enumerate() {
            if span.start < span.end {
                min_x = min_x.min(span.start);
                max_x = max_x.max(span.end);
                if min_y == usize::MAX {
                    min_y = y;
                }
                max_y = y + 1;
            }
        }
        let bounds = if min_x < max_x && min_y < max_y { [min_x, min_y, max_x, max_y] } else { [0; 4] };
        let inner = Self::compute_inner(&rows, bounds);
        Mask { w, h, coverage: Coverage::Rows { rows: Arc::new(rows), bounds, inner } }
    }

    #[inline(always)]
    pub(crate) fn rows_slice(&self) -> Option<&[Range<usize>]> {
        match &self.coverage {
            Coverage::Rows { rows, .. } => Some(rows),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn inner_rect(&self) -> Option<[usize; 4]> {
        match &self.coverage {
            Coverage::Rectangle { x, y } if x[0] < x[1] && y[0] < y[1] => Some([x[0], y[0], x[1], y[1]]),
            Coverage::Rows { inner, .. } if inner[0] < inner[2] && inner[1] < inner[3] => Some(*inner),
            _ => None,
        }
    }

    pub fn empty() -> Mask {
        Mask { w: 0, h: 0, coverage: Coverage::Rectangle { x: [0, 0], y: [0, 0] } }
    }

    /// Disjoint masks from rectangular owner blocks `(y0, y1, x0, x1, id)` emitted in increasing
    /// `x` order within each horizontal band (with `u32::MAX` runs omitted). Lazily allocates row
    /// arrays only for tiles that actually own pixels and tracks bounds incrementally.
    pub(crate) fn from_owner_blocks(
        w: usize,
        h: usize,
        count: usize,
        visit: impl FnOnce(&mut dyn FnMut(usize, usize, usize, usize, u32)),
    ) -> Vec<Mask> {
        let dense_masks = |owners: Owners| {
            let owners = Arc::new(owners);
            (0..count as u32).map(|i| Mask { w, h, coverage: Coverage::Owner(Arc::clone(&owners), i) }).collect()
        };
        if count.saturating_mul(size_of::<Range<usize>>()) >= w.saturating_mul(size_of::<u32>()) {
            let mut pixels = Owners::new(w * h, count);
            visit(&mut |y0, y1, x0, x1, id| {
                if id != u32::MAX && x0 < x1 {
                    for y in y0..y1 {
                        pixels.fill(y * w + x0..y * w + x1, id);
                    }
                }
            });
            return dense_masks(pixels);
        }
        let mut rows: Vec<Vec<Range<usize>>> = (0..count).map(|_| Vec::new()).collect();
        let mut bounds = vec![[usize::MAX, usize::MAX, 0usize, 0usize]; count];
        let mut dense: Option<Owners> = None;
        let mut max_y = 0usize;
        let mut emit = |y0: usize, y1: usize, x0: usize, x1: usize, id: u32| {
            if id == u32::MAX || x0 >= x1 || y0 >= y1 {
                return;
            }
            if let Some(pixels) = &mut dense {
                for y in y0..y1 {
                    pixels.fill(y * w + x0..y * w + x1, id);
                }
                return;
            }
            if y1 - 1 > max_y {
                max_y = y1 - 1;
            }
            let tid = id as usize;
            let tile_rows = &mut rows[tid];
            if tile_rows.is_empty() {
                tile_rows.resize(h, 0..0);
            }
            let b = &mut bounds[tid];
            b[0] = b[0].min(x0);
            b[1] = b[1].min(y0);
            b[2] = b[2].max(x1);
            b[3] = b[3].max(y1);
            for y in y0..y1 {
                let run = &mut tile_rows[y];
                if run.end == 0 {
                    *run = x0..x1;
                } else if run.end == x0 {
                    run.end = x1;
                } else {
                    let mut pixels = Owners::new(w * h, count);
                    for (t_idx, tile) in rows.iter().enumerate() {
                        if tile.is_empty() {
                            continue;
                        }
                        let tb = bounds[t_idx];
                        let hi = tb[3].min(max_y + 1);
                        for (r, span) in tile[tb[1]..hi].iter().enumerate() {
                            if !span.is_empty() {
                                let row = tb[1] + r;
                                pixels.fill(row * w + span.start..row * w + span.end, t_idx as u32);
                            }
                        }
                    }
                    for row in y..y1 {
                        pixels.fill(row * w + x0..row * w + x1, id);
                    }
                    dense = Some(pixels);
                    return;
                }
            }
        };
        visit(&mut emit);
        match dense {
            Some(pixels) => dense_masks(pixels),
            None => rows
                .into_iter()
                .zip(bounds)
                .map(|(r, b)| {
                    if r.is_empty() || b[0] >= b[2] || b[1] >= b[3] {
                        Mask::empty()
                    } else {
                        let inner = Self::compute_inner(&r, b);
                        Mask { w, h, coverage: Coverage::Rows { rows: Arc::new(r), bounds: b, inner } }
                    }
                })
                .collect(),
        }
    }

    /// Disjoint masks from horizontal runs `(y, x0, x1, id)` emitted in increasing `x` order per row
    /// (with `u32::MAX` runs omitted). Equivalent to `from_owners`, avoiding per-pixel iteration inside
    /// uniform cells.
    #[cfg(test)]
    pub fn from_owner_runs(
        w: usize,
        h: usize,
        count: usize,
        visit: impl FnOnce(&mut dyn FnMut(usize, usize, usize, u32)),
    ) -> Vec<Mask> {
        Self::from_owner_blocks(w, h, count, |emit_block| {
            let mut emit_row = |y, x0, x1, id| emit_block(y, y + 1, x0, x1, id);
            visit(&mut emit_row);
        })
    }

    /// Disjoint masks from the index of each pixel's mask (row-major, `u32::MAX` for none).
    #[cfg(test)]
    pub fn from_owners(w: usize, h: usize, count: usize, mut owners: impl Iterator<Item = u32>) -> Vec<Mask> {
        let dense = |pixels: Vec<u32>| {
            let owners = Arc::new(Owners::Words(pixels));
            (0..count as u32).map(|i| Mask { w, h, coverage: Coverage::Owner(Arc::clone(&owners), i) }).collect()
        };
        // Projected tile borders can curve. Store row intervals only when
        // smaller than the shared pixel map and the coverage is contiguous.
        if count.saturating_mul(size_of::<Range<usize>>()) >= w.saturating_mul(size_of::<u32>()) {
            return dense(owners.collect());
        }
        let mut rows = vec![vec![0..0; h]; count];
        for y in 0..h {
            for x in 0..w {
                let i = owners.next().unwrap();
                if i == u32::MAX {
                    continue;
                }
                let run = &mut rows[i as usize][y];
                if run.end == 0 {
                    run.start = x;
                } else if run.end != x {
                    // A second interval in this row. Recover the prefix from
                    // the disjoint runs, without repeating any tile lookup.
                    let mut pixels = Vec::with_capacity(w * h);
                    pixels.resize(y * w + x, u32::MAX);
                    for (id, tile) in rows.iter().enumerate() {
                        for (r, span) in tile[..=y].iter().enumerate() {
                            pixels[r * w + span.start..r * w + span.end].fill(id as u32);
                        }
                    }
                    pixels.push(i);
                    pixels.extend(owners);
                    return dense(pixels);
                }
                run.end = x + 1;
            }
        }
        rows.into_iter().map(|r| Self::rows_mask(w, h, r)).collect()
    }

    /// The covered portion of `x0..x1` on this scanline. Masks with holes
    /// can have multiple intervals and require individual pixel tests.
    #[inline(always)]
    pub fn clip_run(&self, y: usize, x0: usize, x1: usize) -> Option<Range<usize>> {
        let (left, right) = match &self.coverage {
            Coverage::Rectangle { x: xs, y: ys } if y >= ys[0] && y < ys[1] => (xs[0], xs[1]),
            Coverage::Rectangle { .. } => return Some(x0..x0),
            Coverage::Rows { rows, .. } => (rows[y].start, rows[y].end),
            _ => return None,
        };
        let start = left.max(x0);
        Some(start..right.min(x1).max(start))
    }

    /// Whether the mask has a pixel in the area `[x0, y0, x1, y1)`, such as the pixels kept inside a
    /// margin (`Target::clip`).
    pub fn has_pixel_inside(&self, [x0, y0, x1, y1]: [usize; 4]) -> bool {
        let (x1, y1) = (x1.min(self.w), y1.min(self.h));
        if x0 >= x1 || y0 >= y1 {
            return false;
        }
        let rows = |r: usize| r * self.w + x0..r * self.w + x1;
        match &self.coverage {
            Coverage::Rectangle { x, y } => x[0].max(x0) < x[1].min(x1) && y[0].max(y0) < y[1].min(y1),
            Coverage::Rows { rows: spans, bounds, .. } => {
                let (l, t, r, b) = (x0.max(bounds[0]), y0.max(bounds[1]), x1.min(bounds[2]), y1.min(bounds[3]));
                l < r && t < b && spans[t..b].iter().any(|span| span.start.max(l) < span.end.min(r))
            }
            Coverage::Pixels(bits) => (y0..y1).any(|r| bits.any_in_range(rows(r))),
            Coverage::Owner(owners, i) => (y0..y1).any(|r| owners.contains(rows(r), *i)),
        }
    }

    // Called per fragment: LLVM keeps it out of line otherwise.
    #[inline(always)]
    pub fn get(&self, x: usize, y: usize) -> bool {
        match &self.coverage {
            Coverage::Rectangle { x: xs, y: ys } => x >= xs[0] && x < xs[1] && y >= ys[0] && y < ys[1],
            Coverage::Rows { rows, .. } => rows[y].contains(&x),
            Coverage::Pixels(bits) => bits.get(y * self.w + x),
            Coverage::Owner(owners, i) => owners.is(y * self.w + x, *i),
        }
    }

    fn pixels_mut(&mut self) -> &mut BitSet {
        match &self.coverage {
            Coverage::Rectangle { .. } | Coverage::Rows { .. } => {
                let mut bits = BitSet::zeroed(self.w * self.h);
                for y in 0..self.h {
                    let row = self.clip_run(y, 0, self.w).unwrap();
                    bits.set_range(y * self.w + row.start..y * self.w + row.end);
                }
                self.coverage = Coverage::Pixels(Arc::new(bits));
            }
            Coverage::Owner(owners, i) => {
                let mut bits = BitSet::zeroed(self.w * self.h);
                owners.for_each(*i, |idx| bits.set(idx));
                self.coverage = Coverage::Pixels(Arc::new(bits));
            }
            Coverage::Pixels(_) => {}
        }
        let Coverage::Pixels(bits) = &mut self.coverage else { unreachable!() };
        Arc::make_mut(bits)
    }

    pub fn subtract(&mut self, other: &Mask) {
        let w = self.w;
        let bits = self.pixels_mut();
        match &other.coverage {
            Coverage::Rectangle { .. } | Coverage::Rows { .. } => {
                for y in 0..other.h {
                    let row = other.clip_run(y, 0, w).unwrap();
                    bits.clear_range(y * w + row.start..y * w + row.end);
                }
            }
            Coverage::Pixels(other) => bits.difference_with(other),
            Coverage::Owner(owners, i) => {
                owners.for_each(*i, |idx| bits.clear(idx));
            }
        }
    }

    /// Coverage of a straight-edged screen-space quad. Geographic projection and any
    /// tessellation of curved boundaries belong before this operation.
    pub fn from_quad(w: usize, h: usize, q: [[f64; 2]; 4]) -> Mask {
        // Decide from screen geometry, never from the geographic projection
        // or camera bearing.
        let area = (q[1][0] - q[0][0]) * (q[3][1] - q[0][1]);
        if area != 0.0
            && area.is_finite()
            && q.iter().flatten().all(|v| v.is_finite())
            && q[0][1] == q[1][1]
            && q[2][1] == q[3][1]
            && q[0][0] == q[3][0]
            && q[1][0] == q[2][0]
        {
            let (left, right) = (q[0][0].min(q[1][0]), q[0][0].max(q[1][0]));
            let (top, bottom) = (q[0][1].min(q[3][1]), q[0][1].max(q[3][1]));
            // GL includes the left and bottom boundaries, excludes the right and top.
            let x = [
                (left - 0.5).ceil().max(0.0).min(w as f64) as usize,
                (right - 0.5).ceil().max(0.0).min(w as f64) as usize,
            ];
            let y = [
                ((top - 0.5).floor() + 1.0).max(0.0).min(h as f64) as usize,
                ((bottom - 0.5).floor() + 1.0).max(0.0).min(h as f64) as usize,
            ];
            return Mask { w, h, coverage: Coverage::Rectangle { x, y } };
        }
        // A rotated tile usually covers one interval per row. Check the
        // actual triangle runs so even a folded quad preserves any gaps.
        let mut mask =
            Mask { w, h, coverage: Coverage::Rows { rows: Arc::new(vec![0..0; h]), bounds: [0; 4], inner: [0; 4] } };
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (usize::MAX, usize::MAX, 0usize, 0usize);
        for tri in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
            for_each_run(w, h, tri, |y, x0, x1| {
                if let Coverage::Rows { rows, .. } = &mut mask.coverage {
                    let run = &mut Arc::make_mut(rows)[y];
                    if x0 < x1 {
                        min_x = min_x.min(x0);
                        max_x = max_x.max(x1);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y + 1);
                    }
                    if run.start == run.end {
                        *run = x0..x1;
                        return;
                    }
                    if run.start <= x1 && x0 <= run.end {
                        *run = run.start.min(x0)..run.end.max(x1);
                        return;
                    }
                }
                mask.pixels_mut().set_range(y * w + x0..y * w + x1);
            });
        }
        if let Coverage::Rows { rows, bounds, inner } = &mut mask.coverage
            && min_x < max_x
            && min_y < max_y
        {
            *bounds = [min_x, min_y, max_x, max_y];
            *inner = Self::compute_inner(rows, *bounds);
        }
        mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounding_clip_tracks_rows_and_rotated_quads() {
        let masks = Mask::from_owner_runs(64, 64, 3, |emit| {
            emit(10, 5, 20, 0);
            emit(11, 8, 25, 0);
            emit(12, 12, 30, 0);
            emit(30, 40, 50, 1);
            // mask 2 stays empty
        });
        assert_eq!(masks[0].bounding_clip([0, 0, 64, 64]), [5, 10, 30, 13]);
        assert_eq!(masks[0].bounding_clip([0, 11, 64, 12]), [8, 11, 25, 12]);
        assert_eq!(masks[0].bounding_clip([22, 10, 28, 13]), [22, 11, 28, 13]);
        assert!(masks[2].inner_rect().is_none());
        if let Some([l, t, r, b]) = masks[0].inner_rect() {
            for y in t..b {
                for x in l..r {
                    assert!(masks[0].get(x, y), "inner_rect pixel ({x}, {y}) must be covered");
                }
            }
        }
        assert_eq!(masks[0].bounding_clip([0, 20, 64, 64]), [0, 0, 0, 0]);
        assert_eq!(masks[1].bounding_clip([0, 0, 64, 64]), [40, 30, 50, 31]);
        assert_eq!(masks[2].bounding_clip([0, 0, 64, 64]), [0, 0, 0, 0]);

        let rect = Mask::from_quad(64, 64, [[4., 8.], [20., 8.], [20., 30.], [4., 30.]]);
        std::assert_matches!(rect.draw_clip([10, 0, 64, 25]), Some(([10, 8, 20, 25], None)));
        assert!(rect.draw_clip([20, 0, 64, 64]).is_none());

        // Rotated quad uses Coverage::Rows and populates tight bounds matching covered pixels.
        let quad = Mask::from_quad(64, 64, [[20.0, 10.0], [45.0, 22.0], [33.0, 47.0], [8.0, 35.0]]);
        let bbox = quad.bounding_clip([0, 0, 64, 64]);
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (usize::MAX, usize::MAX, 0, 0);
        for y in 0..64 {
            for x in 0..64 {
                if quad.get(x, y) {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x + 1);
                    max_y = max_y.max(y + 1);
                }
            }
        }
        assert_eq!(bbox, [min_x, min_y, max_x, max_y]);
        assert_eq!(quad.bounding_clip([0, 0, 64, 5]), [0, 0, 0, 0]);
        let (clip, mask) = quad.draw_clip([0, 0, 64, 64]).unwrap();
        assert_eq!(clip, bbox);
        assert!(std::ptr::eq(mask.unwrap(), &quad));
        assert!(quad.draw_clip([0, 0, 64, 5]).is_none());
    }

    use proptest::prelude::*;

    /// A picture's size, how many masks share it, and a seed for the blocks of each row band.
    fn blocks() -> impl Strategy<Value = (usize, usize, usize, Vec<(usize, usize, usize, u32)>)> {
        // 255 masks are the most that take one byte per pixel.
        let count = prop_oneof![1..6usize, 250..260usize];
        (1..80usize, 1..24usize, count).prop_flat_map(|(w, h, count)| {
            // No mask, the first and the last one are likelier than by chance.
            let id = prop_oneof![Just(u32::MAX), Just(0), Just(count as u32 - 1), 0..count as u32];
            let block = (0..h, 1..5usize, 1..30usize, id);
            (Just(w), Just(h), Just(count), proptest::collection::vec(block, 0..40))
        })
    }

    proptest! {
        /// Masks sharing a map answer as the index of each pixel does, however many they are.
        #[test]
        fn owner_blocks_match_pixels((w, h, count, blocks) in blocks()) {
            let mut pixels = vec![u32::MAX; w * h];
            let mut ends = vec![0; h];
            let masks = Mask::from_owner_blocks(w, h, count, |emit| {
                for &(y0, rows, len, id) in &blocks {
                    let y1 = (y0 + rows).min(h);
                    // Blocks go from left to right in every row, as the callers make them.
                    let x0 = *ends[y0..y1].iter().max().unwrap();
                    let x1 = (x0 + len).min(w);
                    ends[y0..y1].fill(x1);
                    (y0..y1).for_each(|y| pixels[y * w + x0..y * w + x1].fill(id));
                    emit(y0, y1, x0, x1, id);
                }
            });
            prop_assert_eq!(masks.len(), count);
            let all = Mask::from_quad(w, h, [[0., 0.], [w as f64, 0.], [w as f64, h as f64], [0., h as f64]]);
            for (id, mask) in masks.iter().enumerate() {
                // A mask without pixels has no size.
                let owned = |x: usize, y: usize| pixels[y * w + x] == id as u32;
                let any = pixels.contains(&(id as u32));
                let area = [w / 3, h / 3, w, h];
                let inside = (area[1]..h).any(|y| (area[0]..w).any(|x| owned(x, y)));
                prop_assert_eq!(mask.has_pixel_inside(area), inside);
                if !any {
                    prop_assert!(!mask.has_pixel_inside([0, 0, w, h]));
                    continue;
                }
                let (mut rest, mut own) = (all.clone(), mask.clone());
                rest.subtract(mask);
                own.subtract(&Mask::from_quad(w, h, [[0., 0.], [1., 0.], [1., h as f64], [0., h as f64]]));
                for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
                    prop_assert_eq!(mask.get(x, y), owned(x, y));
                    prop_assert_eq!(rest.get(x, y), !owned(x, y));
                    prop_assert_eq!(own.get(x, y), owned(x, y) && x > 0);
                }
            }
        }
    }
}
