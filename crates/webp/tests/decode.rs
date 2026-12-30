use ml2d_webp::{decode_rgba8, encode_rgba8};

// Synthetic RGBA8 fixtures encoded independently with cwebp 1.6.0
// (-exact -lossless -m 6). No terrain downloads needed in CI.
const TERRAIN: &[u8] = include_bytes!("data/dem.webp");
const PALETTE: &[u8] = include_bytes!("data/palette.webp");

proptest::proptest! {
    #[test]
    fn proptests_webp(
        w in 1u32..=129, h in 1u32..=65,
        colors in proptest::collection::vec(proptest::prelude::any::<[u8; 4]>(), 1..=64),
        span in 1usize..=32, predictor in proptest::bool::ANY,
        cut in proptest::prelude::any::<usize>(),
    ) {
        let pixels: Vec<_> = (0..(w * h) as usize).map(|i| colors[(i / span) % colors.len()]).collect();
        let mut file = Vec::new();
        let mut params = image_webp::EncoderParams::default();
        params.use_predictor_transform = predictor;
        let mut encoder = image_webp::WebPEncoder::new(&mut file);
        encoder.set_params(params);
        encoder.encode(pixels.as_flattened(), w, h, image_webp::ColorType::Rgba8).unwrap();
        for bytes in [file, encode_rgba8(pixels.as_flattened(), w, h).unwrap()] {
            let image = decode_rgba8(&bytes).unwrap();
            proptest::prop_assert_eq!((image.width, image.height), (w as usize, h as usize));
            proptest::prop_assert_eq!(&image.pixels, &pixels);
            proptest::prop_assert!(decode_rgba8(&bytes[..cut % bytes.len()]).is_none());
        }
    }
}

#[test]
fn independent_lossless_streams() {
    let tile = decode_rgba8(TERRAIN).unwrap();
    assert_eq!((tile.width, tile.height), (33, 33));
    for (i, &p) in tile.pixels.iter().enumerate() {
        let (x, y) = (i % 33, i / 33);
        assert_eq!(p, [127 + ((x + y) / 32) as u8, (11 * x + 7 * y) as u8, (13 * x + 9 * y) as u8, 255]);
    }
    // Four indices per byte and a partial byte at each row end.
    let palette = decode_rgba8(PALETTE).unwrap();
    assert_eq!((palette.width, palette.height), (13, 7));
    for (i, &pixel) in palette.pixels.iter().enumerate() {
        assert_eq!(pixel, [[10, 70, 55, 0], [120, 45, 25, 160], [150, 23, 24, 255]][i % 3]);
    }
}

#[test]
fn predictor_and_alpha_with_an_independent_encoder() {
    for (w, h) in [(1, 63), (73, 1), (19, 17), (255, 129)] {
        let pixels: Vec<_> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                [(x + y) as u8, (2 * y) as u8, (3 * x + y) as u8, (x * 7 + 5 * y) as u8]
            })
            .collect();
        let mut bytes = Vec::new();
        let mut params = image_webp::EncoderParams::default();
        params.use_predictor_transform = true;
        let mut encoder = image_webp::WebPEncoder::new(&mut bytes);
        encoder.set_params(params);
        encoder.encode(pixels.as_flattened(), w, h, image_webp::ColorType::Rgba8).unwrap();
        assert_eq!(decode_rgba8(&bytes).unwrap().pixels, pixels);
    }
}

#[test]
fn invalid_and_unsupported_inputs() {
    for bytes in [TERRAIN, PALETTE] {
        for n in 0..bytes.len() {
            assert!(decode_rgba8(&bytes[..n]).is_none());
        }
        // Also truncate the payload with matching RIFF and chunk sizes.
        let mut short = bytes[..28].to_vec();
        short[4..8].copy_from_slice(&20u32.to_le_bytes());
        short[16..20].copy_from_slice(&8u32.to_le_bytes());
        assert!(decode_rgba8(&short).is_none());
    }
    let bytes = encode_rgba8(&[1, 2, 3, 4], 1, 1).unwrap();
    for (offset, value) in [(0, b'X'), (15, b' '), (15, b'X'), (20, 0), (24, 32)] {
        let mut invalid = bytes.clone();
        invalid[offset] = value;
        assert!(decode_rgba8(&invalid).is_none());
    }
    let mut huge = bytes;
    huge[21..25].copy_from_slice(&0x0fffffffu32.to_le_bytes());
    assert!(decode_rgba8(&huge).is_none());
}
