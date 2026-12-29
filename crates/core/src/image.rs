//! Image decoding and GL-like textures (premultiplied on upload, optional mipmaps,
//! LINEAR / NEAREST filtering with clamp-to-edge).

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
            decode_png(png_reader(bytes)?)
        } else if bytes.starts_with(&[0xff, 0xd8]) {
            decode_jpeg(bytes)
        } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            decode_webp(bytes)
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

fn decode_webp(bytes: &[u8]) -> Option<Image> {
    let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = dec.dimensions();
    let mut buf = vec![0; dec.output_buffer_size()?];
    dec.read_image(&mut buf).ok()?;
    let data = if dec.has_alpha() {
        buf
    } else {
        buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
    };
    Some(Image { w: w as usize, h: h as usize, data })
}

fn png_reader(bytes: &[u8]) -> Option<png::Reader<std::io::Cursor<&[u8]>>> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    dec.read_info().ok()
}

fn decode_png(mut reader: png::Reader<std::io::Cursor<&[u8]>>) -> Option<Image> {
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let data = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => {
            buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return None,
    };
    Some(Image { w: info.width as usize, h: info.height as usize, data })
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

pub struct Texture {
    base: Level,
    mipmaps: bool,
    opaque: bool,
    mips: std::cell::OnceCell<Vec<Level>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Linear,
    Nearest,
}

impl Texture {
    pub(crate) fn bytes(&self) -> usize {
        self.base.px.len() * 4 + self.mips.get().map_or(0, |ms| ms.iter().map(|l| l.px.len() * 4).sum::<usize>())
    }

    #[inline]
    pub(crate) fn is_opaque(&self) -> bool {
        self.opaque
    }

    /// Decode a raster tile directly into its first mip level when possible.
    pub(crate) fn decode_tile(bytes: &[u8]) -> Option<Self> {
        let img = if bytes.starts_with(b"\x89PNG") {
            let mut reader = png_reader(bytes)?;
            // Check the expanded frame. A PNG with a transparent RGB key
            // (tRNS) decodes to RGBA and still needs premultiplication.
            match reader.output_color_type() {
                (png::ColorType::Rgb, png::BitDepth::Eight) => {
                    let n = reader.output_buffer_size()? / 3;
                    let mut px = Vec::new();
                    px.try_reserve_exact(n).ok()?;
                    px.resize(n, [0; 4]);
                    let info = reader.next_frame(px.as_flattened_mut()).ok()?;
                    px.truncate(info.buffer_size() / 3);
                    // Expand from the end so writes cannot touch unread triples.
                    for i in (0..px.len()).rev() {
                        let rgb = &px.as_flattened()[3 * i..][..3];
                        px[i] = [rgb[0], rgb[1], rgb[2], 255];
                    }
                    drop(reader);
                    return Some(Self::from_level_opaque(
                        Level { w: info.width as usize, h: info.height as usize, px },
                        true,
                        true,
                    ));
                }
                (png::ColorType::Rgba, png::BitDepth::Eight) => {
                    let n = reader.output_buffer_size()? / 4;
                    let mut px = Vec::new();
                    px.try_reserve_exact(n).ok()?;
                    px.resize(n, [0; 4]);
                    let info = reader.next_frame(px.as_flattened_mut()).ok()?;
                    px.truncate(info.buffer_size() / 4);
                    drop(reader);
                    let opaque = premultiply_in_place(&mut px);
                    return Some(Self::from_level_opaque(
                        Level { w: info.width as usize, h: info.height as usize, px },
                        true,
                        opaque,
                    ));
                }
                _ => decode_png(reader)?,
            }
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
            return Some(Self::from_level_opaque(Level { w: w.max(1), h: h.max(1), px }, true, true));
        } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?;
            let (w, h) = dec.dimensions();
            let (w, h) = (w as usize, h as usize);
            let buf_size = dec.output_buffer_size()?;
            if !dec.has_alpha() {
                let n = w.checked_mul(h)?;
                if buf_size != n.checked_mul(3)? {
                    return None;
                }
                let mut px = Vec::new();
                px.try_reserve_exact(n).ok()?;
                px.resize(n, [0; 4]);
                dec.read_image(&mut px.as_flattened_mut()[..buf_size]).ok()?;
                for i in (0..n).rev() {
                    let rgb = &px.as_flattened()[3 * i..][..3];
                    px[i] = [rgb[0], rgb[1], rgb[2], 255];
                }
                return Some(Self::from_level_opaque(Level { w: w.max(1), h: h.max(1), px }, true, true));
            }
            let n = w.checked_mul(h)?;
            if buf_size != n.checked_mul(4)? {
                return None;
            }
            let mut px = Vec::new();
            px.try_reserve_exact(n).ok()?;
            px.resize(n, [0; 4]);
            dec.read_image(&mut px.as_flattened_mut()[..buf_size]).ok()?;
            let opaque = premultiply_in_place(&mut px);
            return Some(Self::from_level_opaque(Level { w: w.max(1), h: h.max(1), px }, true, opaque));
        } else {
            Image::decode(bytes)?
        };
        Some(Self::new(&img, true))
    }

    /// `premultiplyAlpha` (rounded) on upload; `mipmaps` like `gl.generateMipmap` (box filter),
    /// generated lazily on the first minified sample.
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
        let mut opaque = true;
        let px = data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let a = p[3];
                if a == 255 {
                    *p
                } else {
                    opaque = false;
                    premultiply_pixel(*p)
                }
            })
            .collect();
        Self::from_level_opaque(Level { w: w.max(1), h: h.max(1), px }, mipmaps, opaque)
    }

    fn from_level_opaque(base: Level, mipmaps: bool, opaque: bool) -> Self {
        Texture { base, mipmaps, opaque, mips: std::cell::OnceCell::new() }
    }

    #[cfg(test)]
    fn from_level(base: Level, mipmaps: bool) -> Self {
        let opaque = base.px.iter().all(|p| p[3] == 255);
        Self::from_level_opaque(base, mipmaps, opaque)
    }

    #[inline(never)]
    fn build_mips(&self) -> Vec<Level> {
        let mut mips = Vec::new();
        let mut prev = &self.base;
        while prev.w > 1 || prev.h > 1 {
            let (w, h) = ((prev.w / 2).max(1), (prev.h / 2).max(1));
            let mut px = Vec::with_capacity(w * h);
            for y in 0..h {
                let row = |y: usize| &prev.px[y * prev.w..(y + 1) * prev.w];
                let a = row(y * 2);
                let b = row((y * 2 + 1).min(prev.h - 1));
                for x in 0..w {
                    let i = x * 2;
                    let j = (i + 1).min(prev.w - 1);
                    let pixels = [a[i], a[j], b[i], b[j]].map(u32::from_ne_bytes);
                    // Sum alternate bytes in independent 16-bit lanes. Four
                    // samples plus the rounding bias fit in ten bits.
                    let average = |shift: u32| {
                        const MASK: u32 = 0x00ff_00ff;
                        let sum: u32 = pixels.iter().map(|p| (p >> shift) & MASK).sum();
                        ((sum + 0x0002_0002) >> 2) & MASK
                    };
                    px.push((average(0) | (average(8) << 8)).to_ne_bytes());
                }
            }
            mips.push(Level { w, h, px });
            prev = mips.last().unwrap();
        }
        mips
    }

    #[inline]
    fn mip_level(&self, idx: usize) -> &Level {
        if idx == 0 || !self.mipmaps || (self.base.w == 1 && self.base.h == 1) {
            return &self.base;
        }
        let mips = self.mips.get_or_init(|| self.build_mips());
        &mips[(idx - 1).min(mips.len() - 1)]
    }

    pub fn size(&self) -> (usize, usize) {
        (self.base.w, self.base.h)
    }

    /// Share the mip and minification thresholds between the scalar and four-pixel samplers.
    #[inline]
    pub(crate) fn level(&self, mag: Filter, min: Filter, lambda: f32) -> (&Level, Filter) {
        let filter = if lambda > 0.0 { min } else { mag };
        if lambda <= 0.5 || !self.mipmaps {
            return (&self.base, filter);
        }
        let level = (lambda + 0.5).ceil() as usize - 1;
        (self.mip_level(level), filter)
    }

    /// Select the mip level and filter directly from squared Jacobian norm `rho2` without `log2`.
    #[inline(always)]
    pub(crate) fn level_from_rho2(&self, mag: Filter, min: Filter, rho2: f64) -> (&Level, Filter) {
        if rho2 <= 1.0 {
            (&self.base, mag)
        } else if rho2 <= 2.0 || !self.mipmaps {
            (&self.base, min)
        } else {
            let exp = (((rho2.to_bits() - 1) >> 52) as i32) - 1022;
            let level = (exp >> 1) as usize;
            (self.mip_level(level), min)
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
                    any(
                        all(target_arch = "wasm32", target_feature = "simd128"),
                        target_arch = "x86_64",
                        all(target_endian = "little", target_arch = "aarch64", target_feature = "neon")
                    ) => {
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

#[inline]
fn premultiply_in_place(px: &mut [[u8; 4]]) -> bool {
    let mut opaque = true;
    for p in px {
        let a = p[3];
        if a != 255 {
            opaque = false;
            *p = premultiply_pixel(*p);
        }
    }
    opaque
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_levels(tex: &Texture) -> Vec<&Level> {
        let mut out = vec![&tex.base];
        if tex.mipmaps && (tex.base.w > 1 || tex.base.h > 1) {
            out.extend(tex.mips.get_or_init(|| tex.build_mips()).iter());
        }
        out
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
        for bytes in [jpg, webp_opaque, webp_alpha] {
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
        // Verify division-free premultiplication matches `(c * a + 127) / 255` for all 65,536 pairs.
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                let tex = Texture::from_rgba(1, 1, &[c, 0, 0, a], false);
                let expected = ((c as u32 * a as u32 + 127) / 255) as u8;
                assert_eq!(tex.base.px[0], [expected, 0, 0, a]);
            }
        }
    }

    #[test]
    fn mipmaps_round_each_channel_independently() {
        for (w, h) in [(1, 17), (19, 1), (2, 2), (9, 7), (64, 64)] {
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
