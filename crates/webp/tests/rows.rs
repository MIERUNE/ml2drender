use ml2d_webp::{Error, LossyRowEncoder, encode_lossy_rgba8};

fn check(rgba: &[u8], w: u32, h: u32, opaque: bool, quality: u8, split: &[usize]) {
    let mut encoder = LossyRowEncoder::start(w, h, opaque, quality).unwrap();
    let mut rest = rgba;
    for &rows in split.iter().cycle() {
        let (band, tail) = rest.split_at((rows * w as usize * 4).min(rest.len()));
        encoder.push_rows(band).unwrap();
        rest = tail;
        if rest.is_empty() {
            break;
        }
    }
    let bytes = encoder.finish().unwrap();
    let expected = encode_lossy_rgba8(rgba, w, h, quality).unwrap();
    assert_eq!(bytes, expected, "{w}x{h}, q{quality}, {split:?}");
}

proptest::proptest! {
    #[test]
    fn arbitrary_bands(
        w in 1u32..=86, h in 1u32..=106, quality in 0u8..=100,
        colors in proptest::collection::vec(proptest::prelude::any::<[u8; 4]>(), 1..=128),
        span in 1usize..=32, opaque in proptest::bool::ANY,
        split in proptest::collection::vec(1usize..=45, 1..=8),
    ) {
        let pixels: Vec<_> = (0..(w * h) as usize).map(|i| {
            let [r,g,b,a] = colors[(i / span) % colors.len()];
            [r,g,b,if opaque {255} else {a}]
        }).collect();
        check(pixels.as_flattened(), w, h, opaque, quality, &split);
    }
}

#[test]
fn edges_and_late_alpha() {
    for (w, h) in [(1, 1), (16, 16), (17, 17), (31, 32), (257, 127), (64, 129)] {
        let mut pixels: Vec<_> = (0..w * h).map(|i| [i as u8, (i * 29) as u8, (i >> 4) as u8, 255]).collect();
        for (quality, split) in [(0, &[1][..]), (80, &[16][..]), (100, &[15, 33, 2][..])] {
            check(pixels.as_flattened(), w, h, true, quality, split);
        }
        check(pixels.as_flattened(), w, h, false, 80, &[h as usize]);
        pixels.last_mut().unwrap()[3] = 0;
        check(pixels.as_flattened(), w, h, false, 80, &[1]);
    }
}

#[test]
fn invalid_input() {
    assert!(matches!(LossyRowEncoder::start(16384, 1, true, 80), Err(Error::Dimensions)));
    assert!(matches!(LossyRowEncoder::start(1, 1, true, 101), Err(Error::Quality)));
    let mut encoder = LossyRowEncoder::start(1, 17, true, 80).unwrap();
    encoder.push_rows(&[]).unwrap();
    assert_eq!(encoder.push_rows(&[0; 3]), Err(Error::Dimensions));
    encoder.push_rows(&[255; 64]).unwrap();
    assert_eq!(encoder.push_rows(&[255; 8]), Err(Error::Dimensions));
    assert_eq!(encoder.push_rows(&[0; 4]), Err(Error::NotOpaque));
    assert_eq!(encoder.finish(), Err(Error::Dimensions));
}

#[test]
fn replay_across_multiple_coefficient_chunks() {
    let (w, h) = (321, 193);
    let mut seed = 1u32;
    let pixels: Vec<_> = (0..w * h)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let [r, g, b, _] = seed.to_le_bytes();
            [r, g, b, 255]
        })
        .collect();
    for quality in [80, 100] {
        check(pixels.as_flattened(), w, h, true, quality, &[1, 37, 16, 9]);
    }
}
