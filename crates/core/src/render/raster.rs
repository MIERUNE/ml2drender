//! A tiny software stand-in for the GL pipeline MapLibre uses: aliased triangle and
//! line rasterization at pixel centers, linear varyings, and premultiplied "over"
//! blending into an 8-bit framebuffer. Anti-aliasing comes from the emulated shaders,
//! exactly as in MapLibre (which renders without MSAA).

use std::ops::Range;
use std::sync::Arc;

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

/// Row-major RGBA8 framebuffer, top row first. Only the active clip is drawable
/// and premultiplied. Pixels outside it may already contain straight RGBA.
pub struct Target {
    #[cfg(feature = "render-tests")]
    pub(crate) overdraw: bool,
    pub w: usize,
    pub h: usize,
    pub px: Vec<[u8; 4]>,
    /// When non-empty, pixels written by MapLibre's opaque pass (opaque backgrounds and fill
    /// interiors), which depth-test-free layers drawn later (heatmaps) end up on top of.
    pub opaque: BitSet,
    /// When non-empty, the topmost opaque-pass layer (`layer` value, 0 = none) of each pixel,
    /// standing in for the depth buffer: layers below it skip the pixel, which it overwrites.
    pub occ: Vec<u8>,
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

impl Target {
    pub fn new(w: usize, h: usize) -> Target {
        Self::cleared(w, h, [0; 4])
    }

    pub fn cleared(w: usize, h: usize, pixel: [u8; 4]) -> Target {
        Self::from_pixels(w, h, vec![pixel; w * h])
    }

    pub(crate) fn from_pixels(w: usize, h: usize, px: Vec<[u8; 4]>) -> Target {
        debug_assert_eq!(px.len(), w * h);
        let memo = ([0; 4], [0; 4], blend_pixel([0; 4], [0.0; 4]));
        Target {
            #[cfg(feature = "render-tests")]
            overdraw: false,
            w,
            h,
            px,
            opaque: BitSet::default(),
            occ: Vec::new(),
            layer: 0,
            cull: false,
            clip: [0, 0, w, h],
            memo,
        }
    }

    #[inline]
    pub(super) fn counting_fragments(&self) -> bool {
        #[cfg(feature = "render-tests")]
        {
            self.overdraw
        }
        #[cfg(not(feature = "render-tests"))]
        {
            false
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
    pub(super) fn blend_run(&mut self, mask: Option<&Mask>, y: usize, xs: Range<usize>, color: Rgba, count: usize) {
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
                any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    target_arch = "x86_64",
                    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                ) => {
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
                any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    target_arch = "x86_64",
                    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                ) => {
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
            pixels.fill(px);
        }
    }

    /// `cover_pixel` of every pixel in `range`.
    pub fn cover_run(&mut self, range: std::ops::Range<usize>, px: [u8; 4]) {
        let layer = self.layer;
        let pixels = &mut self.px[range.clone()];
        if !self.cull {
            pixels.fill(px);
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
            any(
                all(target_arch = "wasm32", target_feature = "simd128"),
                target_arch = "x86_64",
                all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
            ) => {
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
            debug_assert!(self.px.iter().all(|p| p[3] == 255));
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

    pub fn into_unpremultiplied(mut self) -> Vec<u8> {
        unpremultiply_slice(&mut self.px);
        // A pixel array and its flattened bytes have the same layout. Reuse the framebuffer
        // allocation for the returned image instead of holding both full-size buffers.
        self.px.into_flattened()
    }
}

/// Match readPixels in the render-test harness, including Uint8Array truncation.
fn unpremultiply_slice(pixels: &mut [[u8; 4]]) {
    cfg_select! {
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            target_arch = "x86_64",
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
        ) => {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                super::simd::unpremultiply(simd, pixels));
        }
        _ => unpremultiply(pixels),
    }
}

// Round the 16.16 scale up so exact integer quotients stay integral.
// Some alpha values round down in the original floating-point calculation.
// Use zero as a sentinel for those rows and retain the original operation.
static SCALE: [u32; 256] = {
    let mut table = [0; 256];
    let mut a = 1u32;
    while a < 255 {
        let scale = (255u32 << 16).div_ceil(a);
        let mut c = 0;
        while c < 256 && (c * scale) >> 16 == (c as f64 / (a as f64 / 255.0)) as u32 {
            c += 1;
        }
        if c == 256 {
            table[a as usize] = scale;
        }
        a += 1;
    }
    table
};

#[test]
fn unpremultiply_matches_all_channel_alpha_pairs() {
    for a in 0..=255u8 {
        let mut pixels = std::array::from_fn::<_, 256, _>(|c| [c as u8, c as u8, c as u8, a]);
        unpremultiply(&mut pixels);
        for (c, pixel) in pixels.into_iter().enumerate() {
            let v = if a == 0 || a == 255 { c as u8 } else { (c as f64 / (a as f64 / 255.0)) as u32 as u8 };
            assert_eq!(pixel, [v, v, v, a]);
        }
    }
}

pub(super) fn unpremultiply(pixels: &mut [[u8; 4]]) {
    for p in pixels {
        if p[3] == 255 || p[3] == 0 {
            continue;
        }
        let scale = SCALE[p[3] as usize];
        if scale != 0 {
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * scale) >> 16) as u8;
            }
            continue;
        }
        let a = p[3] as f64 / 255.0;
        for c in &mut p[..3] {
            *c = (*c as f64 / a) as u32 as u8;
        }
    }
}

/// `gl.blendFunc(ONE, ONE_MINUS_SRC_ALPHA)` of `c` over the unorm8 pixel `d`.
#[inline]
pub fn blend_pixel(d: [u8; 4], c: Rgba) -> [u8; 4] {
    cfg_select! {
        any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            target_arch = "x86_64",
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
        ) => {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => super::simd::blend_pixel(simd, d, c))
        }
        _ => {
            let mut d = d;
            let inv = 1.0 - c[3].clamp(0.0, 1.0);
            let opaque = c[3] >= 1.0;
            for k in 0..4 {
                let v = if opaque { c[k].clamp(0.0, 1.0) * 255.0 } else { c[k].clamp(0.0, 1.0) * 255.0 + d[k] as f32 * inv };
                d[k] = round(v).clamp(0.0, 255.0) as u8;
            }
            d
        }
    }
}

/// What `Target::blend` writes for a color of alpha 1 (or more), whatever the pixel held: its
/// destination term is multiplied by 0, so blending it is a plain store.
pub fn opaque_pixel(c: Rgba) -> Option<[u8; 4]> {
    if !(c[3] >= 1.0) {
        return None;
    }
    Some(blend_pixel([0; 4], c))
}

/// `f32::round` (half away from zero) built from `trunc`, which WASM has natively: the libm
/// call costs more than the blend and keeps the four channels from vectorizing.
#[inline]
pub fn round(x: f32) -> f32 {
    let t = x.trunc();
    // `x - t` is exact.
    if (x - t).abs() >= 0.5 { t + 1.0f32.copysign(x) } else { t }
}

/// `*-layer-blend`: how a layer drawn offscreen composites into the map (GL JS's
/// `draw_layer_composite.ts` and `layer_composite.fragment.glsl`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayerBlend {
    Normal,
    PlusLighter,
    Screen,
    Multiply,
    Overlay,
    HardLight,
    Difference,
    Exclusion,
    Darken,
    Lighten,
    SoftLight,
    ColorDodge,
    ColorBurn,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl LayerBlend {
    pub fn parse(s: &str) -> Option<LayerBlend> {
        use LayerBlend::*;
        Some(match s {
            "normal" => Normal,
            "plus-lighter" => PlusLighter,
            "screen" => Screen,
            "multiply" => Multiply,
            "overlay" => Overlay,
            "hard-light" => HardLight,
            "difference" => Difference,
            "exclusion" => Exclusion,
            "darken" => Darken,
            "lighten" => Lighten,
            "soft-light" => SoftLight,
            "color-dodge" => ColorDodge,
            "color-burn" => ColorBurn,
            "hue" => Hue,
            "saturation" => Saturation,
            "color" => Color,
            "luminosity" => Luminosity,
            _ => return None,
        })
    }

    /// Whether the mode is evaluated in the shader from a copy of the backdrop (no fixed-function
    /// blend function expresses it). GL JS ends the opaque pass below the first such layer.
    pub fn in_shader(self) -> bool {
        !matches!(self, LayerBlend::Normal | LayerBlend::PlusLighter | LayerBlend::Screen)
    }

    /// The composite of premultiplied `s` (the layer) over premultiplied `d` (the backdrop).
    fn apply(self, s: Rgba, d: Rgba) -> Rgba {
        use LayerBlend::*;
        let (sa, da) = (s[3], d[3]);
        let (inv_sa, inv_da) = (1.0 - sa, 1.0 - da);
        let per = |f: &dyn Fn(f32, f32) -> f32| [f(s[0], d[0]), f(s[1], d[1]), f(s[2], d[2]), sa + da * inv_sa];
        // The modes defined on non-premultiplied colors.
        let unpremultiplied = |f: &dyn Fn([f32; 3], [f32; 3]) -> [f32; 3]| {
            let cs = [s[0] / sa, s[1] / sa, s[2] / sa];
            let cb = if da > 0.0 { [d[0] / da, d[1] / da, d[2] / da] } else { [0.0; 3] };
            let b = f(cs, cb);
            let co = |k: usize| inv_da * s[k] + inv_sa * d[k] + sa * da * b[k];
            [co(0), co(1), co(2), sa + da * inv_sa]
        };
        let sep = |f: fn(f32, f32) -> f32| move |cs: [f32; 3], cb: [f32; 3]| [0, 1, 2].map(|k| f(cs[k], cb[k]));
        match self {
            // `gl.blendFunc(ONE, ONE_MINUS_SRC_ALPHA)`, `(ONE, ONE)` and `(ONE, ONE_MINUS_SRC_COLOR)`.
            Normal => [0, 1, 2, 3].map(|k| s[k] + d[k] * inv_sa),
            PlusLighter => [0, 1, 2, 3].map(|k| s[k] + d[k]),
            Screen => [0, 1, 2, 3].map(|k| s[k] + d[k] * (1.0 - s[k])),
            Multiply => per(&|s, d| inv_da * s + inv_sa * d + s * d),
            Overlay | HardLight => per(&|s, d| {
                let screen = if self == Overlay { 2.0 * d >= da } else { 2.0 * s >= sa };
                if screen {
                    s + d + da * s + sa * d - sa * da - 2.0 * d * s
                } else {
                    inv_da * s + inv_sa * d + 2.0 * d * s
                }
            }),
            Difference => per(&|s, d| s + d - 2.0 * (s * da).min(d * sa)),
            Exclusion => per(&|s, d| s + d - 2.0 * s * d),
            Darken => per(&|s, d| s + d - (s * da).max(d * sa)),
            Lighten => per(&|s, d| s + d - (s * da).min(d * sa)),
            SoftLight => unpremultiplied(&sep(|cs, cb| {
                if cs >= 0.5 {
                    let d = if cb <= 0.25 { ((16.0 * cb - 12.0) * cb + 4.0) * cb } else { cb.sqrt() };
                    cb + (2.0 * cs - 1.0) * (d - cb)
                } else {
                    cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
                }
            })),
            ColorDodge => unpremultiplied(&sep(|cs, cb| (cb / (1.0 - cs).max(1e-3)).min(1.0))),
            ColorBurn => unpremultiplied(&sep(|cs, cb| 1.0 - ((1.0 - cb) / cs.max(1e-3)).min(1.0))),
            Hue => unpremultiplied(&|cs, cb| set_lum(set_sat(cs, sat(cb)), lum(cb))),
            Saturation => unpremultiplied(&|cs, cb| set_lum(set_sat(cb, sat(cs)), lum(cb))),
            Color => unpremultiplied(&|cs, cb| set_lum(cs, lum(cb))),
            Luminosity => unpremultiplied(&|cs, cb| set_lum(cb, lum(cs))),
        }
    }
}

// The non-separable blend modes' helpers of the W3C compositing spec, as GL JS writes them.
fn lum(c: [f32; 3]) -> f32 {
    c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let dl = l - lum(c);
    let mut c = c.map(|v| v + dl);
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if n < 0.0 {
        c = c.map(|v| l + (v - l) * l / (l - n));
    }
    if x > 1.0 {
        c = c.map(|v| l + (v - l) * (1.0 - l) / (x - l));
    }
    c
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if x > n { c.map(|v| (v - n) * s / (x - n)) } else { [0.0; 3] }
}

impl Target {
    /// An empty target of the same size and clip, for a layer composited as a whole.
    pub fn offscreen(&self) -> Target {
        Target { clip: self.clip, ..Target::new(self.w, self.h) }
    }

    /// Runs `draw` here, or offscreen if the result needs blending. `draw` returns whether it
    /// drew anything.
    pub fn draw_blended(&mut self, blend: LayerBlend, draw: impl FnOnce(&mut Target) -> bool) -> bool {
        if blend == LayerBlend::Normal {
            return draw(self);
        }
        let mut layer = self.offscreen();
        let drawn = draw(&mut layer);
        if drawn {
            self.composite(&layer, 1.0, blend);
        }
        drawn
    }

    /// GL JS's `drawLayerComposite`: the layer drawn offscreen into `layer`, times `opacity`,
    /// composited with `mode` into the pixels of `self` it isn't hidden from.
    pub fn composite(&mut self, layer: &Target, opacity: f32, mode: LayerBlend) {
        if opacity == 0.0 {
            return;
        }
        let [x0, y0, x1, y1] = self.clip;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let full = x0 == 0 && y0 == 0 && x1 == self.w && y1 == self.h;
        if mode == LayerBlend::Normal && (0.0..=1.0).contains(&opacity) {
            cfg_select! {
                any(
                    all(target_arch = "wasm32", target_feature = "simd128"),
                    target_arch = "x86_64",
                    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                ) => {
                    if full {
                        let occ = self.cull.then_some((self.occ.as_slice(), self.layer));
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                            super::simd::composite_normal(simd, &mut self.px, &layer.px, occ, opacity));
                    } else {
                        let w = self.w;
                        let cull = self.cull;
                        let layer_depth = self.layer;
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            for y in y0..y1 {
                                let range = y * w + x0..y * w + x1;
                                let occ = cull.then(|| (&self.occ[range.clone()], layer_depth));
                                super::simd::composite_normal(
                                    simd,
                                    &mut self.px[range.clone()],
                                    &layer.px[range],
                                    occ,
                                    opacity,
                                );
                            }
                        });
                    }
                    return;
                }
                _ => {}
            }
        }
        let w = self.w;
        for y in y0..y1 {
            let row = y * w;
            for x in x0..x1 {
                let i = row + x;
                let p = &layer.px[i];
                if p[3] == 0 || !self.visible(i) {
                    continue;
                }
                let s = p.map(|c| c as f32 / 255.0 * opacity);
                // Like the shader, discard alpha that underflowed when applying opacity
                // before blend modes unpremultiply the source.
                if s[3] == 0.0 {
                    continue;
                }
                if mode == LayerBlend::Normal {
                    self.blend(i, s);
                    continue;
                }
                let d = self.px[i].map(|c| c as f32 / 255.0);
                self.px[i] = mode.apply(s, d).map(|v| round(v.clamp(0.0, 1.0) * 255.0) as u8);
            }
        }
    }
}

/// Pixel coverage mask (like the stencil clip of a tile).
#[derive(Clone)]
pub struct Mask {
    w: usize,
    h: usize,
    coverage: Coverage,
}

#[derive(Clone)]
enum Coverage {
    Rectangle {
        x: [usize; 2],
        y: [usize; 2],
    },
    /// One contiguous interval per scanline, including empty rows.
    Rows(Arc<Vec<Range<usize>>>),
    Pixels(Arc<BitSet>),
    /// The pixels whose entry in a row-major map shared by disjoint masks is this one's index.
    // Presented fill indexes can outlive the renderer and move to the host thread.
    Owner(Arc<Vec<u32>>, u32),
}

impl Mask {
    /// Intersect rectangular coverage with the target clip once per tile.
    /// Other masks still require per-row or per-pixel coverage tests.
    pub(crate) fn rectangle_clip(&self, [left, top, right, bottom]: [usize; 4]) -> Option<[usize; 4]> {
        let Coverage::Rectangle { x, y } = &self.coverage else { return None };
        Some([left.max(x[0]), top.max(y[0]), right.min(x[1]), bottom.min(y[1])])
    }

    pub fn empty() -> Mask {
        Mask { w: 0, h: 0, coverage: Coverage::Rectangle { x: [0, 0], y: [0, 0] } }
    }

    /// Disjoint masks from horizontal runs `(y, x0, x1, id)` emitted in increasing `x` order per row
    /// (with `u32::MAX` runs omitted). Equivalent to `from_owners`, avoiding per-pixel iteration inside
    /// uniform cells.
    pub fn from_owner_runs(
        w: usize,
        h: usize,
        count: usize,
        visit: impl FnOnce(&mut dyn FnMut(usize, usize, usize, u32)),
    ) -> Vec<Mask> {
        let dense_masks = |pixels: Vec<u32>| {
            let owners = Arc::new(pixels);
            (0..count as u32).map(|i| Mask { w, h, coverage: Coverage::Owner(Arc::clone(&owners), i) }).collect()
        };
        if count.saturating_mul(size_of::<Range<usize>>()) >= w.saturating_mul(size_of::<u32>()) {
            let mut pixels = vec![u32::MAX; w * h];
            visit(&mut |y, x0, x1, id| {
                if id != u32::MAX {
                    pixels[y * w + x0..y * w + x1].fill(id);
                }
            });
            return dense_masks(pixels);
        }
        let mut rows = vec![vec![0..0; h]; count];
        let mut dense: Option<Vec<u32>> = None;
        let mut max_y = 0usize;
        visit(&mut |y, x0, x1, id| {
            if id == u32::MAX || x0 >= x1 {
                return;
            }
            if let Some(pixels) = &mut dense {
                pixels[y * w + x0..y * w + x1].fill(id);
                return;
            }
            if y > max_y {
                max_y = y;
            }
            let run = &mut rows[id as usize][y];
            if run.end == 0 {
                *run = x0..x1;
            } else if run.end == x0 {
                run.end = x1;
            } else {
                let mut pixels = vec![u32::MAX; w * h];
                for (tid, tile) in rows.iter().enumerate() {
                    for (r, span) in tile[..=max_y].iter().enumerate() {
                        if !span.is_empty() {
                            pixels[r * w + span.start..r * w + span.end].fill(tid as u32);
                        }
                    }
                }
                pixels[y * w + x0..y * w + x1].fill(id);
                dense = Some(pixels);
            }
        });
        match dense {
            Some(pixels) => dense_masks(pixels),
            None => rows.into_iter().map(|r| Mask { w, h, coverage: Coverage::Rows(Arc::new(r)) }).collect(),
        }
    }

    /// Disjoint masks from the index of each pixel's mask (row-major, `u32::MAX` for none).
    #[cfg(test)]
    pub fn from_owners(w: usize, h: usize, count: usize, mut owners: impl Iterator<Item = u32>) -> Vec<Mask> {
        let dense = |pixels: Vec<u32>| {
            let owners = Arc::new(pixels);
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
        rows.into_iter().map(|r| Mask { w, h, coverage: Coverage::Rows(Arc::new(r)) }).collect()
    }

    /// An area `[x0, y0, x1, y1)` containing every covered pixel, found without a scan.
    pub fn outer_bounds(&self) -> [usize; 4] {
        match &self.coverage {
            Coverage::Rectangle { x, y } => [x[0], y[0], x[1], y[1]],
            _ => [0, 0, self.w, self.h],
        }
    }

    /// The covered portion of `x0..x1` on this scanline. Masks with holes
    /// can have multiple intervals and require individual pixel tests.
    pub fn clip_run(&self, y: usize, x0: usize, x1: usize) -> Option<Range<usize>> {
        let (left, right) = match &self.coverage {
            Coverage::Rectangle { x: xs, y: ys } if y >= ys[0] && y < ys[1] => (xs[0], xs[1]),
            Coverage::Rectangle { .. } => return Some(x0..x0),
            Coverage::Rows(rows) => (rows[y].start, rows[y].end),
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
            Coverage::Rows(spans) => spans[y0..y1].iter().any(|r| r.start.max(x0) < r.end.min(x1)),
            Coverage::Pixels(bits) => (y0..y1).any(|r| bits.any_in_range(rows(r))),
            Coverage::Owner(owners, i) => (y0..y1).any(|r| owners[rows(r)].contains(i)),
        }
    }

    // Called per fragment: LLVM keeps it out of line otherwise.
    #[inline(always)]
    pub fn get(&self, x: usize, y: usize) -> bool {
        match &self.coverage {
            Coverage::Rectangle { x: xs, y: ys } => x >= xs[0] && x < xs[1] && y >= ys[0] && y < ys[1],
            Coverage::Rows(rows) => rows[y].contains(&x),
            Coverage::Pixels(bits) => bits.get(y * self.w + x),
            Coverage::Owner(owners, i) => owners[y * self.w + x] == *i,
        }
    }

    fn pixels_mut(&mut self) -> &mut BitSet {
        match &self.coverage {
            Coverage::Rectangle { .. } | Coverage::Rows(_) => {
                let mut bits = BitSet::zeroed(self.w * self.h);
                for y in 0..self.h {
                    let row = self.clip_run(y, 0, self.w).unwrap();
                    bits.set_range(y * self.w + row.start..y * self.w + row.end);
                }
                self.coverage = Coverage::Pixels(Arc::new(bits));
            }
            Coverage::Owner(owners, i) => {
                let mut bits = BitSet::zeroed(self.w * self.h);
                for (idx, o) in owners.iter().enumerate() {
                    if o == i {
                        bits.set(idx);
                    }
                }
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
            Coverage::Rectangle { .. } | Coverage::Rows(_) => {
                for y in 0..other.h {
                    let row = other.clip_run(y, 0, w).unwrap();
                    bits.clear_range(y * w + row.start..y * w + row.end);
                }
            }
            Coverage::Pixels(other) => bits.difference_with(other),
            Coverage::Owner(owners, i) => {
                for (idx, o) in owners.iter().enumerate() {
                    if o == i {
                        bits.clear(idx);
                    }
                }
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
        let mut mask = Mask { w, h, coverage: Coverage::Rows(Arc::new(vec![0..0; h])) };
        for tri in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
            for_each_run(w, h, tri, |y, x0, x1| {
                if let Coverage::Rows(rows) = &mut mask.coverage {
                    let run = &mut Arc::make_mut(rows)[y];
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
        mask
    }
}

/// Visit pixels whose centers are covered by the triangle (top-left fill rule), with
/// barycentric weights.
pub fn for_each_pixel(w: usize, h: usize, p: [[f64; 2]; 3], mut f: impl FnMut(usize, usize, [f64; 3])) {
    let Some(setup) = Setup::new([0, 0, w, h], p) else { return };
    setup.runs(|y, x0, x1| {
        let cy = y as f64 + 0.5;
        for x in x0..x1 {
            let cx = x as f64 + 0.5;
            let mut wts = [0.0; 3];
            for (i, (a, dx, dy, sign, _)) in setup.edges.iter().enumerate() {
                wts[i] = sign * (dx * (cy - a[1]) - dy * (cx - a[0])) / setup.area;
            }
            if setup.flip {
                wts.swap(1, 2);
            }
            f(x, y, wts);
        }
    });
}

/// `for_each_pixel` by runs: `f(y, x0, x1)` for the covered pixels `x0..x1` of row `y`.
pub fn for_each_run(w: usize, h: usize, p: [[f64; 2]; 3], f: impl FnMut(usize, usize, usize)) {
    if let Some(setup) = Setup::new([0, 0, w, h], p) {
        setup.runs(f);
    }
}

/// An edge from its lexicographically smaller endpoint: (base, dx, dy, sign, include).
type Edge = ([f64; 2], f64, f64, f64, bool);

/// A positively oriented triangle's (or, with `E = 4`, convex quad's) edge functions and pixel bounds.
pub(super) struct Setup<const E: usize = 3> {
    edges: [Edge; E],
    /// Each edge's rows: the y range of its ends.
    spans: [[f64; 2]; E],
    area: f64,
    flip: bool,
    x0: i64,
    x1: i64,
    y0: i64,
    y1: i64,
}

/// The first center on or to the right of a non-horizontal edge, clipped
/// to lo..hi. Use the same two products and base point as the edge test.
/// The intersection only supplies a guess, checked on both sides in case
/// of rounding or cancellation near a pixel center.
#[inline]
pub(crate) fn edge_cut(mut lo: i64, mut hi: i64, x: f64, dy: f64, y_term: f64) -> i64 {
    let y_term = if dy < 0.0 { -y_term } else { y_term };
    let dy = dy.abs();
    let before = |i: i64| dy * (i as f64 + 0.5 - x) < y_term;
    let hint = ((x + y_term / dy - 0.5).ceil() as i64).clamp(lo, hi);
    if hint > lo && !before(hint - 1) {
        hi = hint - 1;
    } else if hint < hi && before(hint) {
        lo = hint + 1;
    } else {
        return hint;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

impl Setup {
    #[inline(always)]
    pub(super) fn new(clip: [usize; 4], p: [[f64; 2]; 3]) -> Option<Setup> {
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[1][1] - p[0][1]) * (p[2][0] - p[0][0]);
        if area == 0.0 || !area.is_finite() {
            return None;
        }
        // Normalize to positive orientation.
        let (p, flip) = if area < 0.0 { ([p[0], p[2], p[1]], true) } else { (p, false) };
        let area = area.abs();
        // A finite area means finite corners (an infinite or NaN coordinate makes it infinite or
        // NaN), so plain comparisons give the bounds: `f64::min` and `max` would also test for NaN,
        // which costs more than the comparison in WASM. Ties between zeros of either sign round to
        // the same integer bounds.
        let lo = |a: f64, b: f64| if b < a { b } else { a };
        let hi = |a: f64, b: f64| if b > a { b } else { a };
        let (min_x, max_x) = (lo(lo(p[0][0], p[1][0]), p[2][0]), hi(hi(p[0][0], p[1][0]), p[2][0]));
        let (min_y, max_y) = (lo(lo(p[0][1], p[1][1]), p[2][1]), hi(hi(p[0][1], p[1][1]), p[2][1]));
        let x0 = hi((min_x - 0.5).ceil(), clip[0] as f64) as i64;
        let x1 = ((max_x - 0.5).floor() as i64).min(clip[2] as i64 - 1);
        let y0 = hi((min_y - 0.5).ceil(), clip[1] as f64) as i64;
        let y1 = ((max_y - 0.5).floor() as i64).min(clip[3] as i64 - 1);
        if x0 > x1 || y0 > y1 {
            return None;
        }
        // Edge i is opposite vertex i: from p[(i+1)%3] to p[(i+2)%3]. Each edge is evaluated from
        // its lexicographically smaller endpoint so that a shared edge yields exactly negated
        // values in both triangles (no gaps or double hits from rounding).
        let edge = |i: usize| edge_of(p[(i + 1) % 3], p[(i + 2) % 3]);
        let span = |i: usize| {
            let (a, b) = (p[(i + 1) % 3][1], p[(i + 2) % 3][1]);
            if a < b { [a, b] } else { [b, a] }
        };
        Some(Setup {
            edges: [edge(0), edge(1), edge(2)],
            spans: [span(0), span(1), span(2)],
            area,
            flip,
            x0,
            x1,
            y0,
            y1,
        })
    }
}

/// The edge from `a` to `b` of a positively oriented polygon, as `Setup` tests it.
#[inline(always)]
pub(super) fn edge_of(a: [f64; 2], b: [f64; 2]) -> Edge {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    // GL's top-left rule applies in y-up window space; in our y-down buffer that
    // includes left edges and *bottom* horizontal edges.
    let include = dy < 0.0 || (dy == 0.0 && dx < 0.0);
    let flip = (b[0], b[1]) < (a[0], a[1]);
    let (base, ddx, ddy) = if flip { (b, -dx, -dy) } else { (a, dx, dy) };
    (base, ddx, ddy, if flip { -1.0 } else { 1.0 }, include)
}

/// Where edge `e` (of a positively oriented triangle) splits row `y`'s pixels `lo..hi`: returns
/// `(cut, inside_right)`, with the triangle's pixels at `cut..hi` if `inside_right`, else at
/// `lo..cut`. The same test as `Setup::runs`, for finite coordinates.
#[inline(always)]
pub(super) fn edge_split(e: &Edge, y: usize, lo: usize, hi: usize) -> (usize, bool) {
    let &(a, dx, dy, sign, include) = e;
    let y_term = dx * (y as f64 + 0.5 - a[1]);
    if dy == 0.0 {
        let v = sign * y_term;
        return (lo, !(v < 0.0 || (v == 0.0 && !include)));
    }
    (edge_cut(lo as i64, hi as i64, a[0], dy, y_term) as usize, include)
}

impl Setup<4> {
    /// A strictly convex quad with corners `q` in order around it (either way).
    // Keep edge setup inside QuadSetup::new on Wasm. Perspective symbols
    // add a second caller with three varyings, which can otherwise force
    // the two-varying line path to copy the full edge setup per quad.
    #[cfg_attr(target_arch = "wasm32", inline(always))]
    pub(super) fn quad(clip: [usize; 4], q: [[f64; 2]; 4]) -> Option<Setup<4>> {
        let twice = (0..4).map(|i| q[i][0] * q[(i + 1) % 4][1] - q[(i + 1) % 4][0] * q[i][1]).sum::<f64>();
        if twice == 0.0 || !twice.is_finite() {
            return None;
        }
        let q = if twice < 0.0 { [q[0], q[3], q[2], q[1]] } else { q };
        let lo = |a: f64, b: f64| if b < a { b } else { a };
        let hi = |a: f64, b: f64| if b > a { b } else { a };
        let (min_x, max_x) = (q.iter().fold(q[0][0], |m, p| lo(m, p[0])), q.iter().fold(q[0][0], |m, p| hi(m, p[0])));
        let (min_y, max_y) = (q.iter().fold(q[0][1], |m, p| lo(m, p[1])), q.iter().fold(q[0][1], |m, p| hi(m, p[1])));
        let x0 = hi((min_x - 0.5).ceil(), clip[0] as f64) as i64;
        let x1 = ((max_x - 0.5).floor() as i64).min(clip[2] as i64 - 1);
        let y0 = hi((min_y - 0.5).ceil(), clip[1] as f64) as i64;
        let y1 = ((max_y - 0.5).floor() as i64).min(clip[3] as i64 - 1);
        if x0 > x1 || y0 > y1 {
            return None;
        }
        let edge = |i: usize| edge_of(q[i], q[(i + 1) % 4]);
        let span = |i: usize| {
            let (a, b) = (q[i][1], q[(i + 1) % 4][1]);
            if a < b { [a, b] } else { [b, a] }
        };
        let (edges, spans) = ([edge(0), edge(1), edge(2), edge(3)], [span(0), span(1), span(2), span(3)]);
        Some(Setup { edges, spans, area: 0.0, flip: false, x0, x1, y0, y1 })
    }
}

impl<const E: usize> Setup<E> {
    /// Calls `f(y, x0, x1)` for each run `x0..x1` of covered pixels in row `y`.
    pub(super) fn runs(&self, mut f: impl FnMut(usize, usize, usize)) {
        #[cfg(any(
            all(target_arch = "wasm32", target_feature = "simd128"),
            all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
            target_arch = "x86_64"
        ))]
        if self.x1 - self.x0 < 8 {
            // Row by row, the runs of consecutive pixels inside all three edges, from the left.
            let mut masks = [0u8; narrow::ROWS];
            let mut y = self.y0;
            while y <= self.y1 {
                let n = self.narrow_masks(y, &mut masks);
                for (i, &mask) in masks[..n].iter().enumerate() {
                    let mut inside = mask as u32;
                    while inside != 0 {
                        let start = inside.trailing_zeros();
                        let len = (!(inside >> start)).trailing_zeros();
                        let x = self.x0 as usize + start as usize;
                        f((y + i as i64) as usize, x, x + len as usize);
                        inside &= !(((1u32 << len) - 1) << start);
                    }
                }
                y += n as i64;
            }
            return;
        }
        let (x0, x1) = (self.x0, self.x1 + 1);
        'rows: for y in self.y0..=self.y1 {
            let cy = y as f64 + 0.5;
            let (mut row_x0, mut row_x1) = (x0, x1);
            // Both left (inclusive) and right (exclusive) edges cut the row
            // at the first pixel center on or to the right of the edge.
            let mut exact = true;
            for (&(a, dx, dy, sign, include), &[lo, hi]) in self.edges.iter().zip(&self.spans) {
                // A convex polygon's row is bounded by the edges that cross it: the others'
                // lines pass outside it.
                if dy != 0.0 && (cy < lo || cy > hi) {
                    continue;
                }
                let y_term = dx * (cy - a[1]);
                if !y_term.is_finite() || !dy.is_finite() {
                    // Overflow may give NaN in the original edge test.
                    exact = false;
                    continue;
                }
                if dy == 0.0 {
                    let e = sign * y_term;
                    if e < 0.0 || (e == 0.0 && !include) {
                        continue 'rows;
                    }
                    continue;
                }
                let cut = edge_cut(row_x0, row_x1, a[0], dy, y_term);
                if include {
                    row_x0 = cut;
                } else {
                    row_x1 = cut;
                }
                if row_x0 >= row_x1 {
                    continue 'rows;
                }
            }
            if exact {
                f(y as usize, row_x0 as usize, row_x1 as usize);
                continue;
            }
            let mut run: Option<i64> = None;
            for x in row_x0..row_x1 {
                let cx = x as f64 + 0.5;
                let inside = self.edges.iter().all(|(a, dx, dy, sign, include)| {
                    let e = sign * (dx * (cy - a[1]) - dy * (cx - a[0]));
                    !(e < 0.0 || (e == 0.0 && !include))
                });
                match (inside, run) {
                    (true, None) => run = Some(x),
                    (false, Some(r)) => {
                        f(y as usize, r as usize, x as usize);
                        run = None;
                    }
                    _ => {}
                }
            }
            if let Some(r) = run {
                f(y as usize, r as usize, row_x1 as usize);
            }
        }
    }
}

/// Row-by-row coverage of a whole polygon from the outline of its triangles.
#[derive(Default)]
pub struct Scan {
    /// (first row, last row, base, dx, dy, winding)
    edges: Vec<(i64, i64, [f64; 2], f64, f64, i32)>,
    active: Vec<usize>,
    cuts: Vec<(i64, i32)>,
}

impl Scan {
    /// Calls `f(y, x0, x1, count)` for the pixels of each row that the triangles behind `outline` cover:
    /// `Setup::runs` of each of them, with the number of covering triangles. `outline` is
    /// `triangle_outline` of triangles with corners `p`, which wind around their interior
    /// clockwise on screen (y down). No view mirrors the map.
    ///
    /// The outline's edges are tested like the triangles' own (`edge_cut`), and the edges they
    /// share decide nothing: the two triangles of one get exactly negated values. A triangle
    /// also tests the lines of its edges beyond their ends, which only matters, through rounding,
    /// for a pixel center next to a corner. Returns false, having called nothing, if a corner is
    /// that close to a center without being on it (where the tests are exact), or too far away
    /// for this bound on the rounding to hold: draw the triangles then.
    pub fn runs(
        &mut self,
        clip: [usize; 4],
        p: &[[f64; 2]],
        outline: &[[u32; 2]],
        mut f: impl FnMut(usize, usize, usize, usize),
    ) -> bool {
        const LIMIT: f64 = (1 << 20) as f64;
        const NEAR: f64 = 1e-6;
        for q in p {
            // Not NaN either.
            if !(q[0].abs() < LIMIT && q[1].abs() < LIMIT) {
                return false;
            }
            let (dx, dy) = ((q[0] - q[0].floor() - 0.5).abs(), (q[1] - q[1].floor() - 0.5).abs());
            if dx < NEAR && dy < NEAR && (dx != 0.0 || dy != 0.0) {
                return false;
            }
        }
        self.edges.clear();
        let (lo, hi) = (clip[0] as i64, clip[2] as i64);
        let (top, bottom) = (clip[1] as i64, clip[3] as i64 - 1);
        for &[i, j] in outline {
            let (a, b) = (p[i as usize], p[j as usize]);
            if a[1] == b[1] {
                continue;
            }
            // A left edge runs up the screen.
            let winding = if b[1] < a[1] { 1 } else { -1 };
            let (min_y, max_y) = if b[1] > a[1] { (a[1], b[1]) } else { (b[1], a[1]) };
            // Rows whose center is below the upper end and not below the lower one: a center
            // level with a corner belongs to what is above it (bottom edges are included).
            let y0 = ((min_y - 0.5).floor() as i64 + 1).max(top);
            let y1 = ((max_y - 0.5).floor() as i64).min(bottom);
            if y0 > y1 {
                continue;
            }
            // As `Setup::new`: from the lexicographically smaller end.
            let (base, other) = if (b[0], b[1]) < (a[0], a[1]) { (b, a) } else { (a, b) };
            self.edges.push((y0, y1, base, other[0] - base[0], other[1] - base[1], winding));
        }
        self.edges.sort_unstable_by_key(|e| e.0);
        self.active.clear();
        let mut next = 0;
        let Some(mut y) = self.edges.first().map(|e| e.0) else { return true };
        loop {
            while next < self.edges.len() && self.edges[next].0 <= y {
                self.active.push(next);
                next += 1;
            }
            let edges = &self.edges;
            self.active.retain(|&i| edges[i].1 >= y);
            if self.active.is_empty() {
                match edges.get(next) {
                    Some(e) => y = e.0,
                    None => return true,
                }
                continue;
            }
            // A pair of opposite edges bounds at most one run. Keep it until
            // an edge ends or the next one starts, even if the two cross.
            if let &[a, b] = self.active.as_slice()
                && edges[a].5 != edges[b].5
            {
                let (left, right) = if edges[a].5 > 0 { (edges[a], edges[b]) } else { (edges[b], edges[a]) };
                let end = (left.1.min(right.1) + 1).min(edges.get(next).map_or(i64::MAX, |e| e.0));
                while y < end {
                    let cy = y as f64 + 0.5;
                    let x0 = edge_cut(lo, hi, left.2[0], left.4, left.3 * (cy - left.2[1]));
                    let x1 = edge_cut(lo, hi, right.2[0], right.4, right.3 * (cy - right.2[1]));
                    if x0 < x1 {
                        f(y as usize, x0 as usize, x1 as usize, 1);
                    }
                    y += 1;
                }
                continue;
            }
            let cy = y as f64 + 0.5;
            // Few edges cross a row: insert each cut in order.
            self.cuts.clear();
            for &i in &self.active {
                let (_, _, a, dx, dy, winding) = edges[i];
                let x = edge_cut(lo, hi, a[0], dy, dx * (cy - a[1]));
                let at = self.cuts.iter().rposition(|c| c.0 <= x).map_or(0, |k| k + 1);
                self.cuts.insert(at, (x, winding));
            }
            // Inside while more left edges than right ones lie to the left. Cuts that rounding
            // put in the wrong order leave a negative count, which covers nothing, as the
            // empty run of the triangle between them.
            let (mut inside, mut previous) = (0, lo);
            // All triangles were oriented alike before cancelling shared edges.
            // The positive winding is the number of draws for a translucent fill.
            for cuts in self.cuts.chunk_by(|a, b| a.0 == b.0) {
                // Coincident opposite edges do not interrupt the run.
                let w: i32 = cuts.iter().map(|c| c.1).sum();
                if w == 0 {
                    continue;
                }
                let x = cuts[0].0;
                if inside > 0 && x > previous {
                    f(y as usize, previous as usize, x as usize, inside as usize);
                }
                inside += w;
                previous = x;
            }
            y += 1;
        }
    }
}

/// `Setup::runs` of triangles up to 8 pixels wide, a pair of pixels at a time.
#[cfg(any(
    all(target_arch = "wasm32", target_feature = "simd128"),
    all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"),
    target_arch = "x86_64"
))]
mod narrow {
    use super::Setup;

    /// Rows per `Setup::narrow_masks` call.
    pub(super) const ROWS: usize = 32;

    impl<const E: usize> Setup<E> {
        /// For a triangle up to 8 pixels wide (most line segments and many fill triangles), the
        /// pixels of rows `y..` inside all three edges: bit `k` of `masks[i]` for pixel `x0 + k` of row
        /// `y + i`. Returns the number of rows written (up to `ROWS`). Outside the closure of
        /// `runs`, so that there is one copy of it.
        #[inline(never)]
        pub(super) fn narrow_masks(&self, y: i64, masks: &mut [u8; ROWS]) -> usize {
            let n = ((self.y1 - y + 1) as usize).min(ROWS);
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            let simd = fearless_simd::WasmSimd128::assume_supported();
            #[cfg(all(target_endian = "little", target_arch = "aarch64", target_feature = "neon"))]
            let simd = fearless_simd::Level::baseline().as_neon().unwrap();
            #[cfg(target_arch = "x86_64")]
            return fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => match self.x1 - self.x0 {
                0..4 => self.pair_masks::<_, 2>(simd, y, &mut masks[..n]),
                _ => self.pair_masks::<_, 4>(simd, y, &mut masks[..n]),
            });
            #[cfg(not(target_arch = "x86_64"))]
            match self.x1 - self.x0 {
                0..4 => self.pair_masks::<_, 2>(simd, y, &mut masks[..n]),
                _ => self.pair_masks::<_, 4>(simd, y, &mut masks[..n]),
            }
        }

        /// `narrow_masks` for a triangle at most `2 P` pixels wide: each row's pixels are tested two at
        /// a time against the edge values `sign (dx (cy - a.y) - dy (cx - a.x))` of `runs`, rounded the
        /// same way. `dy (cx - a.x)` does not depend on the row and is computed once.
        #[inline(always)]
        fn pair_masks<S: fearless_simd::Simd, const P: usize>(&self, simd: S, y: i64, masks: &mut [u8]) -> usize {
            use fearless_simd::f64x2;
            use fearless_simd::prelude::*;
            let x0 = self.x0 as usize;
            let zero = f64x2::splat(simd, 0.0);
            // Pixel centers x + 0.5 of the pairs (x0, x0 + 1), (x0 + 2, x0 + 3), ...
            let centers: [f64x2<S>; P] = std::array::from_fn(|k| {
                f64x2::simd_from(simd, [(x0 + 2 * k) as f64 + 0.5, (x0 + 2 * k + 1) as f64 + 0.5])
            });
            // `sign (row - term)` as `sign row - sign term`: negating is exact, so the edge values
            // are the same (up to the sign of a zero, which the tests below ignore).
            let terms: [[f64x2<S>; P]; E] = self.edges.map(|(a, _, dy, sign, _)| {
                let (ax, dy, sign) = (f64x2::splat(simd, a[0]), f64x2::splat(simd, dy), f64x2::splat(simd, sign));
                centers.map(|cx| sign * (dy * (cx - ax)))
            });
            let row_mask = (1u32 << (self.x1 - self.x0 + 1)) - 1;
            for (i, mask) in masks.iter_mut().enumerate() {
                let cy = (y + i as i64) as f64 + 0.5;
                // Lane j of pair k: pixel x0 + 2k + j is outside an edge.
                let mut outside = [simd.splat_mask64x2(false); P];
                for (&(a, dx, _, sign, include), terms) in self.edges.iter().zip(&terms) {
                    let row = f64x2::splat(simd, sign * (dx * (cy - a[1])));
                    for (out, &term) in outside.iter_mut().zip(terms) {
                        let e = row - term;
                        // `e < 0 || (e == 0 && !include)`, false for NaN as there.
                        *out |= if include { e.simd_lt(zero) } else { e.simd_le(zero) };
                    }
                }
                let bits = outside.iter().enumerate().fold(0, |m, (k, out)| m | (out.to_bitmask() as u32) << (2 * k));
                *mask = (!bits & row_mask) as u8;
            }
            masks.len()
        }
    }
}

/// Rasterize a triangle with `N` varyings; `shade` returns the premultiplied fragment color.
/// Varyings are interpolated as screen-space planes (exact for the affine, unpitched camera up
/// to rounding).
pub fn triangle<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    p: [[f64; 2]; 3],
    v: [[f32; N]; 3],
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
) {
    triangle_with_blend(t, mask, p, v, shade, Target::blend);
}

pub(crate) fn triangle_with_blend<const N: usize>(
    t: &mut Target,
    mask: Option<&Mask>,
    p: [[f64; 2]; 3],
    v: [[f32; N]; 3],
    shade: &mut impl FnMut(&[f32; N]) -> Option<Rgba>,
    mut blend: impl FnMut(&mut Target, usize, Rgba),
) {
    let w = t.w;
    let Some((setup, gx, gy)) = triangle_setup(t.clip, p, v) else { return };
    setup.runs(|y, x0, x1| {
        let dy = y as f64 + 0.5 - p[0][1];
        let row: [f64; N] = std::array::from_fn(|k| v[0][k] as f64 + gy[k] * dy);
        for x in x0..x1 {
            if mask.is_some_and(|m| !m.get(x, y)) || !t.visible(y * w + x) {
                continue;
            }
            let dx = x as f64 + 0.5 - p[0][0];
            let vary: [f32; N] = std::array::from_fn(|k| (row[k] + gx[k] * dx) as f32);
            if let Some(c) = shade(&vary) {
                blend(t, y * w + x, c);
            }
        }
    });
}

/// A triangle's coverage within `clip` and its varyings' screen gradients:
/// v(x, y) = v0 + gx (x - p0x) + gy (y - p0y).
pub(super) fn triangle_setup<const N: usize>(
    clip: [usize; 4],
    p: [[f64; 2]; 3],
    v: [[f32; N]; 3],
) -> Option<(Setup, [f64; N], [f64; N])> {
    let setup = Setup::new(clip, p)?;
    let (gx, gy) = gradients(p, v);
    Some((setup, gx, gy))
}

#[inline(always)]
fn gradients<const N: usize>(p: [[f64; 2]; 3], v: [[f32; N]; 3]) -> ([f64; N], [f64; N]) {
    let (e1, e2) = ([p[1][0] - p[0][0], p[1][1] - p[0][1]], [p[2][0] - p[0][0], p[2][1] - p[0][1]]);
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    let mut gx = [0f64; N];
    let mut gy = [0f64; N];
    for k in 0..N {
        let (d1, d2) = ((v[1][k] - v[0][k]) as f64, (v[2][k] - v[0][k]) as f64);
        gx[k] = (d1 * e2[1] - d2 * e1[1]) / det;
        gy[k] = (d2 * e1[0] - d1 * e2[0]) / det;
    }
    (gx, gy)
}

/// The corners, in order around it, of the strictly convex quad that triangles `a` and `b` make
/// if they share an edge: `a`'s other corner, a shared one, `b`'s other corner, the other shared one.
pub fn convex_quad(a: [usize; 3], b: [usize; 3], screen: &[[f64; 2]]) -> Option<[[f64; 2]; 4]> {
    let o = *a.iter().find(|i| !b.contains(i))?;
    let n = *b.iter().find(|i| !a.contains(i))?;
    let mut shared = a.iter().filter(|i| b.contains(i));
    let (s1, s2) = (*shared.next()?, *shared.next()?);
    let q = [screen[o], screen[s1], screen[n], screen[s2]];
    let cross = |p: [f64; 2], a: [f64; 2], b: [f64; 2]| (a[0] - p[0]) * (b[1] - p[1]) - (a[1] - p[1]) * (b[0] - p[0]);
    // `o` and `n` strictly on either side of the shared edge, and its ends on either side of `o`–`n`.
    let (c0, c2) = (cross(q[1], q[3], q[0]), cross(q[1], q[3], q[2]));
    let (c1, c3) = (cross(q[0], q[2], q[1]), cross(q[0], q[2], q[3]));
    let ok = |a: f64, b: f64| a.is_finite() && b.is_finite() && (a > 0.0 && b < 0.0 || a < 0.0 && b > 0.0);
    (ok(c0, c2) && ok(c1, c3) && q.iter().all(|p| p[0].abs() < 1e9 && p[1].abs() < 1e9)).then_some(q)
}

/// One triangle's varyings along a row: `row + gx (x + 0.5 - p0x)`, as in `triangle`.
#[derive(Clone, Copy)]
pub(super) struct RowPlane<const N: usize> {
    pub row: [f64; N],
    pub gx: [f64; N],
    pub p0x: f64,
}

/// Two triangles that share an edge and make up a strictly convex quad, walked as one: each
/// pixel is covered once, and takes the varyings of the triangle that would have drawn it.
pub(super) struct QuadSetup<const N: usize> {
    pub setup: Setup<4>,
    /// Per triangle: first corner, its varyings, and the varyings' gradients.
    planes: [([f64; 2], [f32; N], [f64; N], [f64; N]); 2],
    /// The shared edge as the first triangle tests it.
    diag: Edge,
    /// The triangles' planes agree (a parallelogram, as most straight line segments are): the
    /// first one's is used throughout.
    one_plane: bool,
}

impl<const N: usize> QuadSetup<N> {
    /// Triangles `a` (with corner `q[0]`) and `b` (with `q[2]`) sharing edge `q[1]`–`q[3]`.
    #[inline]
    pub(super) fn new(
        clip: [usize; 4],
        q: [[f64; 2]; 4],
        a: ([[f64; 2]; 3], [[f32; N]; 3]),
        b: ([[f64; 2]; 3], [[f32; N]; 3]),
    ) -> Option<Self> {
        let setup = Setup::quad(clip, q)?;
        let plane = |(p, v): ([[f64; 2]; 3], [[f32; N]; 3])| {
            let (gx, gy) = gradients(p, v);
            (p[0], v[0], gx, gy)
        };
        let planes = [plane(a), plane(b)];
        let at = |g: &([f64; 2], [f32; N], [f64; N], [f64; N]), k: usize| {
            g.1[k] as f64 + g.2[k] * (q[1][0] - g.0[0]) + g.3[k] * (q[1][1] - g.0[1])
        };
        let [ga, gb] = &planes;
        let one_plane = (0..N).all(|k| {
            (ga.2[k] - gb.2[k]).abs() < 1e-9 && (ga.3[k] - gb.3[k]).abs() < 1e-9 && (at(ga, k) - at(gb, k)).abs() < 1e-7
        });
        // `a` is positively oriented with its shared edge from q[1] to q[3] if q[0] is to the left of it.
        let cross = (q[3][0] - q[1][0]) * (q[0][1] - q[1][1]) - (q[3][1] - q[1][1]) * (q[0][0] - q[1][0]);
        let diag = if cross > 0.0 { edge_of(q[1], q[3]) } else { edge_of(q[3], q[1]) };
        Some(QuadSetup { setup, planes, diag, one_plane })
    }

    /// Row `y`'s covered pixels `x0..x1`: those before the returned cut take the first plane,
    /// the rest the second.
    #[inline(always)]
    pub(super) fn row(&self, y: usize, x0: usize, x1: usize) -> (usize, RowPlane<N>, RowPlane<N>) {
        let row = |i: usize| {
            let (p0, v0, gx, gy) = &self.planes[i];
            let dy = y as f64 + 0.5 - p0[1];
            RowPlane { row: std::array::from_fn(|k| v0[k] as f64 + gy[k] * dy), gx: *gx, p0x: p0[0] }
        };
        if self.one_plane {
            let a = row(0);
            return (x0, a, a);
        }
        let (cut, a_right) = edge_split(&self.diag, y, x0, x1);
        if a_right { (cut, row(1), row(0)) } else { (cut, row(0), row(1)) }
    }
}

/// Fast solid-color 1px AA GL line (`gl.LINES`) for fill outlines: pre-clips to `clip_rect`,
/// steps `minor` incrementally without per-pixel division, skips `mask` lookups when `mask` is
/// `None` (rectangle clip), and uses the hoisted SIMD single-pixel blender.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn line_solid(
    t: &mut Target,
    clip_rect: [usize; 4],
    mask: Option<&Mask>,
    visible: &impl Fn(usize) -> bool,
    a: [f64; 2],
    b: [f64; 2],
    scroll: [i32; 2],
    blender: &super::line_segment::Blender,
) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    if (dx == 0.0 && dy == 0.0) || !(dx.is_finite() && dy.is_finite()) {
        return;
    }
    let x_major = dx.abs() >= dy.abs();
    let (major_a, major_b, minor_a, minor_d) = if x_major { (a[0], b[0], a[1], dy) } else { (a[1], b[1], a[0], dx) };
    let (lo, hi) = if major_a <= major_b { (major_a, major_b) } else { (major_b, major_a) };
    let (maj_lo, maj_hi, min_lo, min_hi) = if x_major {
        (clip_rect[0] as i64, clip_rect[2] as i64, clip_rect[1] as i64, clip_rect[3] as i64)
    } else {
        (clip_rect[1] as i64, clip_rect[3] as i64, clip_rect[0] as i64, clip_rect[2] as i64)
    };
    let start = ((lo - 0.5).ceil() as i64).max(maj_lo);
    let end = ((hi - 0.5).ceil() as i64).min(maj_hi);
    if start >= end {
        return;
    }
    let minor_b = minor_a + minor_d;
    let (min_m, max_m) = if minor_a <= minor_b { (minor_a, minor_b) } else { (minor_b, minor_a) };
    if min_m > min_hi as f64 || max_m <= min_lo as f64 {
        return;
    }
    // Do the diamond-exit tie break in the gesture's original coordinates.
    // Adding the interpolated fraction to a translated coordinate can round
    // an exact pixel boundary to the other side after an integer pan.
    let shift = scroll[x_major as usize] as f64;
    let minor_a = minor_a + shift;
    let inv_dm = 1.0 / (major_b - major_a);
    let w = t.w;
    let cull = t.cull;
    let layer = t.layer;
    for i in start..end {
        let cur = minor_a + minor_d * ((i as f64 + 0.5 - major_a) * inv_dm);
        let j = (cur.ceil() - shift) as i64 - 1;
        if j < min_lo || j >= min_hi {
            continue;
        }
        let (x, y) = if x_major { (i as usize, j as usize) } else { (j as usize, i as usize) };
        let index = y * w + x;
        if (cull && t.occ[index] > layer) || !visible(index) || mask.is_some_and(|m| !m.get(x, y)) {
            continue;
        }
        let d = (j as f64 + shift + 0.5 - cur).abs() as f32;
        let alpha = 1.0 - d * d * (3.0 - 2.0 * d);
        t.px[index] = blender.blend(t.px[index], alpha);
    }
}

/// Aliased 1px GL line (`gl.LINES`); `shade` gets the distance of the fragment center from
/// the line and the position along it (0 at `a`, 1 at `b`) for interpolating varyings.
pub fn line(
    t: &mut Target,
    accept: &impl Fn(usize, usize) -> bool,
    a: [f64; 2],
    b: [f64; 2],
    scroll: [i32; 2],
    shade: &mut impl FnMut(f64, f64) -> Option<Rgba>,
) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    if (dx == 0.0 && dy == 0.0) || !(dx.is_finite() && dy.is_finite()) {
        return;
    }
    let x_major = dx.abs() >= dy.abs();
    let (major_a, major_b) = if x_major { (a[0], b[0]) } else { (a[1], b[1]) };
    let (lo, hi) = if major_a <= major_b { (major_a, major_b) } else { (major_b, major_a) };
    let start = (lo - 0.5).ceil() as i64;
    let end = (hi - 0.5).ceil() as i64; // exclusive: diamond-exit drops the last pixel
    // Only rows/columns inside `t.clip` (projected endpoints can be far outside it,
    // and margin or dirty-region renders restrict drawing to a sub-rectangle).
    let (maj_lo, maj_hi, min_lo, min_hi) = if x_major {
        (t.clip[0] as i64, t.clip[2] as i64, t.clip[1] as i64, t.clip[3] as i64)
    } else {
        (t.clip[1] as i64, t.clip[3] as i64, t.clip[0] as i64, t.clip[2] as i64)
    };
    let shift = scroll[x_major as usize] as f64;
    for i in start.max(maj_lo)..end.min(maj_hi) {
        let c = i as f64 + 0.5;
        let t_param = (c - major_a) / (major_b - major_a);
        let minor = if x_major { a[1] + shift + dy * t_param } else { a[0] + shift + dx * t_param };
        // Diamond-exit tie-breaker (OpenGL ES 3.0 §13.4.1): exact integer coordinates sit on
        // the right/bottom boundary of pixel `j = minor - 1` (included) and left/top of `minor` (excluded).
        let j = (minor.ceil() - shift) as i64 - 1;
        if j < min_lo || j >= min_hi {
            continue;
        }
        let (x, y) = if x_major { (i as usize, j as usize) } else { (j as usize, i as usize) };
        if !t.visible(y * t.w + x) || !accept(x, y) {
            continue;
        }
        let dist = (j as f64 + shift + 0.5 - minor).abs();
        if let Some(col) = shade(dist, t_param) {
            // Coverage changes along the edge, so repeated blend inputs are rare.
            let index = y * t.w + x;
            t.px[index] = blend_pixel(t.px[index], col);
        }
    }
}

/// Screen-space gradients (d/dx, d/dy) of linearly interpolated varyings over a triangle,
/// for emulating `fwidth`.
pub fn varying_gradients<const N: usize>(p: [[f64; 2]; 3], v: [[f32; N]; 3]) -> [[f32; N]; 2] {
    let (e1, e2) = ([p[1][0] - p[0][0], p[1][1] - p[0][1]], [p[2][0] - p[0][0], p[2][1] - p[0][1]]);
    let det = e1[0] * e2[1] - e1[1] * e2[0];
    let mut out = [[0f32; N]; 2];
    if det == 0.0 {
        return out;
    }
    for k in 0..N {
        let (d1, d2) = ((v[1][k] - v[0][k]) as f64, (v[2][k] - v[0][k]) as f64);
        out[0][k] = ((d1 * e2[1] - d2 * e1[1]) / det) as f32;
        out[1][k] = ((d2 * e1[0] - d1 * e2[0]) / det) as f32;
    }
    out
}

pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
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
                    line_solid(&mut t, [0, 0, 80, 112], None, &|_| true, a, b, scroll, &blender);
                } else {
                    line(&mut t, &|_, _| true, a, b, scroll, &mut |_, _| Some([1.; 4]));
                }
                t.px
            };
            let original = draw(0);
            let moved = draw(60);
            assert_ne!(original[90 * 80 + 49][3], 0);
            assert!(original[60 * 80..] == moved[..52 * 80]);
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
            assert_eq!(t.into_unpremultiplied(), expected.into_flattened());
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
    fn replace_run_matches_blend_without_changing_depth() {
        for cull in [false, true] {
            let mut t = Target::new(8, 1);
            t.layer = 2;
            t.cull = cull;
            t.occ = vec![0, 3, 1, 2, 5, 2, 0, 9];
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
            assert_eq!(t.occ, [0, 3, 1, 2, 5, 2, 0, 9]);
            assert!(!t.opaque.any());
        }
    }

    #[test]
    fn cover_run_matches_cover_pixel() {
        for (cull, occ, opaque) in [(false, false, false), (true, true, true), (false, true, true)] {
            let mut a = Target::new(8, 1);
            if occ {
                a.occ = vec![0, 3, 1, 2, 5, 2, 0, 9];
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
