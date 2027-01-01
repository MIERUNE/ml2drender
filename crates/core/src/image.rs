//! Image decoding and GL-like textures (premultiplied on upload, optional mipmaps,
//! LINEAR / NEAREST filtering with clamp-to-edge).

use std::cell::OnceCell;

/// Non-premultiplied RGBA8.
#[derive(Debug, Clone)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Image {
    /// PNG, JPEG or WebP, by magic bytes.
    pub fn decode(bytes: &[u8]) -> Option<Image> {
        if bytes.starts_with(b"\x89PNG") {
            let image = decode_png(bytes)?;
            Some(Image { w: image.width as usize, h: image.height as usize, data: image.rgba.into_flattened() })
        } else if bytes.starts_with(&[0xff, 0xd8]) {
            decode_jpeg(bytes)
        } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            let image = decode_webp(bytes)?;
            Some(Image { w: image.width, h: image.height, data: image.pixels.into_flattened() })
        } else {
            None
        }
    }

    /// Copy a `w`×`h` region at `(x, y)` (out-of-range pixels are transparent).
    #[cfg(test)]
    pub fn sub_image(&self, x: usize, y: usize, w: usize, h: usize) -> Image {
        let mut data = vec![0; w * h * 4];
        // The part inside the sheet, row by row.
        let n = w.min(self.w.saturating_sub(x)) * 4;
        for row in 0..h.min(self.h.saturating_sub(y)) {
            let (s, d) = (((y + row) * self.w + x) * 4, row * w * 4);
            data[d..d + n].copy_from_slice(&self.data[s..s + n]);
        }
        Image { w, h, data }
    }

    /// `ImageAtlas` icon entry: the image with a 1px transparent border.
    #[cfg(test)]
    pub fn with_padding(&self) -> Image {
        let (w, h) = (self.w + 2, self.h + 2);
        let mut data = vec![0; w * h * 4];
        for y in 0..self.h {
            let d = ((y + 1) * w + 1) * 4;
            data[d..d + self.w * 4].copy_from_slice(&self.data[y * self.w * 4..(y + 1) * self.w * 4]);
        }
        Image { w, h, data }
    }

    /// `ImageAtlas` pattern entry: the image with a 1px border of wrapped edge pixels
    /// (corners stay transparent).
    #[cfg(test)]
    pub fn with_wrapped_padding(&self) -> Image {
        let (w, h) = (self.w + 2, self.h + 2);
        let mut data = vec![0; w * h * 4];
        let mut put = |dx: usize, dy: usize, sx: usize, sy: usize| {
            let s = (sy * self.w + sx) * 4;
            let d = (dy * w + dx) * 4;
            data[d..d + 4].copy_from_slice(&self.data[s..s + 4]);
        };
        for y in 0..self.h {
            for x in 0..self.w {
                put(x + 1, y + 1, x, y);
            }
        }
        for x in 0..self.w {
            put(x + 1, 0, x, self.h - 1);
            put(x + 1, h - 1, x, 0);
        }
        for y in 0..self.h {
            put(0, y + 1, self.w - 1, y);
            put(w - 1, y + 1, 0, y);
        }
        Image { w, h, data }
    }
}

fn decode_jpeg(bytes: &[u8]) -> Option<Image> {
    use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(
        bytes,
        DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA),
    );
    let data = dec.decode().ok()?;
    let (w, h) = dec.dimensions()?;
    Some(Image { w, h, data })
}

// Room for large sprite sheets and image sources. Allocations that do not fit
// in memory, such as below a Wasm limit, still fail without a trap.
const MAX_SIDE: usize = 8192;

// DEMs need straight RGBA, including RGB beneath zero alpha. Premultiply only
// when uploading the decoded pixels to a texture.
fn decode_webp(bytes: &[u8]) -> Option<ml2d_webp::DecodedImage> {
    ml2d_webp::decode_rgba8_with_limit(bytes, MAX_SIDE * MAX_SIDE)
}

fn decode_png(bytes: &[u8]) -> Option<ml2d_png::Image<[u8; 4]>> {
    let base = ml2d_png::DecodeLimits::default();
    // Every other limit grows with the pixels.
    let scale = (MAX_SIDE * MAX_SIDE).div_ceil(base.max_pixels);
    let limits = ml2d_png::DecodeLimits {
        max_pixels: MAX_SIDE * MAX_SIDE,
        max_input_bytes: base.max_input_bytes * scale,
        max_chunks: base.max_chunks * scale,
        max_idat_chunks: base.max_idat_chunks * scale,
        max_scanline_bytes: base.max_scanline_bytes * scale,
        max_deflate_blocks: base.max_deflate_blocks * scale,
        max_memory_bytes: base.max_memory_bytes * scale,
    };
    ml2d_png::decode_pixels(bytes, limits).ok()
}

/// Straight RGBA8 decoded by the host, borrowed while a resource is delivered.
#[derive(Clone, Copy)]
pub(crate) struct Decoded<'a> {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) data: &'a [u8],
}

impl<'a> Decoded<'a> {
    /// `None` unless `data` is tightly packed for a nonempty `w`×`h` image.
    pub fn new(w: usize, h: usize, data: &'a [u8]) -> Option<Self> {
        let len = w.checked_mul(h)?.checked_mul(4)?;
        (len != 0 && len == data.len()).then_some(Self { w, h, data })
    }
}

/// One mip level: premultiplied RGBA8.
pub(crate) struct Level {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) px: Vec<[u8; 4]>,
}

// A GPU frame can outlive the texture. Share only the mip it uploads.
#[cfg(feature = "gpu-prototype")]
type StoredLevel = std::sync::Arc<Level>;
#[cfg(not(feature = "gpu-prototype"))]
type StoredLevel = Level;

pub struct Texture {
    base: StoredLevel,
    max_mip: u32,
    opaque: bool,
    // Allocate the slots on first minification. Their addresses stay fixed while
    // a sampler holds a reference to one level and requests another.
    mips: OnceCell<Box<[OnceCell<StoredLevel>]>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Linear,
    Nearest,
}

impl Texture {
    pub(crate) fn bytes(&self) -> usize {
        let extra =
            self.mips.get().map_or(0, |mips| mips.iter().map_while(OnceCell::get).map(|l| l.px.len()).sum::<usize>());
        (self.base.px.len() + extra) * 4
    }

    #[inline]
    pub(crate) fn is_opaque(&self) -> bool {
        self.opaque
    }

    /// Decode a raster tile directly into its first mip level.
    pub(crate) fn decode_tile(bytes: &[u8]) -> Option<Self> {
        Self::decode(bytes, true)
    }

    /// Decode into the first mip level. A second copy of a large image might not fit in memory.
    pub(crate) fn decode(bytes: &[u8], mipmaps: bool) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG") {
            let ml2d_png::Image { width, height, rgba: mut px } = decode_png(bytes)?;
            let opaque = premultiply(&mut px, None);
            Some(Self::from_level_opaque(Level { w: width as usize, h: height as usize, px }, mipmaps, opaque))
        } else if bytes.starts_with(&[0xff, 0xd8]) {
            use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
            let mut dec = zune_jpeg::JpegDecoder::new_with_options(
                bytes,
                DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA),
            );
            dec.decode_headers().ok()?;
            let (w, h) = dec.dimensions()?;
            let n = w.checked_mul(h)?;
            if dec.output_buffer_size()? != n.checked_mul(4)? {
                return None;
            }
            let mut px = Vec::new();
            px.try_reserve_exact(n).ok()?;
            px.resize(n, [0; 4]);
            dec.decode_into(px.as_flattened_mut()).ok()?;
            Some(Self::from_level_opaque(Level { w: w.max(1), h: h.max(1), px }, mipmaps, true))
        } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            let ml2d_webp::DecodedImage { width: w, height: h, pixels: mut px } = decode_webp(bytes)?;
            let opaque = premultiply(&mut px, None);
            Some(Self::from_level_opaque(Level { w, h, px }, mipmaps, opaque))
        } else {
            None
        }
    }

    /// `premultiplyAlpha` (rounded) on upload; `mipmaps` like `gl.generateMipmap` (box filter),
    /// generated only as far as the smallest level sampled so far.
    pub fn new(img: &Image, mipmaps: bool) -> Texture {
        Self::from_rgba(img.w, img.h, &img.data, mipmaps)
    }

    pub(crate) fn from_decoded(img: Decoded<'_>, mipmaps: bool) -> Texture {
        Self::from_rgba(img.w, img.h, img.data, mipmaps)
    }

    pub(crate) fn from_premultiplied(w: usize, h: usize, px: Vec<[u8; 4]>, mipmaps: bool) -> Texture {
        let opaque = px.iter().all(|p| p[3] == 255);
        Self::from_level_opaque(Level { w: w.max(1), h: h.max(1), px }, mipmaps, opaque)
    }

    fn from_rgba(w: usize, h: usize, data: &[u8], mipmaps: bool) -> Texture {
        let src = data.as_chunks::<4>().0;
        let mut px = vec![[0u8; 4]; src.len()];
        let opaque = premultiply(&mut px, Some(src));
        Self::from_level_opaque(Level { w: w.max(1), h: h.max(1), px }, mipmaps, opaque)
    }

    fn from_level_opaque(base: Level, mipmaps: bool, opaque: bool) -> Self {
        let max_mip = if mipmaps { base.w.max(base.h).max(1).ilog2() } else { 0 };
        #[cfg(feature = "gpu-prototype")]
        let base = StoredLevel::new(base);
        Texture { base, max_mip, opaque, mips: OnceCell::new() }
    }

    #[cfg(test)]
    fn from_level(base: Level, mipmaps: bool) -> Self {
        let opaque = base.px.iter().all(|p| p[3] == 255);
        Self::from_level_opaque(base, mipmaps, opaque)
    }

    #[inline(never)]
    fn build_mips(&self, count: usize) -> &StoredLevel {
        let mips = self.mips.get_or_init(|| (0..self.max_mip).map(|_| OnceCell::new()).collect());
        let mut prev = &self.base;
        for slot in &mips[..count] {
            prev = slot.get_or_init(|| Self::downsample(prev));
        }
        prev
    }

    fn downsample(prev: &Level) -> StoredLevel {
        let (w, h) = ((prev.w / 2).max(1), (prev.h / 2).max(1));
        let mut px = vec![[0u8; 4]; w * h];
        let simd_w = if prev.w >= 8 { (w / 4) * 4 } else { 0 };
        cfg_select! {
            simd => {
                use fearless_simd::{prelude::*, u8x16, u16x8, u64x2};
                fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                    let bias = u16x8::splat(simd, 2);
                    for y in 0..h {
                        let a = &prev.px[y * 2 * prev.w..(y * 2 + 1) * prev.w];
                        let by = (y * 2 + 1).min(prev.h - 1);
                        let b = &prev.px[by * prev.w..(by + 1) * prev.w];
                        let dst = &mut px[y * w..(y + 1) * w];
                        for (chunk_idx, out) in dst[..simd_w].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            let i = chunk_idx * 8;
                            let (a0_lo, a0_hi) = u8x16::from_slice(simd, a[i..i + 4].as_flattened()).widen();
                            let (b0_lo, b0_hi) = u8x16::from_slice(simd, b[i..i + 4].as_flattened()).widen();
                            let (a1_lo, a1_hi) = u8x16::from_slice(simd, a[i + 4..i + 8].as_flattened()).widen();
                            let (b1_lo, b1_hi) = u8x16::from_slice(simd, b[i + 4..i + 8].as_flattened()).widen();
                            let v0 = u64x2::from_bytes((a0_lo + b0_lo).to_bytes());
                            let v1 = u64x2::from_bytes((a0_hi + b0_hi).to_bytes());
                            let v2 = u64x2::from_bytes((a1_lo + b1_lo).to_bytes());
                            let v3 = u64x2::from_bytes((a1_hi + b1_hi).to_bytes());
                            let even01 = u16x8::from_bytes(v0.zip_low(v1).to_bytes());
                            let odd01 = u16x8::from_bytes(v0.zip_high(v1).to_bytes());
                            let even23 = u16x8::from_bytes(v2.zip_low(v3).to_bytes());
                            let odd23 = u16x8::from_bytes(v2.zip_high(v3).to_bytes());
                            let s01 = (even01 + odd01 + bias) >> 2;
                            let s23 = (even23 + odd23 + bias) >> 2;
                            s01.narrow(s23).store_slice(out.as_flattened_mut());
                        }
                        for (x, out) in dst[simd_w..].iter_mut().enumerate() {
                            *out = box_avg_scalar(a, b, prev.w, simd_w + x);
                        }
                    }
                });
            }
            _ => {
                let _ = simd_w;
                for y in 0..h {
                    let a = &prev.px[y * 2 * prev.w..(y * 2 + 1) * prev.w];
                    let by = (y * 2 + 1).min(prev.h - 1);
                    let b = &prev.px[by * prev.w..(by + 1) * prev.w];
                    let dst = &mut px[y * w..(y + 1) * w];
                    for (x, out) in dst.iter_mut().enumerate() {
                        *out = box_avg_scalar(a, b, prev.w, x);
                    }
                }
            }
        }
        let level = Level { w, h, px };
        #[cfg(feature = "gpu-prototype")]
        let level = StoredLevel::new(level);
        level
    }

    #[inline]
    pub(crate) fn mip_level(&self, idx: usize) -> &Level {
        self.stored_level(idx)
    }

    #[inline]
    pub(crate) fn stored_level(&self, idx: usize) -> &StoredLevel {
        let idx = idx.min(self.max_mip as usize);
        if idx == 0 {
            return &self.base;
        }
        self.mips.get().and_then(|mips| mips[idx - 1].get()).unwrap_or_else(|| self.build_mips(idx))
    }

    pub fn size(&self) -> (usize, usize) {
        (self.base.w, self.base.h)
    }

    /// Share the mip and minification thresholds between the scalar and four-pixel samplers.
    #[inline]
    pub(crate) fn level(&self, mag: Filter, min: Filter, lambda: f32) -> (&Level, Filter) {
        let (level, filter) = self.level_index(mag, min, lambda);
        (self.mip_level(level), filter)
    }

    /// The number of the level for `mip_level`, and how to sample it.
    #[inline]
    pub(crate) fn level_index(&self, mag: Filter, min: Filter, lambda: f32) -> (usize, Filter) {
        let filter = if lambda > 0.0 { min } else { mag };
        // WebGPU also uses this index to identify cached uploads.
        let level = if lambda > 0.5 && self.max_mip != 0 {
            ((lambda + 0.5).ceil() as usize - 1).min(self.max_mip as usize)
        } else {
            0
        };
        (level, filter)
    }

    /// Select the mip level and filter directly from squared Jacobian norm `rho2` without `log2`.
    #[inline(always)]
    pub(crate) fn level_from_rho2(&self, mag: Filter, min: Filter, rho2: f64) -> (&Level, Filter) {
        let (level, filter) = self.level_index_from_rho2(mag, min, rho2);
        (self.mip_level(level), filter)
    }

    /// The GPU needs the same thresholds without materializing each level.
    #[inline(always)]
    pub(crate) fn level_index_from_rho2(&self, mag: Filter, min: Filter, rho2: f64) -> (usize, Filter) {
        if rho2 <= 1.0 {
            (0, mag)
        } else if rho2 <= 2.0 || self.max_mip == 0 {
            (0, min)
        } else {
            let exp = (((rho2.to_bits() - 1) >> 52) as i32) - 1022;
            ((exp >> 1).min(self.max_mip as i32) as usize, min)
        }
    }

    /// Sample a pre-selected mip `level` with `filter` at normalized `(u, v)`.
    #[inline(always)]
    pub(crate) fn sample_level(l: &Level, filter: Filter, u: f32, v: f32) -> [f32; 4] {
        #[inline(always)]
        fn texel(l: &Level, x: i64, y: i64) -> [f32; 4] {
            let p = l.px[(y.clamp(0, l.h as i64 - 1) as usize) * l.w + x.clamp(0, l.w as i64 - 1) as usize];
            p.map(|c| c as f32 / 255.0)
        }
        let (tx, ty) = (u * l.w as f32, v * l.h as f32);
        match filter {
            Filter::Nearest => texel(l, tx.floor() as i64, ty.floor() as i64),
            Filter::Linear => {
                let (x, y) = (tx - 0.5, ty - 0.5);
                let (x0, y0) = (x.floor(), y.floor());
                let (fx, fy) = (x - x0, y - y0);
                let (x0, y0) = (x0 as i64, y0 as i64);
                let (max_x, max_y) = (l.w as i64 - 1, l.h as i64 - 1);
                let (xi0, xi1) = (x0.clamp(0, max_x) as usize, (x0 + 1).clamp(0, max_x) as usize);
                let (r0, r1) = (y0.clamp(0, max_y) as usize * l.w, (y0 + 1).clamp(0, max_y) as usize * l.w);
                let (pa, pb, pc, pd) = (l.px[r0 + xi0], l.px[r0 + xi1], l.px[r1 + xi0], l.px[r1 + xi1]);
                cfg_select! {
                    simd => {
                        use fearless_simd::prelude::*;
                        use fearless_simd::{f32x4, u32x4};
                        fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                            let inv = f32x4::splat(simd, 255.0);
                            let load = |p: [u8; 4]| {
                                u32x4::from_slice(simd, &[p[0] as u32, p[1] as u32, p[2] as u32, p[3] as u32])
                                    .to_float::<f32x4<_>>()
                                    / inv
                            };
                            let (a, b, c, d) = (load(pa), load(pb), load(pc), load(pd));
                            let (gx, hx) = (f32x4::splat(simd, 1.0 - fx), f32x4::splat(simd, fx));
                            let (gy, hy) = (f32x4::splat(simd, 1.0 - fy), f32x4::splat(simd, fy));
                            let top = a * gx + b * hx;
                            let bot = c * gx + d * hx;
                            (top * gy + bot * hy).to_array()
                        })
                    }
                    _ => {
                        let load = |p: [u8; 4]| p.map(|c| c as f32 / 255.0);
                        let (a, b, c, d) = (load(pa), load(pb), load(pc), load(pd));
                        std::array::from_fn(|k| {
                            (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy
                        })
                    }
                }
            }
        }
    }

    /// Sample at normalized `(u, v)`. `lambda` is log2 of texels per pixel: `> 0` minifies with
    /// `min` (and picks the nearest mip level, `*_MIPMAP_NEAREST`), otherwise `mag` applies.
    #[inline(always)]
    pub fn sample(&self, u: f32, v: f32, mag: Filter, min: Filter, lambda: f32) -> [f32; 4] {
        let (l, filter) = self.level(mag, min, lambda);
        Self::sample_level(l, filter, u, v)
    }
}

#[inline(always)]
fn box_avg_scalar(a: &[[u8; 4]], b: &[[u8; 4]], src_w: usize, x: usize) -> [u8; 4] {
    let i = x * 2;
    let j = (i + 1).min(src_w - 1);
    let pixels = [a[i], a[j], b[i], b[j]].map(u32::from_ne_bytes);
    // Sum alternate bytes in independent 16-bit lanes. Four
    // samples plus the rounding bias fit in ten bits.
    let average = |shift: u32| {
        const MASK: u32 = 0x00ff_00ff;
        let sum: u32 = pixels.iter().map(|p| (p >> shift) & MASK).sum();
        ((sum + 0x0002_0002) >> 2) & MASK
    };
    (average(0) | (average(8) << 8)).to_ne_bytes()
}

/// Exact `round(c * a / 255) = (c * a + 127) / 255` without integer division.
#[inline(always)]
pub(crate) fn premultiply_pixel(p: [u8; 4]) -> [u8; 4] {
    let a = p[3];
    if a == 255 {
        p
    } else if a == 0 {
        [0, 0, 0, 0]
    } else {
        let a = a as u32;
        let m = |c: u8| {
            let t = c as u32 * a + 127;
            ((t + 1 + (t >> 8)) >> 8) as u8
        };
        [m(p[0]), m(p[1]), m(p[2]), p[3]]
    }
}

/// Premultiply decoded pixels in place, or read them from an equally sized host
/// buffer. Opaque blocks need only a copy in the latter case.
#[inline]
fn premultiply(px: &mut [[u8; 4]], source: Option<&[[u8; 4]]>) -> bool {
    debug_assert!(source.is_none_or(|src| src.len() == px.len()));
    let mut opaque = true;
    cfg_select! {
        simd => {
            use fearless_simd::{prelude::*, u8x16, u16x8};
            fearless_simd::dispatch!(fearless_simd::Level::baseline(), simd => {
                let spread = u8x16::from_slice(
                    simd,
                    &[3, 3, 3, 255, 7, 7, 7, 255, 11, 11, 11, 255, 15, 15, 15, 255],
                );
                let keep_alpha = u8x16::from_slice(
                    simd,
                    &[0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255],
                );
                let c127 = u16x8::splat(simd, 127);
                let c1 = u16x8::splat(simd, 1);
                let (blocks, tail) = px.as_chunks_mut::<16>();
                let input = source.map(|src| {
                    let (input, rest) = src.as_chunks::<16>();
                    tail.copy_from_slice(rest);
                    input
                });
                for (i, block) in blocks.iter_mut().enumerate() {
                    let src = input.map(|blocks| &blocks[i]);
                    let (chunks, _) = src.unwrap_or(block).as_chunks::<4>();
                    let v0 = u8x16::from_slice(simd, chunks[0].as_flattened());
                    let v1 = u8x16::from_slice(simd, chunks[1].as_flattened());
                    let v2 = u8x16::from_slice(simd, chunks[2].as_flattened());
                    let v3 = u8x16::from_slice(simd, chunks[3].as_flattened());
                    // In place, checking every block can avoid stores. When copying
                    // we must write every pixel, so stop checking once opacity is known.
                    if opaque || src.is_none() {
                        let lanes = (v0 & v1 & v2 & v3).to_array();
                        if (lanes[3] & lanes[7] & lanes[11] & lanes[15]) == 255 {
                            if let Some(src) = src {
                                *block = *src;
                            }
                            continue;
                        }
                        opaque = false;
                    }
                    for (v, dst) in [v0, v1, v2, v3].into_iter().zip(block.as_chunks_mut::<4>().0) {
                        // A multiplier of 255 leaves the alpha lane unchanged.
                        let a = v.swizzle_dyn_precise(spread) | keep_alpha;
                        let (v_lo, v_hi) = v.widen();
                        let (a_lo, a_hi) = a.widen();
                        let t_lo = v_lo * a_lo + c127;
                        let r_lo = (t_lo + c1 + (t_lo >> 8)) >> 8;
                        let t_hi = v_hi * a_hi + c127;
                        let r_hi = (t_hi + c1 + (t_hi >> 8)) >> 8;
                        r_lo.narrow(r_hi).store_slice(dst.as_flattened_mut());
                    }
                }
                for p in tail {
                    if p[3] != 255 {
                        opaque = false;
                        *p = premultiply_pixel(*p);
                    }
                }
            });
        }
        _ => {
            if let Some(src) = source {
                let mut alpha_and = 255u8;
                for (p, dst) in src.iter().zip(px) {
                    alpha_and &= p[3];
                    *dst = premultiply_pixel(*p);
                }
                return alpha_and == 255;
            }
            for block in px.chunks_mut(16) {
                if block.iter().fold(255, |alpha, p| alpha & p[3]) != 255 {
                    opaque = false;
                    for p in block {
                        *p = premultiply_pixel(*p);
                    }
                }
            }
        }
    }
    opaque
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_levels(tex: &Texture) -> Vec<&Level> {
        (0..=tex.max_mip).map(|i| tex.mip_level(i as usize)).collect()
    }

    fn png_tile(color: png::ColorType, depth: png::BitDepth, trns: Option<&[u8]>, pixels: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 5, 3);
            encoder.set_color(color);
            encoder.set_depth(depth);
            if color == png::ColorType::Indexed {
                encoder.set_palette([12, 34, 56, 78, 90, 123].as_slice());
            }
            if let Some(key) = trns {
                encoder.set_trns(key);
            }
            encoder.write_header().unwrap().write_image_data(pixels).unwrap();
        }
        bytes
    }

    #[test]
    fn decoded_raster_matches_upload_at_every_mip_level() {
        use png::BitDepth::{Eight, Sixteen};
        use png::ColorType::{Grayscale, GrayscaleAlpha, Indexed, Rgb, Rgba};
        let rgb: Vec<u8> = (0..45).map(|i| (i * 73) as u8).collect();
        let key = [0, rgb[0], 0, rgb[1], 0, rgb[2]];
        for bytes in [
            png_tile(Rgb, Eight, None, &rgb),
            png_tile(Rgb, Eight, Some(&key), &rgb),
            png_tile(Rgb, Sixteen, None, &rgb.repeat(2)),
            png_tile(Rgba, Eight, None, &rgb.repeat(2)[..60]),
            png_tile(Indexed, Eight, None, &[0, 1, 1, 0, 1].repeat(3)),
            png_tile(Indexed, Eight, Some(&[0, 128]), &[0, 1, 1, 0, 1].repeat(3)),
            png_tile(Grayscale, Eight, None, &rgb[..15]),
            png_tile(GrayscaleAlpha, Eight, None, &rgb[..30]),
        ] {
            let expected = Texture::new(&Image::decode(&bytes).unwrap(), true);
            let actual = Texture::decode_tile(&bytes).unwrap();
            assert_eq!(expected.is_opaque(), actual.is_opaque());
            // Mipmaps stay deferred until a minified level is requested.
            assert!(actual.mips.get().is_none());
            let (el, al) = (all_levels(&expected), all_levels(&actual));
            assert_eq!(el.len(), al.len());
            for (a, b) in el.iter().zip(&al) {
                assert_eq!((a.w, a.h), (b.w, b.h));
                assert_eq!(a.px, b.px);
            }
        }
        let keyed = Texture::decode_tile(&png_tile(Rgb, Eight, Some(&key), &rgb)).unwrap();
        assert!(!keyed.is_opaque());
        assert_eq!(keyed.base.px[0], [0; 4]);
        assert_eq!(keyed.base.px[1], [rgb[3], rgb[4], rgb[5], 255]);
        let tile = png_tile(Rgb, Eight, None, &rgb);
        assert!(Texture::decode_tile(&tile[..tile.len() / 2]).is_none());
        assert!(Texture::decode_tile(b"\x89PNG").is_none());

        // Direct JPEG and WebP decode paths match `Texture::new(Image::decode(...))` at every mip level.
        let mut rgba = Vec::with_capacity(5 * 3 * 4);
        for chunk in rgb.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
        }
        let jpg = crate::encode_jpeg(&rgba, 5, 3, 90).unwrap();
        let webp_opaque = crate::encode_webp(&rgba, 5, 3).unwrap();
        let mut rgba_alpha = rgba.clone();
        rgba_alpha[3] = 128;
        let webp_alpha = crate::encode_webp(&rgba_alpha, 5, 3).unwrap();
        let lossy = crate::encode_webp_lossy(&rgba, 5, 3, 75).unwrap();
        let lossy_alpha = crate::encode_webp_lossy(&rgba_alpha, 5, 3, 75).unwrap();
        for bytes in [jpg, webp_opaque, webp_alpha, lossy, lossy_alpha] {
            let expected = Texture::new(&Image::decode(&bytes).unwrap(), true);
            let actual = Texture::decode_tile(&bytes).unwrap();
            assert_eq!(expected.is_opaque(), actual.is_opaque());
            let (el, al) = (all_levels(&expected), all_levels(&actual));
            assert_eq!(el.len(), al.len());
            for (a, b) in el.iter().zip(&al) {
                assert_eq!((a.w, a.h), (b.w, b.h));
                assert_eq!(a.px, b.px);
            }
        }
        // Verify division-free premultiplication matches `(c * a + 127) / 255` for all 65,536 pairs
        // across both the scalar tail and 4-pixel / 16-pixel SIMD paths.
        let mut all_rgba = Vec::with_capacity(65_536 * 4);
        let mut all_px = Vec::with_capacity(65_536);
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                let p = [c, c.wrapping_mul(3), c.wrapping_add(a), a];
                all_rgba.extend_from_slice(&p);
                all_px.push(p);
            }
        }
        let tex_batch = Texture::from_rgba(256, 256, &all_rgba, false);
        assert!(!tex_batch.is_opaque());
        assert!(!premultiply(&mut all_px, None));
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                let idx = a as usize * 256 + c as usize;
                let expected = [
                    ((c as u32 * a as u32 + 127) / 255) as u8,
                    ((c.wrapping_mul(3) as u32 * a as u32 + 127) / 255) as u8,
                    ((c.wrapping_add(a) as u32 * a as u32 + 127) / 255) as u8,
                    a,
                ];
                assert_eq!(tex_batch.base.px[idx], expected);
                assert_eq!(all_px[idx], expected);
                let tex = Texture::from_rgba(1, 1, &[c, 0, 0, a], false);
                assert_eq!(tex.is_opaque(), a == 255);
                assert_eq!(tex.base.px[0], [expected[0], 0, 0, a]);
            }
        }
        let mut opaque_px = vec![[12, 34, 56, 255]; 35];
        assert!(premultiply(&mut opaque_px, None));
        assert!(Texture::from_rgba(35, 1, opaque_px.as_flattened(), false).is_opaque());
    }

    #[test]
    fn premultiplication_handles_one_translucent_pixel_in_an_opaque_tile() {
        // Two 16-pixel blocks and a scalar tail. Move the only translucent
        // pixel through every lane, leaving the other block opaque.
        for i in 0..35 {
            let mut src = [[101, 76, 250, 255]; 35];
            src[i][3] = 73;
            let expected = src.map(premultiply_pixel);
            let from_host = Texture::from_rgba(7, 5, src.as_flattened(), true);
            assert!(!from_host.is_opaque());
            assert_eq!(from_host.base.px, expected);
            assert!(!premultiply(&mut src, None));
            assert_eq!(src, expected);
        }
    }

    #[test]
    fn empty_texture_has_only_the_base_level() {
        let tex = Texture::from_level(Level { w: 0, h: 0, px: Vec::new() }, true);
        assert!(std::ptr::eq(tex.stored_level(usize::MAX), &tex.base));
    }

    #[test]
    fn mipmaps_grow_only_to_the_requested_level() {
        let tex = Texture::from_premultiplied(512, 512, vec![[42; 4]; 512 * 512], true);
        let base = 4 * 512 * 512;
        let half = 4 * 256 * 256;
        assert_eq!(tex.bytes(), base);
        let (first, _) = tex.level(Filter::Nearest, Filter::Linear, 1.0);
        assert_eq!((first.w, first.h), (256, 256));
        assert_eq!(tex.bytes(), base + half);

        // A projected view can jump over a level, then sample a finer one again.
        let (third, _) = tex.level_from_rho2(Filter::Nearest, Filter::Linear, 64.0);
        assert_eq!((third.w, third.h), (64, 64));
        let through_third = base + half + 4 * (128 * 128 + 64 * 64);
        assert_eq!(tex.bytes(), through_third);
        assert!(std::ptr::eq(first, tex.mip_level(1)));
        assert!(std::ptr::eq(third, tex.mip_level(3)));
        assert_eq!(tex.bytes(), through_third);
    }

    #[test]
    fn mip_index_matches_the_uploaded_level_without_generating_pixels() {
        for (w, h, enabled, last) in [(19, 3, true, 4), (1, 17, true, 4), (1, 1, true, 0), (16, 16, false, 0)] {
            let tex = Texture::from_premultiplied(w, h, vec![[0; 4]; w * h], enabled);
            for lambda in [last as f32 + 1.0, f32::INFINITY] {
                let (idx, filter) = tex.level_index(Filter::Nearest, Filter::Linear, lambda);
                assert_eq!(idx, last);
                assert!(filter == Filter::Linear);
                assert!(tex.mips.get().is_none());
            }
            let level = tex.mip_level(usize::MAX);
            assert!(std::ptr::eq(level, tex.mip_level(last)));
            assert_eq!((level.w, level.h), if enabled { (1, 1) } else { (w, h) });
        }
    }

    #[test]
    fn mipmaps_round_each_channel_independently() {
        for (w, h) in [(1, 17), (19, 1), (2, 2), (9, 7), (17, 9), (64, 64)] {
            let px = (0..w * h).map(|i| [(i * 131) as u8, 255, (i * 31 + i / w) as u8, (i * 73) as u8]).collect();
            let texture = Texture::from_level(Level { w, h, px }, true);
            assert!(texture.mips.get().is_none());
            // Sampling at level 0 does not materialize mipmaps.
            let _ = texture.level(Filter::Linear, Filter::Linear, 0.0);
            assert!(texture.mips.get().is_none());
            for pair in all_levels(&texture).windows(2) {
                let (src, dst) = (pair[0], pair[1]);
                assert_eq!((dst.w, dst.h), ((src.w / 2).max(1), (src.h / 2).max(1)));
                for y in 0..dst.h {
                    for x in 0..dst.w {
                        let get = |dx: usize, dy: usize| {
                            src.px[(y * 2 + dy).min(src.h - 1) * src.w + (x * 2 + dx).min(src.w - 1)]
                        };
                        let s = [get(0, 0), get(1, 0), get(0, 1), get(1, 1)];
                        let expected =
                            std::array::from_fn(|k| ((s.iter().map(|p| p[k] as u32).sum::<u32>() + 2) / 4) as u8);
                        assert_eq!(dst.px[y * dst.w + x], expected);
                    }
                }
            }
        }
    }

    #[test]
    fn oversized_png_header_is_rejected() {
        let mut bytes = png_tile(png::ColorType::Rgb, png::BitDepth::Eight, None, &[7; 45]);
        // Claim 40,000 x 40,000 pixels and repair the checksum of the header.
        for at in [16, 20] {
            bytes[at..at + 4].copy_from_slice(&40_000u32.to_be_bytes());
        }
        let mut crc = !0u32;
        for &byte in &bytes[12..29] {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = crc >> 1 ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            }
        }
        bytes[29..33].copy_from_slice(&(!crc).to_be_bytes());
        assert!(Image::decode(&bytes).is_none());
        assert!(Texture::decode_tile(&bytes).is_none());
        assert!(matches!(ml2d_png::decode_rgba8(&bytes, 1 << 20), Err(ml2d_png::Error::TooLarge)));
    }

    #[test]
    fn large_sprite_sheets_decode() {
        // Above the codecs' own default of 4,194,304 pixels.
        let (w, h) = (2304, 2048);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [(i / 97) as u8, (i % w) as u8, (i / w) as u8, 255]).collect();
        for bytes in [crate::encode_png(&rgba, w, h).unwrap(), crate::encode_webp(&rgba, w, h).unwrap()] {
            let image = Image::decode(&bytes).unwrap();
            assert_eq!((image.w, image.h), (w as usize, h as usize));
            assert!(image.data == rgba);
            assert!(Texture::decode_tile(&bytes).is_some());
        }
        let lossy = crate::encode_webp_lossy(&rgba, w, h, 80).unwrap();
        assert!(Image::decode(&lossy).is_some());
    }

    #[test]
    fn lossy_webp_decodes_directly_into_a_tile() {
        // Solid 4x4 RGB (127, 0, 0) encoded with cwebp in lossy mode.
        let bytes = include_bytes!("../tests/solid-lossy.webp");
        assert!(ml2d_webp::decode_rgba8(bytes).is_some());
        let img = Image::decode(bytes).unwrap();
        assert_eq!((img.w, img.h), (4, 4));
        let tex = Texture::decode_tile(bytes).unwrap();
        assert_eq!(tex.base.px.as_flattened(), img.data);
        assert!(tex.is_opaque());
        assert!(img.data[0] > 100 && img.data[1] < 10 && img.data[2] < 10);
    }

    /// Decodes whatever files `MLR_DECODE_FILES` (comma-separated) points at.
    #[test]
    fn decode_files() {
        for path in std::env::var("MLR_DECODE_FILES").unwrap_or_default().split(',').filter(|p| !p.is_empty()) {
            let img = Image::decode(&std::fs::read(path).unwrap()).unwrap_or_else(|| panic!("decode {path}"));
            assert_eq!(img.data.len(), img.w * img.h * 4);
            eprintln!("{path}: {}x{}", img.w, img.h);
        }
    }
}
