//! A tiny software stand-in for the GL pipeline MapLibre uses: aliased triangle and
//! line rasterization at pixel centers, linear varyings, and premultiplied "over"
//! blending into an 8-bit framebuffer. Anti-aliasing comes from the emulated shaders,
//! exactly as in MapLibre (which renders without MSAA).

mod blend;
mod mask;
mod scan;

use std::ops::Range;

#[cfg(any(test, not(simd)))]
pub use blend::round;
#[cfg(any(test, simd))]
pub(super) use blend::unpremultiply;
#[cfg(simd)]
pub(super) use blend::unpremultiply_pixel;
use blend::unpremultiply_slice;
pub use blend::{LayerBlend, blend_pixel, opaque_pixel};
#[cfg(feature = "gpu-prototype")]
pub(crate) use mask::Owners;
pub use mask::{BitSet, Mask};
#[cfg(all(test, feature = "gpu-prototype"))]
pub use scan::for_each_pixel_in;
#[cfg(test)]
pub use scan::for_each_run;
#[cfg(all(feature = "cpu", feature = "gpu-prototype"))]
pub use scan::for_each_run_in;
pub(super) use scan::{QuadSetup, RowPlane, Setup, solid_ring, triangle_setup};
pub use scan::{Scan, convex_quad, for_each_pixel, line, smoothstep, triangle, varying_gradients};
pub(crate) use scan::{edge_cut, triangle_with_blend};

/// Values of consecutive pixels, addressed by their place in the whole picture. A band of a picture holds
/// only its own rows, which start at `base`.
#[derive(Default)]
#[cfg_attr(test, derive(Clone, Debug, PartialEq))]
pub struct Rows<T> {
    pub data: Vec<T>,
    pub base: usize,
}

impl<T> From<Vec<T>> for Rows<T> {
    fn from(data: Vec<T>) -> Self {
        Self { data, base: 0 }
    }
}

impl<T> Rows<T> {
    /// The end of the last row, counted from the top of the picture.
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.base + self.data.len()
    }
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
    #[inline(always)]
    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.data.get_mut(i.wrapping_sub(self.base))
    }
}

impl<T> std::ops::Index<usize> for Rows<T> {
    type Output = T;
    #[inline(always)]
    fn index(&self, i: usize) -> &T {
        &self.data[i.wrapping_sub(self.base)]
    }
}
impl<T> std::ops::IndexMut<usize> for Rows<T> {
    #[inline(always)]
    fn index_mut(&mut self, i: usize) -> &mut T {
        &mut self.data[i.wrapping_sub(self.base)]
    }
}
impl<T> std::ops::Index<Range<usize>> for Rows<T> {
    type Output = [T];
    #[inline(always)]
    fn index(&self, r: Range<usize>) -> &[T] {
        &self.data[r.start.wrapping_sub(self.base)..r.end.wrapping_sub(self.base)]
    }
}
impl<T> std::ops::IndexMut<Range<usize>> for Rows<T> {
    #[inline(always)]
    fn index_mut(&mut self, r: Range<usize>) -> &mut [T] {
        &mut self.data[r.start.wrapping_sub(self.base)..r.end.wrapping_sub(self.base)]
    }
}

/// Tests compare and edit whole pictures, whose rows start at zero.
#[cfg(test)]
impl<T> std::ops::Deref for Rows<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        assert_eq!(self.base, 0);
        &self.data
    }
}
#[cfg(test)]
impl<T> std::ops::DerefMut for Rows<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        assert_eq!(self.base, 0);
        &mut self.data
    }
}
#[cfg(test)]
impl<T> FromIterator<T> for Rows<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

/// Row-major RGBA8 framebuffer, top row first. Only the active clip is drawable
/// and premultiplied. Pixels outside it may already contain straight RGBA.
pub struct Target {
    #[cfg(feature = "render-tests")]
    pub(crate) overdraw: bool,
    pub w: usize,
    pub h: usize,
    pub px: Rows<[u8; 4]>,
    /// When non-empty, pixels written by MapLibre's opaque pass (opaque backgrounds and fill
    /// interiors), which depth-test-free layers drawn later (heatmaps) end up on top of.
    pub opaque: BitSet,
    /// When non-empty, the topmost opaque-pass layer (`layer` value, 0 = none) of each pixel,
    /// standing in for the depth buffer: layers below it skip the pixel, which it overwrites.
    pub occ: Rows<u8>,
    /// One over the distance from the camera to the nearest extrusion. Empty until a layer needs it.
    pub depth: Vec<f32>,
    /// The row of the image that `depth` starts at.
    pub depth_top: usize,
    /// Depth of this layer, shared by layers with the same opaque occluders.
    pub layer: u8,
    /// Whether `occ` can hide anything from the layers being drawn.
    pub cull: bool,
    /// Triangles and lines only cover pixels in `x0..x1`, `y0..y1` (`[x0, y0, x1, y1]`): the part of the
    /// image that is kept (a margin is cropped off, or a dirty region is redrawn).
    pub clip: [usize; 4],
    /// The last blend's color bits, destination and result: runs of fragments often repeat both.
    pub(crate) memo: ([u32; 4], [u8; 4], [u8; 4]),
}

/// Premultiplied color in 0..1.
pub type Rgba = [f32; 4];

/// Short, unmasked spans are frequent in polygon interiors. Cover them with
/// two fixed-size stores from the ends. Only a replacement can safely write
/// overlapping pixels twice. Leave long spans to the regular fill loop.
#[inline]
pub(in crate::render) fn fill_solid(pixels: &mut [[u8; 4]], px: [u8; 4]) {
    #[inline]
    fn ends<const N: usize>(pixels: &mut [[u8; 4]], px: [u8; 4]) {
        let last = pixels.len() - N;
        pixels[..N].copy_from_slice(&[px; N]);
        pixels[last..].copy_from_slice(&[px; N]);
    }

    match pixels.len() {
        0 => {}
        1 => pixels[0] = px,
        2..=3 => ends::<2>(pixels, px),
        4..=7 => ends::<4>(pixels, px),
        8..=15 => ends::<8>(pixels, px),
        16..=31 => ends::<16>(pixels, px),
        _ => pixels.fill(px),
    }
}

impl Target {
    pub fn new(w: usize, h: usize) -> Target {
        Self::cleared(w, h, [0; 4])
    }

    /// Where row `y` starts in `depth`.
    #[inline(always)]
    pub(super) fn depth_row(&self, y: usize) -> usize {
        (y - self.depth_top) * self.w
    }

    pub fn cleared(w: usize, h: usize, pixel: [u8; 4]) -> Target {
        Self::from_pixels(w, h, vec![pixel; w * h])
    }

    pub(crate) fn from_pixels(w: usize, h: usize, px: Vec<[u8; 4]>) -> Target {
        debug_assert_eq!(px.len(), w * h);
        Self::band(w, h, 0, px)
    }

    /// The rows of a `w` by `h` picture that start at row `top` and that `px` holds. Only these are drawn.
    pub(crate) fn band(w: usize, h: usize, top: usize, px: Vec<[u8; 4]>) -> Target {
        let bottom = top + px.len() / w.max(1);
        let memo = ([0; 4], [0; 4], blend_pixel([0; 4], [0.0; 4]));
        Target {
            #[cfg(feature = "render-tests")]
            overdraw: false,
            w,
            h,
            px: Rows { data: px, base: top * w },
            opaque: BitSet::default(),
            occ: Rows::default(),
            depth: Vec::new(),
            depth_top: 0,
            layer: 0,
            cull: false,
            clip: [0, top, w, bottom],
            memo,
        }
    }

    /// The part of `run` in the rows that are drawn.
    #[inline]
    pub(super) fn within(&self, run: Range<usize>) -> Range<usize> {
        let (start, end) = (run.start.max(self.clip[1] * self.w), run.end.min(self.clip[3] * self.w));
        start..end.max(start)
    }

    /// The drawn rows of the `inner_h` rows that start at `margin`, counted from there.
    pub(super) fn inner_rows(&self, margin: usize, inner_h: usize) -> Range<usize> {
        let (start, end) = (self.clip[1].max(margin) - margin, self.clip[3].min(margin + inner_h).max(margin) - margin);
        start..end.max(start)
    }

    #[inline]
    pub(super) fn counting_fragments(&self) -> bool {
        cfg_select! {
            feature = "render-tests" => self.overdraw,
            _ => false,
        }
    }

    #[cfg(feature = "render-tests")]
    pub(crate) fn inspector(w: usize, h: usize) -> Self {
        // The single visible background layer contributes the first fragment.
        Self { overdraw: true, ..Self::cleared(w, h, [32, 32, 32, 255]) }
    }

    /// GL JS's inspector adds 1/8 to each channel for every fragment,
    /// including the transparent parts of a line's antialiasing fringe.
    #[cfg(feature = "render-tests")]
    pub(super) fn count_triangle(&mut self, mask: &Mask, tri: [[f64; 2]; 3]) {
        // WebGL clips in homogeneous coordinates before snapping to a
        // subpixel grid. In this flat view w is constant, so clip in screen
        // space. Rounding an offscreen endpoint first changes the slope.
        let mut polygon = Vec::from(tri);
        let mut clipped = Vec::with_capacity(7);
        for (axis, bound, lower) in [(0, 0., true), (0, self.w as f64, false), (1, 0., true), (1, self.h as f64, false)]
        {
            let Some(mut prev) = polygon.last().copied() else { return };
            let inside = |p: [f64; 2]| if lower { p[axis] >= bound } else { p[axis] <= bound };
            if polygon.iter().copied().all(inside) {
                continue;
            }
            for &p in &polygon {
                if inside(prev) != inside(p) {
                    let t = (bound - prev[axis]) / (p[axis] - prev[axis]);
                    clipped.push(std::array::from_fn(|i| prev[i] + t * (p[i] - prev[i])));
                }
                if inside(p) {
                    clipped.push(p);
                }
                prev = p;
            }
            std::mem::swap(&mut polygon, &mut clipped);
            clipped.clear();
        }
        for p in &mut polygon {
            *p = p.map(|v| (v * 16.).round_ties_even() / 16.);
        }
        for i in 2..polygon.len() {
            if let Some(setup) = Setup::new(self.clip, [polygon[0], polygon[i - 1], polygon[i]]) {
                setup.runs(|y, x0, x1| {
                    for x in x0..x1 {
                        if mask.get(x, y) {
                            let pixel = &mut self.px[y * self.w + x];
                            let level = pixel[0].saturating_add(32);
                            *pixel = [level, level, level, 255];
                        }
                    }
                });
            }
        }
    }

    /// `gl.blendFunc(ONE, ONE_MINUS_SRC_ALPHA)` into a unorm8 target.
    /// Callers check `visible` first (heatmaps, which don't, disable culling).
    #[inline]
    pub fn blend(&mut self, i: usize, c: Rgba) {
        let d = self.px[i];
        let key = c.map(f32::to_bits);
        // `blend_pixel` is a function of the color bits and the destination.
        if key == self.memo.0 && d == self.memo.1 {
            self.px[i] = self.memo.2;
            return;
        }
        let out = blend_pixel(d, c);
        self.memo = (key, d, out);
        self.px[i] = out;
    }

    /// Whether pixel `i` survives the opaque layers above the current one.
    #[inline]
    pub fn visible(&self, i: usize) -> bool {
        !self.cull || self.occ[i] <= self.layer
    }

    /// Can a nonempty tile clip be discarded before preparing its geometry?
    /// An opaque fill's implicit outline also fails at its own depth. The
    /// topmost such layer may have culling disabled, but still hides itself.
    pub(super) fn clip_hidden(&self, [l, t, r, b]: [usize; 4], hide_self: bool) -> bool {
        // With culling off only equal depths may be rejected. For the
        // top layer (255) this is equivalent to rejecting depths above 254.
        if !(self.cull || hide_self && self.layer == u8::MAX) || self.occ.is_empty() {
            return false;
        }
        let threshold = self.layer.saturating_sub(u8::from(hide_self));
        // Most tiles have a visible corner. Only scan the rectangle if all
        // four fail the depth test, including every pixel of irregular masks.
        for y in [t, b - 1] {
            if self.occ[y * self.w + l] <= threshold || self.occ[y * self.w + r - 1] <= threshold {
                return false;
            }
        }
        (t..b).all(|y| {
            let row = &self.occ[y * self.w + l..y * self.w + r];
            cfg_select! {
                simd => fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                    super::simd::hidden_run(simd, row, threshold)),
                _ => row.iter().all(|&d| d > threshold),
            }
        })
    }

    /// Opaque pass: draw `c` (alpha 1, so it replaces whatever is below) and record the
    /// current layer as the pixel's occluder, unless a layer above already covers it.
    pub fn cover(&mut self, i: usize, c: Rgba) {
        if self.visible(i) {
            self.blend(i, c);
            if let Some(o) = self.occ.get_mut(i) {
                *o = self.layer;
            }
            self.mark_opaque(i);
        }
    }

    /// `cover` with the pixel `opaque_pixel` made of `c`.
    #[inline]
    pub fn cover_pixel(&mut self, i: usize, px: [u8; 4]) {
        if self.visible(i) {
            self.px[i] = px;
            if let Some(o) = self.occ.get_mut(i) {
                *o = self.layer;
            }
            self.mark_opaque(i);
        }
    }

    /// Blend once per covering triangle, rounding to RGBA8 after each application.
    /// The caller has already intersected rectangular masks with the scan clip.
    pub(in crate::render) fn blend_run(
        &mut self,
        mask: Option<&Mask>,
        y: usize,
        xs: Range<usize>,
        color: Rgba,
        count: usize,
    ) {
        let (xs, mask) = match mask.and_then(|m| m.clip_run(y, xs.start, xs.end)) {
            Some(run) => (run, None),
            None => (xs, mask),
        };
        if xs.is_empty() || count == 0 {
            return;
        }
        if mask.is_none() {
            let start = y * self.w + xs.start;
            let end = y * self.w + xs.end;
            if let Some(px) = opaque_pixel(color) {
                self.replace_run(start..end, px);
                return;
            }
            cfg_select! {
                simd => {
                    if xs.len() >= 4 {
                        let pixels = &mut self.px[start..end];
                        let occ = self.cull.then(|| (&self.occ[start..end], self.layer));
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                            super::simd::blend_run(simd, pixels, occ, color, count));
                        return;
                    }
                }
                _ => {}
            }
        }
        for _ in 0..count {
            for x in xs.clone() {
                let i = y * self.w + x;
                if self.visible(i) && mask.is_none_or(|m| m.get(x, y)) {
                    self.blend(i, color);
                }
            }
        }
    }

    /// Store a solid opaque color during the translucent pass. Respect
    /// occlusion without marking the pixels as occluders themselves.
    pub fn replace_run(&mut self, range: std::ops::Range<usize>, px: [u8; 4]) {
        let pixels = &mut self.px[range.clone()];
        if self.cull {
            let depth = &self.occ[range];
            cfg_select! {
                simd => {
                    if pixels.len() >= 16 {
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                            super::simd::replace_run(simd, pixels, depth, self.layer, px));
                        return;
                    }
                }
                _ => {}
            }
            for (dst, &depth) in pixels.iter_mut().zip(depth) {
                if depth <= self.layer {
                    *dst = px;
                }
            }
        } else {
            fill_solid(pixels, px);
        }
    }

    /// `cover_pixel` of every pixel in `range`.
    pub fn cover_run(&mut self, range: std::ops::Range<usize>, px: [u8; 4]) {
        let layer = self.layer;
        let pixels = &mut self.px[range.clone()];
        if !self.cull {
            fill_solid(pixels, px);
            if !self.occ.is_empty() {
                self.occ[range.clone()].fill(layer);
            }
            if !self.opaque.is_empty() {
                self.opaque.set_range(range);
            }
            return;
        }

        let depth = &mut self.occ[range.clone()];
        cfg_select! {
            simd => {
                if pixels.len() >= 16 && self.opaque.is_empty() {
                    fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                        super::simd::cover_run(simd, pixels, depth, layer, px));
                    return;
                }
            }
            _ => {}
        }
        for (p, o) in pixels.iter_mut().zip(depth) {
            if *o <= layer {
                *p = px;
                *o = layer;
            }
        }
        if !self.opaque.is_empty() {
            for (i, depth) in range.clone().zip(&self.occ[range]) {
                if *depth == layer {
                    self.opaque.set(i);
                }
            }
        }
    }

    #[inline(always)]
    pub fn is_opaque(&self, i: usize) -> bool {
        !self.opaque.is_empty() && self.opaque.get(i)
    }

    #[inline(always)]
    pub fn set_opaque(&mut self, i: usize) {
        if !self.opaque.is_empty() {
            self.opaque.set(i);
        }
    }

    #[inline(always)]
    pub fn mark_opaque(&mut self, i: usize) {
        self.set_opaque(i);
    }

    /// Finish a freshly painted clip exactly once. A retained frame keeps the
    /// result in straight RGBA until the next redraw clears that region.
    pub(crate) fn finish_clip(&mut self, opaque: bool) {
        // Source-over and the supported blends preserve an opaque backdrop.
        if opaque {
            debug_assert!(self.px.data.iter().all(|p| p[3] == 255));
            return;
        }
        let [x0, y0, x1, y1] = self.clip;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let rows = &mut self.px[y0 * self.w..y1 * self.w];
        if x0 == 0 && x1 == self.w {
            unpremultiply_slice(rows);
        } else {
            for row in rows.chunks_exact_mut(self.w) {
                unpremultiply_slice(&mut row[x0..x1]);
            }
        }
    }

    pub fn into_unpremultiplied(self) -> Vec<u8> {
        // A pixel array and its flattened bytes have the same layout. Reuse the framebuffer
        // allocation for the returned image instead of holding both full-size buffers.
        self.into_straight().into_flattened()
    }

    pub(crate) fn into_straight(mut self) -> Vec<[u8; 4]> {
        unpremultiply_slice(&mut self.px.data);
        self.px.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_stops_paired_edges_at_a_hole_and_resumes_below_it() {
        let points = [[0., 0.], [8., 0.], [8., 6.], [0., 6.], [3., 2.], [3., 4.], [5., 4.], [5., 2.]];
        let outline = [[0, 1], [1, 2], [2, 3], [3, 0], [4, 5], [5, 6], [6, 7], [7, 4]];
        let mut rows = Vec::new();
        assert!(Scan::default().runs([1, 1, 7, 5], &points, &outline, |y, x0, x1, _| rows.push((y, x0, x1))));
        assert_eq!(rows, [(1, 1, 7), (2, 1, 3), (2, 5, 7), (3, 1, 3), (3, 5, 7), (4, 1, 7)]);
    }

    #[test]
    fn translated_grid_scan_matches_triangle_coverage_near_centers() {
        let (w, h) = (32, 24);
        let outline = [[0, 1], [1, 2], [2, 3], [3, 0]];
        let mut scan = Scan::default();
        let unit = 1.0 / (1u64 << 32) as f64;
        for dx in [-unit, 0.0, unit] {
            for dy in [-8.0 * unit, 0.0, 8.0 * unit] {
                // A horizontal edge and a diagonal through pixel centers. Snapping
                // the common offset to zero would change which pixels are covered.
                let points = [[2.5, 2.5], [28.5625, 2.5], [20.5, 20.5], [-1.5, 15.25]].map(|[x, y]| [x + dx, y + dy]);
                let [a, b, c, d] = points;
                let left = reference_pixels(w, h, [a, b, c]);
                let right = reference_pixels(w, h, [a, c, d]);
                let expected: Vec<_> =
                    left.iter().zip(right).map(|(l, r)| l.is_some() as usize + r.is_some() as usize).collect();
                let mut actual = vec![0; w * h];
                assert!(scan.runs([0, 0, w, h], &points, &outline, |y, x0, x1, count| {
                    actual[y * w + x0..y * w + x1].fill(count);
                }));
                assert_eq!(actual, expected, "{dx}, {dy}");
            }
        }
    }

    #[test]
    fn near_center_scan_falls_back_before_drawing_when_products_are_uncertain() {
        let unit = 1.0 / (1u64 << 32) as f64;
        let mut scan = Scan::default();
        for [x, y] in [[4.53125, 5.5], [4.5, 5.5 + unit / 2.0], [512.5, 513.5], [f64::NAN, 3.5]] {
            let points = [[0.5, 0.5 + unit], [4.5, 0.5 + unit], [x, y + unit]];
            assert!(!scan.runs([0, 0, 8, 8], &points, &[[0, 1], [1, 2], [2, 0]], |_, _, _, _| panic!()));
        }
    }

    #[test]
    fn quad_chains_match_the_general_scan_across_clips_and_ties() {
        let mut scan = Scan::default();
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        let clip = [1, 1, 8, 8];
        // All vertical orderings, including horizontal edges and switches on
        // clipped rows. The x coordinates allow the chains to cross.
        let ys = [-1., 0.5, 1.5, 2., 4.5, 6., 7.5, 9.];
        for code in 0..8usize.pow(4) {
            let points = std::array::from_fn::<_, 4, _>(|i| [[2.5, 9., 5.5, 0.][i], ys[(code >> (3 * i)) & 7]]);
            for mut edges in [[[0, 1], [1, 2], [2, 3], [3, 0]], [[1, 0], [2, 1], [3, 2], [0, 3]]] {
                actual.clear();
                expected.clear();
                assert!(scan.runs(clip, &points, &edges, |y, l, r, n| actual.push((y, l, r, n))));
                // Keep the same directed edges but bypass the ordered-quad path.
                edges.swap(1, 2);
                assert!(scan.runs(clip, &points, &edges, |y, l, r, n| expected.push((y, l, r, n))));
                assert_eq!(actual, expected, "{points:?} {edges:?}");
            }
        }
    }

    #[test]
    fn scan_groups_coincident_cuts_by_column_before_changing_coverage() {
        // Two adjacent rectangles and one overlapping both. The opposite
        // edges at x=6 cancel. Clipping merges the other cuts at each end.
        let mut points = Vec::new();
        let mut outline = Vec::new();
        for (left, right) in [(0., 6.), (6., 12.), (2., 10.)] {
            let i = points.len() as u32;
            points.extend([[left, 0.], [right, 0.], [right, 1.], [left, 1.]]);
            outline.extend([[i, i + 1], [i + 1, i + 2], [i + 2, i + 3], [i + 3, i]]);
        }
        let mut runs = Vec::new();
        assert!(Scan::default().runs([3, 0, 9, 1], &points, &outline, |y, left, right, count| {
            runs.push((y, left, right, count));
        }));
        assert_eq!(runs, [(0, 3, 9, 2)]);
    }

    #[test]
    fn scan_batches_track_crossings_expirations_and_gaps() {
        // Two strips cross while all four edges stay active. A third starts
        // as the first ends, then the last rectangle follows a gap.
        let strips = [(0, 6, 0, 1), (0, 7, 6, -1), (6, 8, 7, 0), (10, 12, 3, 0)];
        let mut points = Vec::new();
        let mut outline = Vec::new();
        for (top, bottom, x, slope) in strips {
            let x1 = (x + slope * (bottom - top)) as f64;
            let (x, top, bottom) = (x as f64, top as f64, bottom as f64);
            let i = points.len() as u32;
            points.extend([[x, top], [x + 3., top], [x1 + 3., bottom], [x1, bottom]]);
            outline.extend([[i, i + 1], [i + 1, i + 2], [i + 2, i + 3], [i + 3, i]]);
        }
        let mut pixels = [[0; 10]; 12];
        assert!(Scan::default().runs([0, 0, 10, 12], &points, &outline, |y, left, right, count| {
            pixels[y][left..right].fill(count);
        }));
        for (y, row) in pixels.iter().enumerate() {
            let y = y as i32;
            for (x, &count) in row.iter().enumerate() {
                let expected = strips
                    .iter()
                    .filter(|&&(top, bottom, start, slope)| {
                        let left = start + slope * (y - top) + slope.min(0);
                        (top..bottom).contains(&y) && (left..left + 3).contains(&(x as i32))
                    })
                    .count();
                assert_eq!(count, expected, "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn gl_line_respects_target_clip() {
        let clip = [4, 5, 12, 11];
        let segments = [
            // x-major crossing left, top, right, and bottom of clip
            ([0.5, 4.2], [15.5, 11.8]),
            ([15.5, 6.3], [0.5, 9.7]),
            // y-major crossing top, left, bottom, and right of clip
            ([3.4, 0.5], [12.6, 15.5]),
            ([10.2, 15.5], [5.8, 0.5]),
        ];
        for (a, b) in segments {
            let mut full = Target::new(16, 16);
            line(&mut full, &|_, _| true, a, b, [0; 2], &mut |dist, t| Some([t as f32, 1.0 - dist as f32, 0.5, 0.75]));
            let mut clipped = Target::new(16, 16);
            clipped.clip = clip;
            line(&mut clipped, &|_, _| true, a, b, [0; 2], &mut |dist, t| {
                Some([t as f32, 1.0 - dist as f32, 0.5, 0.75])
            });
            for y in 0..16 {
                for x in 0..16 {
                    let inside = x >= clip[0] && x < clip[2] && y >= clip[1] && y < clip[3];
                    let expected = if inside { full.px[y * 16 + x] } else { [0, 0, 0, 0] };
                    assert_eq!(clipped.px[y * 16 + x], expected, "segment {a:?}->{b:?} at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn solid_outline_coverage_matches_gl_lines_near_clip_edges() {
        let clip = [2, 2, 10, 10];
        let color = [1.0, 0.0, 1.0, 1.0];
        let outline = super::super::line_segment::Blender::new(color);
        for x_major in [true, false] {
            let xy = |i, j| if x_major { [i, j] } else { [j, i] };
            for minor in [0.0, 2.0, 2.0f64.next_up(), 2.125, 2.5, 3.0, 9.5, 9.75, 10.0, 10.0f64.next_up(), 11.0] {
                for scroll in [[0, 0], [8, 8], [-8, -8], [37, -19]] {
                    let a = xy(-2.0, minor);
                    let b = xy(14.0, minor);
                    let mut t = Target::new(12, 12);
                    let mut reference = Target::new(12, 12);
                    reference.clip = clip;
                    super::scan::line_solid(&mut t, clip, &|_, _, _, _| true, a, b, scroll, &outline);
                    line(&mut reference, &|_, _| true, a, b, scroll, &mut |dist, _| {
                        let alpha = 1.0 - smoothstep(0.0, 1.0, dist as f32);
                        Some(color.map(|c| c * alpha))
                    });
                    assert_eq!(t.px, reference.px, "segment {a:?} to {b:?}, scroll {scroll:?}");
                }
            }
        }
    }

    #[test]
    fn solid_ring_closes_once_and_checks_visibility_on_every_edge() {
        let color = [1., 0., 1., 1.];
        let blender = super::super::line_segment::Blender::new(color);
        let ring = [[1., 1.], [9., 5.], [5., 9.], [1., 1.]];
        let clip = [0, 0, 10, 10];
        let accepted = |x: usize, y: usize| x != 4 && y != 6;
        for scroll in [[0, 0], [-5, 7]] {
            let make_target = || {
                let mut t = Target::new(10, 10);
                t.occ = (0..100).map(|i| u8::from(i % 3 == 0)).collect();
                t.cull = true;
                t
            };
            let mut reference = make_target();
            for &[a, b] in ring.array_windows::<2>() {
                line(&mut reference, &accepted, a, b, scroll, &mut |dist, _| {
                    let alpha = 1.0 - smoothstep(0.0, 1.0, dist as f32);
                    Some(color.map(|c| c * alpha))
                });
            }
            for (points, open) in [(&ring[..3], true), (&ring[..], false)] {
                let mut actual = make_target();
                solid_ring(&mut actual, clip, points, open, scroll, &blender, |t, i, x, y| {
                    t.visible(i) && accepted(x, y)
                });
                assert_eq!(actual.px, reference.px, "open {open}, scroll {scroll:?}");
            }
        }
    }

    #[test]
    fn pan_keeps_outline_ties_on_the_same_side() {
        // At x=49.5 the minor coordinate advances by exactly 27. Rounding
        // after translation can turn y=31 into 31.000000000000004.
        for solid in [false, true] {
            let draw = |dy: i32| {
                let mut t = Target::new(80, 112);
                let a = [0., 64. - dy as f64];
                let b = [77., 106. - dy as f64];
                let scroll = [0, dy];
                if solid {
                    let blender = super::super::line_segment::Blender::new([1.; 4]);
                    super::scan::line_solid(&mut t, [0, 0, 80, 112], &|_, _, _, _| true, a, b, scroll, &blender);
                } else {
                    line(&mut t, &|_, _| true, a, b, scroll, &mut |_, _| Some([1.; 4]));
                }
                t.px
            };
            let original = draw(0);
            let moved = draw(60);
            assert_ne!(original[90 * 80 + 49][3], 0);
            assert!(original.data[60 * 80..] == moved.data[..52 * 80]);
        }
    }

    #[test]
    fn gl_line_integer_coordinate_uses_diamond_exit_tie_breaker() {
        // Exact integer vertical line at x = 4.0 hits column 3 (right boundary of pixel 3, included)
        // and leaves column 4 (left boundary of pixel 4, excluded) untouched.
        let mut t = Target::new(8, 8);
        line(&mut t, &|_, _| true, [4.0, 1.0], [4.0, 7.0], [0; 2], &mut |dist, _| {
            assert!((dist - 0.5).abs() < 1e-9);
            Some([1.0, 1.0, 1.0, 1.0])
        });
        for y in 1..7 {
            assert_eq!(t.px[y * 8 + 3], [255, 255, 255, 255], "row {y} col 3");
            assert_eq!(t.px[y * 8 + 4], [0, 0, 0, 0], "row {y} col 4");
        }
    }

    #[test]
    fn composite_respects_clip_and_occlusion() {
        use LayerBlend::*;
        let backdrop = [41, 72, 94, 120];
        let mut layer = Target::new(9, 4);
        for (i, pixel) in layer.px.iter_mut().enumerate() {
            *pixel = [3 * i as u8, 80, 20, 128];
        }
        let modes = [Normal, PlusLighter, Screen, Multiply, Overlay, HardLight, Difference, Exclusion, Darken, Lighten];
        for mode in modes {
            let mut full = Target::cleared(layer.w, layer.h, backdrop);
            full.composite(&layer, 0.5, mode);
            assert!(full.px.iter().all(|p| p[3] > backdrop[3]), "{mode:?}");

            // Each clipped row has four SIMD lanes and three scalar pixels, with occlusion in both.
            let mut clipped = Target::cleared(layer.w, layer.h, backdrop);
            clipped.clip = [1, 1, 8, 3];
            clipped.cull = true;
            clipped.layer = 1;
            clipped.occ = (0..layer.px.len()).map(|i| (i % 4) as u8).collect();
            clipped.composite(&layer, 0.5, mode);
            for (i, &pixel) in clipped.px.iter().enumerate() {
                let (x, y) = (i % layer.w, i / layer.w);
                let visible = (1..8).contains(&x) && (1..3).contains(&y) && clipped.occ[i] <= clipped.layer;
                let expected = if visible { full.px[i] } else { backdrop };
                assert_eq!(pixel, expected, "{mode:?} at ({x}, {y})");
            }
        }
    }

    #[test]
    fn zero_effective_alpha_preserves_the_backdrop() {
        use LayerBlend::*;
        let backdrop = [41, 72, 94, 120];
        for mode in [SoftLight, ColorDodge, ColorBurn, Hue, Saturation, Color, Luminosity] {
            for (pixel, opacity) in [([30, 20, 10, 64], 0.0), ([1, 0, 0, 1], f32::from_bits(1))] {
                let mut dst = Target::cleared(1, 1, backdrop);
                dst.composite(&Target::cleared(1, 1, pixel), opacity, mode);
                assert_eq!(dst.px[0], backdrop, "{mode:?} at {opacity}");
            }
        }
    }

    #[cfg(feature = "render-tests")]
    #[test]
    fn inspector_clips_masks_and_saturates() {
        let mask = Mask::from_quad(4, 2, [[0., 0.], [2., 0.], [2., 2.], [0., 2.]]);
        let mut t = Target::inspector(4, 2);
        let tri = [[-2., -2.], [9., -2.], [-2., 9.]];
        for count in 1..=10 {
            t.count_triangle(&mask, tri);
            let level = ((count + 1) * 32).min(255) as u8;
            for row in t.px.as_chunks::<4>().0 {
                assert_eq!(&row[..2], &[[level, level, level, 255]; 2]);
                assert_eq!(&row[2..], &[[32, 32, 32, 255]; 2]);
            }
        }
    }

    #[test]
    fn has_pixel_inside_matches_pixels() {
        let (w, h) = (40, 30);
        let read =
            |m: &Mask, [x0, y0, x1, y1]: [usize; 4]| (y0..y1.min(h)).any(|y| (x0..x1.min(w)).any(|x| m.get(x, y)));
        let quad = |c: [f64; 2], r: f64, a: f64| {
            [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
                .map(|[x, y]| [c[0] + r * (a.cos() * x - a.sin() * y), c[1] + r * (a.sin() * x + a.cos() * y)])
        };
        let mut masks = vec![
            Mask::from_quad(w, h, quad([10.0, 10.0], 4.0, 0.0)),
            Mask::from_quad(w, h, quad([30.0, 20.0], 6.0, 0.4)),
            Mask::from_quad(w, h, quad([-3.0, 15.0], 4.0, 0.7)),
        ];
        let mut holed = Mask::from_quad(w, h, quad([20.0, 15.0], 9.0, 0.3));
        holed.subtract(&Mask::from_quad(w, h, quad([20.0, 15.0], 5.0, 0.0)));
        masks.push(holed);
        let owners = (0..w * h).map(|p| if p % w < 9 { u32::MAX } else { (p % w >= 25) as u32 });
        masks.extend(Mask::from_owners(w, h, 3, owners));
        let areas = [[0, 0, 40, 30], [4, 4, 36, 26], [17, 12, 23, 18], [0, 0, 8, 30], [35, 25, 99, 99], [7, 7, 7, 20]];
        for (i, m) in masks.iter().enumerate() {
            for a in areas {
                assert_eq!(m.has_pixel_inside(a), read(m, a), "mask {i}, {a:?}");
            }
        }
    }

    #[test]
    fn unpremultiply_preserves_empty_and_opaque_pixels_and_handles_tails() {
        // One varying alpha per block, at every possible position and tail length.
        for slot in 0..16 {
            let mut t = Target::new(16 * 256 + slot, 1);
            let (blocks, tail) = t.px.as_chunks_mut::<16>();
            for (a, block) in blocks.iter_mut().enumerate() {
                for (i, p) in block.iter_mut().enumerate() {
                    *p = [17, 83, 255, if i % 2 == 0 { 255 } else { 0 }];
                }
                block[slot][3] = a as u8;
            }
            tail.fill([7, 37, 99, 128]);
            let mut expected = t.px.clone();
            unpremultiply(&mut expected);
            assert_eq!(t.into_unpremultiplied(), expected.data.into_flattened());
        }
    }

    #[test]
    fn unpremultiply_uniform_blocks_preserve_single_channel_differences() {
        for a in 1..255 {
            let mut pixels = [[11, 23, 31, a]; 16 * 5];
            for channel in 0..4 {
                pixels[16 * (channel + 1) + 15 - channel][channel] ^= 1;
            }
            let mut expected = pixels;
            unpremultiply(&mut expected);
            unpremultiply_slice(&mut pixels);
            assert_eq!(pixels, expected, "alpha {a}");
        }
    }

    #[test]
    fn unpremultiply_matches_scalar_for_every_partial_alpha_mask() {
        for mask in 0..=u16::MAX {
            let mut pixels = std::array::from_fn::<_, 16, _>(|i| {
                let a = if mask & (1 << i) != 0 {
                    33 + i as u8 * 13
                } else if i & 1 == 0 {
                    0
                } else {
                    255
                };
                [i as u8, 80, 175, a]
            });
            let mut expected = pixels;
            unpremultiply(&mut expected);
            unpremultiply_slice(&mut pixels);
            assert_eq!(pixels, expected, "mask {mask:#06x}");
        }
    }

    #[test]
    fn projected_masks_preserve_coverage_when_a_row_splits() {
        let (w, h) = (32, 4);
        let mut owners = (0..w * h)
            .map(|p| match p % w {
                0..=8 => 0,
                12..=28 => 1,
                _ => u32::MAX,
            })
            .collect::<Vec<_>>();
        for (count, split) in [(3, false), (w, false), (3, true)] {
            if split {
                // Same tile on both sides of a gap, after two complete rows.
                owners[2 * w + 24] = 0;
            }
            let masks = Mask::from_owners(w, h, count, owners.iter().copied());
            for (id, mask) in masks.iter().enumerate() {
                for y in 0..h {
                    let clipped = mask.clip_run(y, 3, 27);
                    assert_eq!(clipped.is_some(), count < w && !split);
                    for x in 0..w {
                        let covered = owners[y * w + x] == id as u32;
                        assert_eq!(mask.get(x, y), covered);
                        if let Some(run) = &clipped {
                            assert_eq!(run.contains(&x), covered && (3..27).contains(&x));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn round_matches_std() {
        // A sweep of the blend's range, a few ulps around every tie and integer, non-finite values.
        let near =
            (0..=512).flat_map(|k| (k as f32 * 0.5).to_bits().saturating_sub(4)..=(k as f32 * 0.5).to_bits() + 4);
        let sweep = (0..=256.0f32.to_bits()).step_by(4099);
        for bits in near.chain(sweep).chain([f32::INFINITY.to_bits(), f32::NAN.to_bits()]) {
            for x in [f32::from_bits(bits), -f32::from_bits(bits)] {
                assert_eq!(round(x).to_bits(), x.round().to_bits(), "{x}");
            }
        }
        for c in 0..=255u32 {
            for a in 0..=255u32 {
                assert_eq!((c * a + 127) / 255, (c as f64 * a as f64 / 255.0).round() as u32);
            }
        }
    }

    // Brute-force oracle: test every pixel, with no scanline bounds or incremental edges.
    // Keep weights as bits so changing interpolation arithmetic cannot hide behind tolerances.
    fn reference_pixels(w: usize, h: usize, p: [[f64; 2]; 3]) -> Vec<Option<[u64; 3]>> {
        let mut out = vec![None; w * h];
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[1][1] - p[0][1]) * (p[2][0] - p[0][0]);
        if area == 0.0 || !area.is_finite() {
            return out;
        }
        let flip = area < 0.0;
        let p = if flip { [p[0], p[2], p[1]] } else { p };
        for y in 0..h {
            for x in 0..w {
                let center = [x as f64 + 0.5, y as f64 + 0.5];
                if (0..2).any(|k| {
                    center[k] < p.iter().map(|v| v[k]).fold(f64::INFINITY, f64::min)
                        || center[k] > p.iter().map(|v| v[k]).fold(f64::NEG_INFINITY, f64::max)
                }) {
                    continue;
                }
                let mut weights = [0.0; 3];
                let mut inside = true;
                for i in 0..3 {
                    let (a, b) = (p[(i + 1) % 3], p[(i + 2) % 3]);
                    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                    let include = dy < 0.0 || (dy == 0.0 && dx < 0.0);
                    let (base, dx, dy, sign) =
                        if (b[0], b[1]) < (a[0], a[1]) { (b, -dx, -dy, -1.0) } else { (a, dx, dy, 1.0) };
                    let e = sign * (dx * (center[1] - base[1]) - dy * (center[0] - base[0]));
                    if e < 0.0 || (e == 0.0 && !include) {
                        inside = false;
                        break;
                    }
                    weights[i] = e / area.abs();
                }
                if inside {
                    if flip {
                        weights.swap(1, 2);
                    }
                    out[y * w + x] = Some(weights.map(f64::to_bits));
                }
            }
        }
        out
    }

    #[test]
    fn compact_masks_preserve_quad_coverage_and_subtracted_holes() {
        let (w, h) = (64, 32);
        let coverage = |q: [[f64; 2]; 4]| {
            let a = reference_pixels(w, h, [q[0], q[1], q[2]]);
            let b = reference_pixels(w, h, [q[0], q[2], q[3]]);
            a.iter().zip(b).map(|(a, b)| a.is_some() || b.is_some()).collect::<Vec<_>>()
        };
        let quads = [
            [[0.5, 0.5], [16.5, 0.5], [16.5, 16.5], [0.5, 16.5]],
            [[65.25, 33.75], [-5.5, 33.75], [-5.5, -5.5], [65.25, -5.5]],
            [[-10.2, 4.4], [40.3, -20.1], [80.9, 30.7], [25.7, 60.2]],
            [[20.5, -5.0], [20.5, -5.0], [20.5, 40.0], [20.5, 40.0]],
        ];
        for q in quads {
            let mask = Mask::from_quad(w, h, q);
            let expected = coverage(q);
            for y in 0..h {
                for x in 0..w {
                    assert_eq!(mask.get(x, y), expected[y * w + x], "quad {q:?}, {x},{y}");
                }
            }
        }
        let base = [[-1.0, -1.0], [65.0, -1.0], [65.0, 33.0], [-1.0, 33.0]];
        let holes = [[[16.5, 8.5], [48.5, 8.5], [48.5, 24.5], [16.5, 24.5]], quads[2]];
        let mut mask = Mask::from_quad(w, h, base);
        let mut expected = coverage(base);
        for q in holes {
            mask.subtract(&Mask::from_quad(w, h, q));
            for (b, hole) in expected.iter_mut().zip(coverage(q)) {
                *b &= !hole;
            }
            for y in 0..h {
                for x in 0..w {
                    assert_eq!(mask.get(x, y), expected[y * w + x]);
                }
            }
        }
    }

    #[test]
    fn scanline_width_and_row_batch_boundaries() {
        let (w, h) = (16, 70);
        for width in 1..=9 {
            let right = 2.5 + f64::from(width - 1);
            let p = [[2.5, -0.5], [right, 65.5], [2.25, 70.5]];
            for triangle in [p, [p[0], p[2], p[1]]] {
                let expected = reference_pixels(w, h, triangle);
                let mut actual = vec![None; w * h];
                for_each_pixel(w, h, triangle, |x, y, b| {
                    assert!(actual[y * w + x].is_none());
                    actual[y * w + x] = Some(b.map(f64::to_bits));
                });
                assert_eq!(actual, expected, "width {width}");
            }
        }
    }

    #[test]
    fn scanlines_preserve_coverage_and_weight_bits() {
        let (w, h) = (64, 32);
        let check = |p| {
            let mut actual = vec![None; w * h];
            for_each_pixel(w, h, p, |x, y, b| {
                assert!(actual[y * w + x].is_none());
                actual[y * w + x] = Some(b.map(f64::to_bits));
            });
            assert_eq!(actual, reference_pixels(w, h, p), "triangle {p:?}");
        };
        let triangles = [
            [[0.5, 0.5], [63.5, 31.5], [63.5, 31.50000000001]],
            [[-100.0, -100.0], [300.0, 32.5], [0.5, 32.5]],
            [[0.5, 0.5], [63.5, 0.5], [0.5, 31.5]],
            [[0.0, 0.0], [0.0, 32.0], [0.0, 16.0]],
            [[-1e150, -1e150], [1e150, 1e150], [1e150, -1e150]],
            [[0.0, 0.0], [1e200, 1e200], [0.0, 1e200]],
        ];
        for p in triangles {
            check(p);
            check([p[0], p[2], p[1]]);
        }
        // Deterministic fractional and half-pixel coordinates exercise clipped triangles,
        // both windings, thin slivers, horizontal edges, and exact boundary ties.
        let mut seed = 0x12345678u32;
        for i in 0..2000 {
            let p = std::array::from_fn(|_| {
                std::array::from_fn(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    if i % 2 == 0 { (seed % 256) as f64 - 64.5 } else { seed as f64 / u32::MAX as f64 * 256.0 - 64.0 }
                })
            });
            check(p);
        }
    }

    #[test]
    fn shared_edge_no_overlap_no_gap() {
        // Two triangles sharing a diagonal must cover each pixel of the square exactly once.
        let (w, h) = (16, 16);
        let mut count = vec![0u8; w * h];
        let q = [[1.3, 2.1], [13.7, 1.9], [14.2, 12.6], [0.8, 13.3]];
        for tri in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
            for_each_pixel(w, h, tri, |x, y, _| count[y * w + x] += 1);
        }
        assert!(count.iter().all(|&c| c <= 1));
        assert!(count.iter().filter(|&&c| c == 1).count() > 100);
    }

    #[test]
    fn opaque_pixel_matches_blend_over_any_pixel() {
        for c in [[0.2, 0.4, 0.6, 1.0], [1.3, -0.1, 0.5, 1.0], [0.0, 0.0, 0.0, 1.5]] {
            let px = opaque_pixel(c).unwrap();
            for d in [[0u8; 4], [255; 4], [17, 99, 200, 128]] {
                let mut t = Target::new(1, 1);
                t.px[0] = d;
                t.blend(0, c);
                assert_eq!(t.px[0], px);
            }
        }
        assert!(opaque_pixel([1.0, 1.0, 1.0, 0.99]).is_none());
    }

    #[test]
    fn solid_spans_keep_neighbors_and_match_slice_fill() {
        for offset in 0..4 {
            for len in 0..=65 {
                let mut actual = [[4, 5, 6, 255]; 70];
                let mut expected = actual;
                let range = offset..offset + len;
                let px = [13, 59, 157, 255];
                expected[range.clone()].fill(px);
                fill_solid(&mut actual[range], px);
                assert_eq!(actual, expected, "{offset} + {len}");
            }
        }
    }

    #[test]
    fn replace_run_matches_blend_without_changing_depth() {
        for cull in [false, true] {
            let mut t = Target::new(8, 1);
            t.layer = 2;
            t.cull = cull;
            t.occ = vec![0, 3, 1, 2, 5, 2, 0, 9].into();
            t.opaque = BitSet::zeroed(8);
            let c = [0.125, 0.75, 0.5, 1.0];
            let mut expected = t.px.clone();
            for i in 1..7 {
                if t.visible(i) {
                    expected[i] = blend_pixel(expected[i], c);
                }
            }
            t.replace_run(1..7, opaque_pixel(c).unwrap());
            assert_eq!(t.px, expected);
            assert_eq!(t.occ.data, [0, 3, 1, 2, 5, 2, 0, 9]);
            assert!(!t.opaque.any());
        }
    }

    #[test]
    fn hidden_clip_respects_depth_ties_and_single_pixel_holes() {
        let mut target = Target::new(43, 7);
        let clip = [2, 1, 41, 6];
        target.occ = vec![0; 43 * 7].into();
        for y in 1..6 {
            target.occ[y * 43 + 2..y * 43 + 41].fill(255);
        }
        target.layer = 255;
        assert!(target.clip_hidden(clip, true));
        assert!(!target.clip_hidden(clip, false));
        target.layer = 254;
        assert!(!target.clip_hidden(clip, false));
        target.cull = true;
        assert!(target.clip_hidden(clip, false));
        // Both full SIMD chunks, their scalar tail, and every row.
        for y in 1..6 {
            for x in 2..41 {
                let i = y * 43 + x;
                target.occ[i] = 254;
                assert!(!target.clip_hidden(clip, false));
                assert!(target.clip_hidden(clip, true));
                target.occ[i] = 253;
                assert!(!target.clip_hidden(clip, true));
                target.occ[i] = 255;
            }
        }
    }

    #[test]
    fn cover_run_matches_cover_pixel() {
        for (cull, occ, opaque) in [(false, false, false), (true, true, true), (false, true, true)] {
            let mut a = Target::new(8, 1);
            if occ {
                a.occ = vec![0, 3, 1, 2, 5, 2, 0, 9].into();
            }
            if opaque {
                a.opaque = BitSet::zeroed(8);
            }
            a.cull = cull;
            a.layer = 2;
            let mut b = Target { px: a.px.clone(), opaque: a.opaque.clone(), occ: a.occ.clone(), ..Target::new(8, 1) };
            b.cull = cull;
            b.layer = 2;
            for i in 1..7 {
                a.cover_pixel(i, [1, 2, 3, 255]);
            }
            b.cover_run(1..7, [1, 2, 3, 255]);
            assert_eq!((a.px, a.occ, a.opaque), (b.px, b.occ, b.opaque));
        }
    }

    #[test]
    fn runs_match_pixels() {
        let p = [[3.2, 1.7], [60.9, 9.4], [20.5, 50.5]];
        let mut a = Vec::new();
        for_each_pixel(64, 64, p, |x, y, _| a.push((x, y)));
        let mut b = Vec::new();
        for_each_run(64, 64, p, |y, x0, x1| b.extend((x0..x1).map(|x| (x, y))));
        assert_eq!(a, b);
    }

    #[test]
    fn blend_over() {
        let mut t = Target::new(1, 1);
        t.blend(0, [0.5, 0.0, 0.0, 0.5]);
        assert_eq!(t.px[0], [128, 0, 0, 128]);
        assert_eq!(t.into_unpremultiplied(), vec![255, 0, 0, 128]);
    }
}
