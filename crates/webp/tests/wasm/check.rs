//! Built for wasm32 with overflow checks and an 8 MiB memory by run.ts.
use ml2d_webp as webp;

#[unsafe(no_mangle)]
pub extern "C" fn dimensions() {
    assert_eq!(webp::encode_rgba8(&[], 65536, 65536), Err(webp::Error::Dimensions));
    assert_eq!(webp::encode_lossy_rgba8(&[], 65536, 65536, 75), Err(webp::Error::Dimensions));
    let mut bytes = webp::encode_rgba8(&[0; 4], 1, 1).unwrap();
    // Maximum VP8L dimensions exceed the tile pixel limit.
    bytes[21..25].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
    assert!(webp::decode_rgba8(&bytes).is_none());
}

#[unsafe(no_mangle)]
pub extern "C" fn lossy() {
    let file = include_bytes!("../data/lossy-alpha.webp");
    let image = webp::decode_rgba8(file).unwrap();
    assert_eq!(image.pixels.as_flattened(), include_bytes!("../data/lossy-alpha.rgba"));
    let encoded = webp::encode_lossy_rgba8(image.pixels.as_flattened(), 37, 49, 80).unwrap();
    let decoded = webp::decode_rgba8(&encoded).unwrap();
    assert_eq!((decoded.width, decoded.height), (37, 49));
    for (a, b) in image.pixels.iter().zip(decoded.pixels) {
        assert_eq!(a[3], b[3]);
    }
    let rgba = vec![255; 4 << 20];
    let file = webp::encode_lossy_rgba8(&rgba, 1024, 1024, 75).unwrap();
    assert!(webp::decode_rgba8(&file).is_none());
    drop(rgba);
    assert_eq!(webp::decode_rgba8(&file).unwrap().pixels.len(), 1 << 20);
}

#[unsafe(no_mangle)]
pub extern "C" fn lossy_parity() {
    // Whole RGBA would take 16 MiB, twice the linear memory limit.
    let mut stream = webp::LossyRowEncoder::start(2048, 2048, true, 80).unwrap();
    let band = vec![255; 2048 * 4 * 32];
    for _ in 0..64 {
        stream.push_rows(&band).unwrap();
    }
    assert!(stream.finish().is_ok());
    let mut lossless = webp::RowEncoder::start(2048, 2048, true).unwrap();
    for _ in 0..64 {
        lossless.push_rows(&band).unwrap();
    }
    assert!(lossless.finish().is_ok());
    drop(band);

    // An expanded RGBA copy of the alpha plane alone would exceed 8 MiB.
    let mut transparent = webp::LossyRowEncoder::start(1536, 1536, false, 80).unwrap();
    let band = vec![127; 1536 * 4 * 32];
    for _ in 0..48 {
        transparent.push_rows(&band).unwrap();
    }
    let encoded = transparent.finish().unwrap();
    assert_eq!(&encoded[30..34], b"ALPH");
    assert_eq!(encoded[38], 5); // VP8L with horizontal filtering
    drop(band);

    // A noisy image exercises multiple output chunks and wide coefficients
    // under the same memory limit. Compare against a contiguous scalar encode.
    {
        let (w, h) = (513, 385);
        let mut seed = 1u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let [r, g, b, _] = seed.to_le_bytes();
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        let expected = webp_reference::encode_lossy_rgba8(&rgba, w, h, 100).unwrap();
        assert!(expected.len() > 128 * 1024);
        let mut stream = webp::LossyRowEncoder::start(w, h, true, 100).unwrap();
        for band in rgba.chunks(37 * w as usize * 4) {
            stream.push_rows(band).unwrap();
        }
        assert_eq!(stream.finish().unwrap(), expected);
    }

    // Exercise every eight-pixel tail, padded macroblocks, saturated
    // colors, and sharp changes across predictor boundaries.
    for w in 29u32..=36 {
        let h = 65 - w;
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let r = if x & 16 == 0 { 255 } else { 0 };
                let g = if y & 8 == 0 { 0 } else { 255 };
                rgba.extend_from_slice(&[r, g, (x * 73 + y * 199) as u8, 255]);
            }
        }
        for q in 0..=100 {
            let expected = webp_reference::encode_lossy_rgba8(&rgba, w, h, q).unwrap();
            let actual = webp::encode_lossy_rgba8(&rgba, w, h, q).unwrap();
            let mut stream = webp::LossyRowEncoder::start(w, h, true, q).unwrap();
            for rows in rgba.chunks(w as usize * 4 * 7) {
                stream.push_rows(rows).unwrap();
            }
            assert_eq!(stream.finish().unwrap(), expected);
            assert_eq!(actual, expected, "{w}x{h} at quality {q}");
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn decode() {
    let rgba = vec![17; 4 << 20];
    let webp = webp::encode_rgba8(&rgba, 1024, 1024).unwrap();
    // Two 4 MiB pixel buffers plus the stack cannot fit. The same
    // image must decode successfully after releasing the original.
    assert!(webp::decode_rgba8(&webp).is_none());
    drop(rgba);
    let image = webp::decode_rgba8(&webp).unwrap();
    assert_eq!(image.pixels.len(), 1 << 20);
    assert!(image.pixels.iter().all(|&p| p == [17; 4]));
}

#[unsafe(no_mangle)]
pub extern "C" fn encode() {
    // Noise needs nearly another 4 MiB of output.
    let mut rgba = vec![0; 4 << 20];
    let mut x = 1u32;
    for v in &mut rgba {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        *v = (x >> 24) as u8;
    }
    assert_eq!(webp::encode_rgba8(&rgba, 1024, 1024), Err(webp::Error::TooLarge));
    assert!(webp::encode_rgba8(&rgba[..4], 1, 1).is_ok());
}
