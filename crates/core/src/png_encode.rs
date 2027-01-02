//! RGBA8 PNG encoding for static images and raster exports.

use crate::Error;

/// Lossless PNG of row-major RGBA8 pixels, e.g. the output of [`crate::Renderer::render`].
/// Fully opaque images are written as RGB. Transparency preserves all four channels.
pub fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, Error> {
    ml2d_png::encode_rgba8(rgba, width, height).map_err(|err| {
        Error::ImageEncoding(match err {
            ml2d_png::Error::Dimensions => format!("{} bytes is not {width}x{height} RGBA", rgba.len()),
            err => err.to_string(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn png_output_round_trips_through_the_renderer() {
        let mut pixels = [27, 81, 199, 255].repeat(65 * 5);
        for (offset, alpha) in [(0, 255), (65 * 3 + 63, 128), (65 * 3 + 63, 0), (65 * 5 - 1, 0)] {
            pixels[4 * offset + 3] = alpha;
            let bytes = encode_png(&pixels, 65, 5).unwrap();
            let expected = if alpha == 255 { png::ColorType::Rgb } else { png::ColorType::Rgba };
            let reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
            assert_eq!(reader.info().color_type, expected);
            let img = crate::image::Image::decode(&bytes).unwrap();
            assert_eq!((img.w, img.h), (65, 5));
            assert!(img.data == pixels);
            pixels[4 * offset + 3] = 255;
        }
    }

    #[test]
    fn png_rejects_a_mismatched_buffer_as_before() {
        let err = encode_png(&[0; 3], 1, 1).unwrap_err();
        std::assert_matches!(err, Error::ImageEncoding(msg) if msg == "3 bytes is not 1x1 RGBA");
    }

    #[test]
    fn png_rejects_invalid_dimensions_before_allocating_rows() {
        for (w, h) in [(0, 1), (1, 0), (1 << 31, 1 << 31), (u32::MAX, u32::MAX)] {
            std::assert_matches!(encode_png(&[], w, h), Err(Error::ImageEncoding(_)));
        }
    }
}
