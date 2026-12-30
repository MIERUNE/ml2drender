#![no_main]
//! Replay WebP files directly. Other inputs describe RGBA pixels or repeated colors.
use ml2d_webp::{decode_rgba8, encode_rgba8};

fn roundtrip(pixels: &[[u8; 4]], width: usize, height: usize) {
    let bytes = encode_rgba8(pixels.as_flattened(), width as u32, height as u32).unwrap();
    let decoded = decode_rgba8(&bytes).unwrap();
    assert_eq!((decoded.width, decoded.height), (width, height));
    assert!(decoded.pixels == pixels);
}

#[unsafe(no_mangle)]
pub extern "C" fn LLVMFuzzerTestOneInput(data: *const u8, size: usize) -> i32 {
    if size == 0 {
        return -1;
    }
    // SAFETY: libFuzzer provides this nonempty buffer for the duration of the call.
    let input = unsafe { std::slice::from_raw_parts(data, size) };
    if input.starts_with(b"RIFF") {
        if let Some(image) = decode_rgba8(input) {
            assert_eq!(image.pixels.len(), image.width * image.height);
            // Limit the work added by re-encoding highly compressible seeds.
            if image.pixels.len() <= 65536 {
                roundtrip(&image.pixels, image.width, image.height);
            }
        }
    } else {
        let mut runs = Vec::new();
        let pixels = if input[0] & 1 == 0 {
            input[1..].as_chunks::<4>().0
        } else {
            for &[copies, r, g, b, a] in input[1..].as_chunks::<5>().0 {
                runs.extend(std::iter::repeat_n([r, g, b, a], copies as usize + 1));
                if runs.len() >= 8192 {
                    break;
                }
            }
            &runs
        };
        if pixels.is_empty() || pixels.len() > 16384 {
            return -1;
        }
        roundtrip(pixels, pixels.len(), 1);
    }
    0
}
