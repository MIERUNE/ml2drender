//! RGBA8 PNG encoding for static images and raster exports.

use crate::Error;
use fdeflate::{Compressor, StoredOnlyCompressor};
use std::io::{self, Cursor};

/// Lossless PNG of row-major RGBA8 pixels, e.g. the output of [`crate::Renderer::render`].
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    // PNG dimensions are positive 31-bit integers. Check before indexing the
    // first row or converting the stride to usize on wasm32.
    if !(1..=i32::MAX as u32).contains(&width)
        || !(1..=i32::MAX as u32).contains(&height)
        || u64::from(width) * u64::from(height) * 4 != rgba.len() as u64
    {
        return Err(Error::ImageEncoding(format!("{} bytes is not {width}x{height} RGBA", rgba.len())));
    }
    let zlib = compress(rgba, width as usize * 4).map_err(|e| Error::ImageEncoding(e.to_string()))?;
    write_png(&zlib, width, height, i32::MAX as usize).map_err(|e| Error::ImageEncoding(e.to_string()))
}

// Match png's Fastest mode (Up + fdeflate), but append the compressor's
// frequent small writes directly to a Vec. Only stored blocks need seeking.
fn compress(rgba: &[u8], stride: usize) -> io::Result<Vec<u8>> {
    let mut compressor = Compressor::new(Vec::new())?;
    let mut line = vec![0; stride + 1];
    line[0] = 2; // Up: subtract the byte above, or zero on the first row.
    let (mut prev, rest) = rgba.split_at(stride);
    line[1..].copy_from_slice(prev);
    compressor.write_data(&line)?;
    for row in rest.chunks_exact(stride) {
        for ((dst, &x), &above) in line[1..].iter_mut().zip(row).zip(prev) {
            *dst = x.wrapping_sub(above);
        }
        compressor.write_data(&line)?;
        prev = row;
    }
    let mut compressed = compressor.finish()?;
    let filtered_len = rgba.len() + rgba.len() / stride;
    if compressed.len() > StoredOnlyCompressor::<()>::compressed_size(filtered_len) {
        // Reuse the allocation for incompressible images. Stored rows have
        // filter type 0 and carry the original pixels.
        compressed.clear();
        let mut stored = StoredOnlyCompressor::new(Cursor::new(compressed))?;
        for row in rgba.chunks_exact(stride) {
            stored.write_data(&[0])?;
            stored.write_data(row)?;
        }
        return Ok(stored.finish()?.into_inner());
    }
    Ok(compressed)
}

fn write_png(zlib: &[u8], width: u32, height: u32, chunk_size: usize) -> Result<Vec<u8>, png::EncodingError> {
    // Signature, IHDR and IEND take 45 bytes. Each IDAT adds a length, type and CRC.
    let mut bytes = Vec::with_capacity(45 + zlib.len() + 12 * zlib.len().div_ceil(chunk_size));
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    for chunk in zlib.chunks(chunk_size) {
        writer.write_chunk(png::chunk::IDAT, chunk)?;
    }
    writer.finish()?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(pixels: &[u8], w: u32, h: u32, compression: png::Compression) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(compression);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        bytes
    }

    #[test]
    fn png_matches_fastest_for_up_filter_and_stored_blocks() {
        let mut seed = 5_u32;
        // A filtered 64px row is 257 bytes. 255 rows exactly fill a stored block.
        for (w, h) in [(1, 1), (1, 129), (213, 1), (63, 17), (64, 254), (64, 255), (64, 256), (65, 512)] {
            let len = (w * h * 4) as usize;
            let mut pixels: Vec<_> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                })
                .collect();
            for noise in [true, false] {
                if !noise {
                    // Repeated rows with occasional positive and negative deltas.
                    for (y, row) in pixels.chunks_exact_mut(w as usize * 4).enumerate() {
                        row.fill(if y % 8 == 0 { 255 } else { 1 });
                    }
                }
                let bytes = encode_png(&pixels, w, h).unwrap();
                assert_eq!(bytes, reference(&pixels, w, h, png::Compression::Fastest));
                if (w, h) == (64, 256) {
                    assert_eq!(bytes == reference(&pixels, w, h, png::Compression::NoCompression), noise);
                }
            }
        }
    }

    #[test]
    fn png_split_idat_preserves_one_zlib_stream() {
        let pixels = [247, 19, 0, 127].repeat(15);
        let compressed = compress(&pixels, 5 * 4).unwrap();
        assert!(compressed.len() > 7);
        let bytes = write_png(&compressed, 5, 3, 7).unwrap();
        let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().unwrap();
        let mut decoded = vec![0; pixels.len()];
        reader.next_frame(&mut decoded).unwrap();
        assert_eq!(decoded, pixels);
    }

    #[test]
    fn png_rejects_invalid_dimensions_before_allocating_rows() {
        for (w, h) in [(0, 1), (1, 0), (1 << 31, 1 << 31), (u32::MAX, u32::MAX)] {
            assert!(matches!(encode_png(&[], w, h), Err(Error::ImageEncoding(_))));
        }
    }
}
