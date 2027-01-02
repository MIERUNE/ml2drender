//! Unpremultiplication, single-pixel source-over blending and W3C layer blend modes.

use super::{Rgba, Target};

/// Match readPixels in the render-test harness, including Uint8Array truncation.
pub(super) fn unpremultiply_slice(pixels: &mut [[u8; 4]]) {
    cfg_select! {
        simd => {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                crate::render::simd::unpremultiply(simd, pixels));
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

#[inline]
pub(in crate::render) fn unpremultiply(pixels: &mut [[u8; 4]]) {
    for p in pixels {
        if p[3] == 255 || p[3] == 0 {
            continue;
        }
        unpremultiply_pixel(p);
    }
}

#[inline(always)]
pub(in crate::render) fn unpremultiply_pixel(p: &mut [u8; 4]) {
    debug_assert!((1..255).contains(&p[3]));
    let scale = SCALE[p[3] as usize];
    if scale != 0 {
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * scale) >> 16) as u8;
        }
        return;
    }
    let a = p[3] as f64 / 255.0;
    for c in &mut p[..3] {
        *c = (*c as f64 / a) as u32 as u8;
    }
}

/// `gl.blendFunc(ONE, ONE_MINUS_SRC_ALPHA)` of `c` over the unorm8 pixel `d`.
#[inline]
pub fn blend_pixel(d: [u8; 4], c: Rgba) -> [u8; 4] {
    cfg_select! {
        simd => {
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => crate::render::simd::blend_pixel(simd, d, c))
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

    /// The name in styles.
    #[cfg(feature = "gpu-prototype")]
    pub fn name(self) -> &'static str {
        use LayerBlend::*;
        match self {
            Normal => "normal",
            PlusLighter => "plus-lighter",
            Screen => "screen",
            Multiply => "multiply",
            Overlay => "overlay",
            HardLight => "hard-light",
            Difference => "difference",
            Exclusion => "exclusion",
            Darken => "darken",
            Lighten => "lighten",
            SoftLight => "soft-light",
            ColorDodge => "color-dodge",
            ColorBurn => "color-burn",
            Hue => "hue",
            Saturation => "saturation",
            Color => "color",
            Luminosity => "luminosity",
        }
    }

    /// Whether the mode is evaluated in the shader from a copy of the backdrop (no fixed-function
    /// blend function expresses it). GL JS ends the opaque pass below the first such layer.
    pub fn in_shader(self) -> bool {
        !matches!(self, LayerBlend::Normal | LayerBlend::PlusLighter | LayerBlend::Screen)
    }

    /// The composite of premultiplied `s` (the layer) over premultiplied `d` (the backdrop),
    /// quantized to premultiplied RGBA8.
    #[cfg(simd)]
    pub(in crate::render) fn apply_rgba(self, s: Rgba, d: Rgba) -> [u8; 4] {
        self.apply(s, d).map(|v| round(v.clamp(0.0, 1.0) * 255.0) as u8)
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
        let px = vec![[0; 4]; self.px.data.len()];
        Target { clip: self.clip, ..Target::band(self.w, self.h, self.px.base / self.w.max(1), px) }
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
        if mode == LayerBlend::Normal && (0.0..=1.0).contains(&opacity) {
            cfg_select! {
                simd => {
                    let full = x0 == 0 && y0 == 0 && x1 == self.w && y1 == self.h;
                    if full {
                        let occ = self.cull.then_some((self.occ.data.as_slice(), self.layer));
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                            crate::render::simd::composite_normal(simd, &mut self.px.data, &layer.px.data, occ, opacity));
                    } else {
                        let w = self.w;
                        let cull = self.cull;
                        let layer_depth = self.layer;
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            for y in y0..y1 {
                                let range = y * w + x0..y * w + x1;
                                let occ = cull.then(|| (&self.occ[range.clone()], layer_depth));
                                crate::render::simd::composite_normal(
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
        #[cfg(simd)]
        if matches!(
            mode,
            LayerBlend::PlusLighter
                | LayerBlend::Screen
                | LayerBlend::Multiply
                | LayerBlend::Overlay
                | LayerBlend::HardLight
                | LayerBlend::Difference
                | LayerBlend::Exclusion
                | LayerBlend::Darken
                | LayerBlend::Lighten
        ) {
            let full = x0 == 0 && y0 == 0 && x1 == self.w && y1 == self.h;
            if full {
                let occ = self.cull.then_some((self.occ.data.as_slice(), self.layer));
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd =>
                    crate::render::simd::composite_blend(simd, &mut self.px.data, &layer.px.data, occ, opacity, mode));
            } else {
                let w = self.w;
                let cull = self.cull;
                let layer_depth = self.layer;
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    for y in y0..y1 {
                        let range = y * w + x0..y * w + x1;
                        let occ = cull.then(|| (&self.occ[range.clone()], layer_depth));
                        crate::render::simd::composite_blend(
                            simd,
                            &mut self.px[range.clone()],
                            &layer.px[range],
                            occ,
                            opacity,
                            mode,
                        );
                    }
                });
            }
            return;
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
