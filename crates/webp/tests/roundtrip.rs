use image_webp::WebPDecoder;
use ml2d_webp::{Error, encode_rgba8};
use std::io::Cursor;

fn check(data: &[u8], w: u32, h: u32) -> Vec<u8> {
    let encoded = encode_rgba8(data, w, h).unwrap();
    let decoded = ml2d_webp::decode_rgba8(&encoded).unwrap();
    assert_eq!((decoded.width, decoded.height), (w as usize, h as usize));
    assert_eq!(decoded.pixels.as_flattened(), data);
    assert_eq!(&encoded[..4], b"RIFF");
    assert_eq!(&encoded[8..16], b"WEBPVP8L");
    let size = |at| u32::from_le_bytes(encoded[at..at + 4].try_into().unwrap()) as usize;
    assert_eq!(size(4) + 8, encoded.len());
    assert_eq!(size(16).next_multiple_of(2) + 20, encoded.len());
    if size(16) % 2 == 1 {
        assert_eq!(encoded.last(), Some(&0));
    }
    let alpha = data.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
    assert_eq!((encoded[24] & 16) != 0, alpha);
    let mut reader = WebPDecoder::new(Cursor::new(&encoded)).unwrap();
    assert_eq!(reader.dimensions(), (w, h));
    let mut actual = vec![0; reader.output_buffer_size().unwrap()];
    reader.read_image(&mut actual).unwrap();
    if !reader.has_alpha() {
        actual = actual.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
    }
    assert_eq!(actual.len(), data.len());
    let first = actual.iter().zip(data).position(|(a, b)| a != b);
    assert_eq!(first, None, "{w}x{h} first different byte");
    encoded
}

#[test]
fn rejects_invalid_inputs() {
    for (w, h) in [(0, 1), (1, 0), (1, 1), (u32::MAX, u32::MAX)] {
        assert_eq!(encode_rgba8(&[], w, h), Err(Error::Dimensions));
    }
    for (w, h) in [(16385, 1), (1, 16385)] {
        assert_eq!(encode_rgba8(&vec![0; 16385 * 4], w, h), Err(Error::Dimensions));
    }
    assert_eq!(encode_rgba8(&[0; 5], 1, 1), Err(Error::Dimensions));
}

#[test]
fn copy_lengths_and_alpha() {
    for n in [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 65, 127, 128, 129, 255, 256, 257, 4095, 4096, 4097,
        4098, 8194, 16383,
    ] {
        for color in [[0, 0, 0, 0], [0, 0, 0, 255], [1, 1, 1, 255], [241, 0, 177, 0], [42, 27, 11, 191]] {
            let data = color.repeat(n);
            check(&data, n as u32, 1);
            check(&data, 1, n as u32);
        }
    }
    let mut data = [24, 12, 73, 255].repeat(512 * 512);
    for i in [1, 511, 512, 1024, 512 * 512 - 1] {
        data[4 * i + 3] = 0;
        check(&data, 512, 512);
        data[4 * i + 3] = 255;
    }
}

#[test]
fn mixed_rows_and_channel_distributions() {
    let mut seed = 0x73e2_a4d5u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as u8
    };
    for w in [
        1, 2, 3, 4, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256, 257, 511, 512, 513, 1024, 4097,
        16383,
    ] {
        for mode in 0..6 {
            let h = 17;
            let mut px = vec![[0; 4]; w * h];
            for i in 0..px.len() {
                let v = next();
                px[i] = match mode {
                    0 => [next(), v, next(), next()],
                    1 => [v, v, v, 255],
                    2 => [v, 0, 0, 0],
                    3 if i >= w && i % w > 0 => px[i - w],
                    4 if i > 0 && v < 175 => px[i - 1],
                    5 if i >= w && v < 125 => px[i - w],
                    5 if i > 0 && v < 200 => px[i - 1],
                    _ => [next(), v, next(), 255],
                };
            }
            check(px.as_flattened(), w as u32, h as u32);
        }
    }
}

// image-webp 0.2.4 masks the dimension *after* adding one, so its
// decoder reports zero at exactly 16384. Check the wire fields directly.
#[test]
fn maximum_dimension() {
    for (w, h) in [(16384, 1), (1, 16384)] {
        let bytes = encode_rgba8(&[0, 0, 0, 255].repeat(16384), w, h).unwrap();
        let decoded = ml2d_webp::decode_rgba8(&bytes).unwrap();
        assert_eq!((decoded.width, decoded.height), (w as usize, h as usize));
        let header = u32::from_le_bytes(bytes[21..25].try_into().unwrap());
        assert_eq!((header & 0x3fff) + 1, w);
        assert_eq!(((header >> 14) & 0x3fff) + 1, h);
    }
}

#[test]
fn all_length_prefix_boundaries() {
    // For each extra-bit width, cover both prefixes, their endpoints and
    // the following length. Alternate colors so successive runs stay distinct.
    let mut pixels = Vec::new();
    let mut color = 0u8;
    for bits in 0..=10 {
        for high in 2..=4 {
            let boundary = high << bits;
            for copies in [boundary - 1, boundary, boundary + 1] {
                color = color.wrapping_add(1);
                pixels.extend(std::iter::repeat_n([color, 0, 255, 255], copies + 1));
            }
        }
    }
    let h = pixels.len().div_ceil(257);
    pixels.resize(h * 257, [0; 4]);
    check(pixels.as_flattened(), 257, h as u32);
}

#[test]
fn every_cache_size() {
    // Skip through more colors than the largest cache holds, so that every
    // slot is used and replaced at each of the three cache sizes.
    for (w, h) in [(511, 512), (512, 512), (1023, 1024), (1024, 1024)] {
        let mut seed = 1u32;
        let mut pixels = Vec::with_capacity(w * h);
        while pixels.len() < w * h {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let index = (seed >> 16) % if seed >> 31 == 0 { 300 } else { 5000 };
            let [r, g, b, _] = index.wrapping_mul(0x9e37_79b1).to_le_bytes();
            let alpha = if index.is_multiple_of(7) { 128 } else { 255 };
            pixels.extend(std::iter::repeat_n([r, g, b, alpha], 1 + (seed >> 8) as usize % 5));
        }
        pixels.truncate(w * h);
        check(pixels.as_flattened(), w as u32, h as u32);
        let opaque: Vec<_> = pixels.iter().map(|&[r, g, b, _]| [r, g, b, 255]).collect();
        check(opaque.as_flattened(), w as u32, h as u32);
    }
}

mod proptests {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::FileFailurePersistence;

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: Some(Box::new(FileFailurePersistence::Direct("proptest-regressions/webp.txt"))),
            ..ProptestConfig::default()
        })]

        #[test]
        fn cross_codec_roundtrip(
            w in 1u32..=129, h in 1u32..=65,
            colors in prop::collection::vec(any::<[u8; 4]>(), 1..=64),
            span in prop_oneof![Just(1usize), 2usize..=80, 4095usize..=4098],
            opaque in any::<bool>(), predictor in any::<bool>(), cut in any::<usize>(),
        ) {
            let pixels: Vec<_> = (0..(w * h) as usize).map(|i| {
                let mut p = colors[(i / span) % colors.len()];
                if opaque {
                    p[3] = 255;
                }
                p
            }).collect();
            let rgba = pixels.as_flattened();
            // Check our stream with both decoders, including the RIFF sizes and alpha hint.
            let encoded = check(rgba, w, h);
            prop_assert!(ml2d_webp::decode_rgba8(&encoded[..cut % encoded.len()]).is_none());
            prop_assert_eq!(encode_rgba8(&rgba[..cut % rgba.len()], w, h), Err(Error::Dimensions));

            // Also decode streams produced by an independent encoder, with and without prediction.
            let mut file = Vec::new();
            let mut params = image_webp::EncoderParams::default();
            params.use_predictor_transform = predictor;
            let mut encoder = image_webp::WebPEncoder::new(&mut file);
            encoder.set_params(params);
            encoder.encode(rgba, w, h, image_webp::ColorType::Rgba8).unwrap();
            let image = ml2d_webp::decode_rgba8(&file).unwrap();
            prop_assert_eq!((image.width, image.height), (w as usize, h as usize));
            prop_assert_eq!(image.pixels, pixels);
            prop_assert!(ml2d_webp::decode_rgba8(&file[..cut % file.len()]).is_none());
        }

        // Hillshade and gradients can use prediction across blocks, including the alpha channel.
        #[test]
        fn smooth_roundtrip(
            w in 16u32..=129, h in 16u32..=65, base in any::<[u8; 4]>(),
            slopes in prop::array::uniform8(-3i32..=3), noise in 0u32..=6, mut seed in any::<u32>(),
        ) {
            let mut pixels = Vec::new();
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    pixels.push(std::array::from_fn::<u8, 4, _>(|c| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        let jitter = ((seed >> 16) % (noise + 1)) as i32;
                        (i32::from(base[c]) + x * slopes[2 * c] + y * slopes[2 * c + 1] + jitter) as u8
                    }));
                }
            }
            check(pixels.as_flattened(), w, h);
        }
    }
}
