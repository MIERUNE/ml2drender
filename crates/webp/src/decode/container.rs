use super::{DecodedImage, lossless};

fn chunk<'a>(rest: &mut &'a [u8]) -> Option<(&'a [u8; 4], &'a [u8])> {
    let (kind, tail) = rest.split_first_chunk()?;
    let (len, tail) = tail.split_first_chunk()?;
    let size = u32::from_le_bytes(*len) as usize;
    let (payload, tail) = tail.split_at_checked(size)?;
    *rest = tail.get(size % 2..)?;
    Some((kind, payload))
}

/// Decode a still VP8, VP8L or extended WebP image, including exact alpha.
/// Returns `None` for unsupported or invalid data, failed reservations and
/// images larger than 4,194,304 pixels. Animation is unsupported.
pub fn decode_rgba8(bytes: &[u8]) -> Option<DecodedImage> {
    decode_rgba8_with_limit(bytes, 1 << 22)
}

/// [`decode_rgba8`] for images of up to `max_pixels` pixels.
pub fn decode_rgba8_with_limit(bytes: &[u8], max_pixels: usize) -> Option<DecodedImage> {
    let (riff, tail) = bytes.strip_prefix(b"RIFF")?.split_first_chunk()?;
    if u32::from_le_bytes(*riff) as usize != tail.len() {
        return None;
    }
    let mut rest = tail.strip_prefix(b"WEBP")?;
    let (mut kind, mut data) = chunk(&mut rest)?;
    let mut canvas = None;
    let mut alpha = None;
    if kind == b"VP8X" {
        let header = data.first_chunk::<10>()?;
        if header[0] & 2 != 0 {
            return None;
        }
        let size = |i| 1 + u32::from_le_bytes([header[i], header[i + 1], header[i + 2], 0]) as usize;
        let (w, h) = (size(4), size(7));
        if w.checked_mul(h)? > max_pixels {
            return None;
        }
        canvas = Some((w, h));
        let mut image = None;
        while !rest.is_empty() {
            let (id, body) = chunk(&mut rest)?;
            match id {
                b"VP8 " | b"VP8L" if image.is_none() => image = Some((id, body)),
                b"ALPH" if image.is_none() && alpha.is_none() && header[0] & 16 != 0 => alpha = Some(body),
                b"ANIM" | b"ANMF" | b"VP8X" | b"ALPH" | b"VP8 " | b"VP8L" => return None,
                _ => {} // metadata and unknown chunks
            }
        }
        (kind, data) = image?;
        if kind == b"VP8 " && (header[0] & 16 != 0) != alpha.is_some() {
            return None;
        }
    } else if !rest.is_empty() {
        return None;
    }
    match kind {
        b"VP8 " => {
            let mut out = crate::vp8::decode(data, canvas, max_pixels)?;
            if let Some(bytes) = alpha {
                apply_alpha(bytes, &mut out)?;
            }
            Some(out)
        }
        b"VP8L" if alpha.is_none() => {
            let (word, payload) = data.strip_prefix(&[0x2f])?.split_first_chunk()?;
            let d = u32::from_le_bytes(*word) as usize;
            let (w, h) = (1 + (d & 0x3fff), 1 + ((d >> 14) & 0x3fff));
            if d >> 29 != 0 || w * h > max_pixels || canvas.is_some_and(|c| c != (w, h)) {
                return None;
            }
            lossless(payload, w, h)
        }
        _ => None,
    }
}

fn apply_alpha(bytes: &[u8], image: &mut DecodedImage) -> Option<()> {
    let (&flags, body) = bytes.split_first()?;
    if flags >> 4 > 1 {
        return None;
    }
    let w = image.width;
    let pixels = &mut image.pixels;
    match flags & 3 {
        0 if body.len() == pixels.len() => {
            for (pixel, &v) in pixels.iter_mut().zip(body) {
                pixel[3] = v;
            }
        }
        1 => {
            let alpha = lossless(body, w, image.height)?;
            for (pixel, a) in pixels.iter_mut().zip(alpha.pixels) {
                pixel[3] = a[1];
            }
        }
        _ => return None,
    }
    let filter = (flags >> 2) & 3;
    if filter != 0 {
        for i in 1..pixels.len() {
            let pred = if i < w {
                pixels[i - 1][3]
            } else if i % w == 0 {
                pixels[i - w][3]
            } else {
                let left = pixels[i - 1][3];
                let top = pixels[i - w][3];
                match filter {
                    1 => left,
                    2 => top,
                    _ => (i16::from(left) + i16::from(top) - i16::from(pixels[i - w - 1][3])).clamp(0, 255) as u8,
                }
            };
            pixels[i][3] = pixels[i][3].wrapping_add(pred);
        }
    }
    Some(())
}
