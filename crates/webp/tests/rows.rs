use ml2d_webp::{Error, LossyRowEncoder, RowEncoder, encode_lossy_rgba8, encode_rgba8};

fn check(rgba: &[u8], w: u32, h: u32, opaque: bool, quality: u8, split: &[usize]) {
    let mut encoder = LossyRowEncoder::start(w, h, opaque, quality).unwrap();
    let mut lossless = RowEncoder::start(w, h, opaque).unwrap();
    let mut rest = rgba;
    for &rows in split.iter().cycle() {
        let (band, tail) = rest.split_at((rows * w as usize * 4).min(rest.len()));
        encoder.push_rows(band).unwrap();
        lossless.push_rows(band).unwrap();
        rest = tail;
        if rest.is_empty() {
            break;
        }
    }
    assert_eq!(lossless.finish().unwrap(), encode_rgba8(rgba, w, h).unwrap(), "{w}x{h}, {split:?}");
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
fn lossless_predictor_blocks_and_repeated_rows() {
    for (w, h) in [(64, 64), (513, 97), (1025, 131), (16384, 3), (1, 16384)] {
        // Cross 16, 32 and 64 pixel predictor blocks, including odd final blocks.
        let gradient: Vec<_> =
            (0..h).flat_map(|y| (0..w).map(move |x| [x as u8, y as u8, (x + y) as u8, (2 * x + y) as u8])).collect();
        for pixels in [gradient, vec![[17, 19, 27, 0]; (w * h) as usize]] {
            let expected = encode_rgba8(pixels.as_flattened(), w, h).unwrap();
            for rows in [1, 37, 100] {
                let mut enc = RowEncoder::start(w, h, false).unwrap();
                for band in pixels.chunks(w as usize * rows) {
                    enc.push_rows(band.as_flattened()).unwrap();
                }
                assert_eq!(enc.finish().unwrap(), expected, "{w}x{h}, {rows} rows");
            }
        }
    }
}

#[test]
fn invalid_lossless_input() {
    for (w, h) in [(0, 1), (1, 0), (16385, 1), (1, 16385)] {
        assert!(matches!(RowEncoder::start(w, h, false), Err(Error::Dimensions)));
    }
    let mut encoder = RowEncoder::start(2, 2, true).unwrap();
    encoder.push_rows(&[]).unwrap();
    assert_eq!(encoder.push_rows(&[255; 4]), Err(Error::Dimensions));
    let mut bad = [255; 16];
    bad[15] = 0;
    assert_eq!(encoder.push_rows(&bad), Err(Error::NotOpaque));
    encoder.push_rows(&[255; 8]).unwrap();
    assert_eq!(encoder.push_rows(&[255; 16]), Err(Error::Dimensions));
    assert_eq!(encoder.finish(), Err(Error::Dimensions));
}

#[test]
fn filtered_alpha_matches_full_vp8l_input() {
    let (w, h) = (257usize, 133usize);
    // Rebuild the horizontal filter independently. Its left edge uses the
    // previous row's first pixel. All other differences use the left pixel.
    let pixels: Vec<_> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            [22, 33, 44, (x * (x + 1) / 2 + y * (x + 1)) as u8]
        })
        .collect();
    let filtered: Vec<_> = (0..w * h)
        .map(|i| {
            let prev = if i == 0 {
                0
            } else if i % w == 0 {
                pixels[i - w][3]
            } else {
                pixels[i - 1][3]
            };
            let d = pixels[i][3].wrapping_sub(prev);
            [d, d, d, 255]
        })
        .collect();
    let (width, height) = (w as u32, h as u32);
    let expected = encode_rgba8(filtered.as_flattened(), width, height).unwrap();
    let vp8l_size = u32::from_le_bytes(expected[16..20].try_into().unwrap()) as usize;
    let mut enc = LossyRowEncoder::start(width, height, false, 80).unwrap();
    for band in pixels.chunks(37 * w) {
        enc.push_rows(band.as_flattened()).unwrap();
    }
    let bytes = enc.finish().unwrap();
    let alpha_size = u32::from_le_bytes(bytes[34..38].try_into().unwrap()) as usize;
    assert_eq!(bytes[38], 5);
    assert_eq!(&bytes[39..38 + alpha_size], &expected[25..20 + vp8l_size]);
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

#[test]
fn lossless_opaque_run_boundaries() {
    let w = 16384;
    let mut pixels = vec![[17, 19, 27, 255]; 3 * w];
    for row in pixels.chunks_exact_mut(w) {
        let mut x = 5000;
        for n in [255, 256, 257, 511, 512, 513] {
            row[x..x + n].fill([n as u8, 18, 32, 255]);
            x += n + 1;
        }
        for pixel in &mut row[x..x + 1024] {
            pixel[1] = x as u8;
            x += 1;
        }
    }
    for opaque in [true, false] {
        if !opaque {
            pixels.last_mut().unwrap()[3] = 1;
        }
        let mut enc = RowEncoder::start(w as u32, 3, opaque).unwrap();
        for row in pixels.chunks_exact(w) {
            enc.push_rows(row.as_flattened()).unwrap();
        }
        assert_eq!(enc.finish().unwrap(), encode_rgba8(pixels.as_flattened(), w as u32, 3).unwrap());
    }
}

#[test]
fn lossless_literals_across_mixed_rows() {
    // Short enough to bypass prediction. No two colors repeat, including
    // across bands. Mix RGB, RGBA and constant-difference rows.
    let w = 513;
    let mut pixels = Vec::new();
    for y in 0..9u8 {
        for x in 0..w {
            let [lo, hi] = (x as u16).to_le_bytes();
            let g = if y % 3 == 2 { lo } else { lo.wrapping_mul(lo) };
            let alpha = if y % 3 == 1 { lo ^ y } else { 255 };
            pixels.push([lo, g, y * 4 + hi, alpha]);
        }
    }
    let mut enc = RowEncoder::start(w as u32, 9, false).unwrap();
    for rows in pixels.chunks(2 * w) {
        enc.push_rows(rows.as_flattened()).unwrap();
    }
    assert_eq!(enc.finish().unwrap(), encode_rgba8(pixels.as_flattened(), w as u32, 9).unwrap());
}

#[test]
fn lossless_retry_rejected_band() {
    let mut enc = RowEncoder::start(3, 4, true).unwrap();
    let mut image = [[25, 77, 82, 255]; 12];
    image[6..].fill([7, 5, 9, 255]);
    enc.push_rows(image[..3].as_flattened()).unwrap();
    image[11][3] = 0;
    assert_eq!(enc.push_rows(image[3..].as_flattened()), Err(Error::NotOpaque));
    image[11][3] = 255;
    enc.push_rows(image[3..].as_flattened()).unwrap();
    assert_eq!(enc.finish().unwrap(), encode_rgba8(image.as_flattened(), 3, 4).unwrap());
}
