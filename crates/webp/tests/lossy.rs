use image_webp::WebPDecoder;
use ml2d_webp::{Error, decode_rgba8, encode_lossy_rgba8};
use std::io::Cursor;

// Synthetic gradients and sharp edges. RGB = (7x+3y, xy/4, 5(x XOR y))
// modulo 256. Alpha is either opaque or (3x+13y) modulo 256.
// cwebp 1.6.0 -q 76 -m 6, dwebp -pam with the PAM header stripped.
const OPAQUE: &[u8] = include_bytes!("data/lossy.webp");
const ALPHA: &[u8] = include_bytes!("data/lossy-alpha.webp");

#[test]
fn independent_keyframes_and_compressed_alpha() {
    for (bytes, w, h, expected) in [
        (OPAQUE, 73, 55, include_bytes!("data/lossy.rgba").as_slice()),
        (ALPHA, 37, 49, include_bytes!("data/lossy-alpha.rgba").as_slice()),
    ] {
        let image = decode_rgba8(bytes).unwrap();
        assert_eq!((image.width, image.height), (w, h));
        assert_eq!(image.pixels.as_flattened(), expected);
    }
}

fn check(data: &[[u8; 4]], w: u32, h: u32, quality: u8) -> (usize, u64) {
    let file = encode_lossy_rgba8(data.as_flattened(), w, h, quality).unwrap();
    let alpha = data.iter().any(|p| p[3] != 255);
    assert_eq!(&file[12..16], if alpha { b"VP8X" } else { b"VP8 " });
    let ours = decode_rgba8(&file).unwrap();
    assert_eq!((ours.width, ours.height), (w as usize, h as usize));
    let mut decoder = WebPDecoder::new(Cursor::new(&file)).unwrap();
    assert_eq!(decoder.dimensions(), (w, h));
    assert_eq!(decoder.has_alpha(), alpha);
    let mut decoded = vec![0; decoder.output_buffer_size().unwrap()];
    decoder.read_image(&mut decoded).unwrap();
    let n = if alpha { 4 } else { 3 };
    let mut error = 0;
    for (i, (a, b)) in ours.pixels.iter().zip(data).enumerate() {
        assert_eq!(&a[..n], &decoded[i * n..][..n], "pixel {i}, {w}x{h} q{quality}");
        assert_eq!(a[3], b[3]);
        for k in 0..3 {
            error += u64::from(a[k].abs_diff(b[k])).pow(2);
        }
    }
    (file.len(), error)
}

#[test]
fn final_arithmetic_carry() {
    // The black keyframe at quality 80 carries into an earlier byte at flush.
    for quality in 0..=100 {
        check(&[[0, 0, 0, 255]], 1, 1, quality);
    }
}

#[test]
fn raw_and_compressed_alpha() {
    for (width, method) in [(3, 0), (256, 5)] {
        let pixels: Vec<_> = (0..width).map(|x| [17, 22, 130, x as u8]).collect();
        let file = encode_lossy_rgba8(pixels.as_flattened(), width, 1, 75).unwrap();
        assert_eq!(&file[30..34], b"ALPH");
        assert_eq!(file[38], method);
        check(&pixels, width, 1, 75);
    }
}

#[test]
fn quality_controls_distortion_and_size() {
    let pixels: Vec<_> = (0..128 * 64)
        .map(|i| {
            let (x, y) = (i % 128, i / 128);
            [(x * 2) as u8, (y * 4) as u8, (x + y) as u8, 255]
        })
        .collect();
    let (small, coarse) = check(&pixels, 128, 64, 0);
    let (large, fine) = check(&pixels, 128, 64, 100);
    assert!(large > small && fine < coarse);
    assert!(fine < 4 * 4 * 128 * 64 * 3);
}

#[test]
fn odd_sizes_and_exact_alpha() {
    for (w, h) in [(1, 1), (1, 63), (19, 1), (2, 3), (16, 16), (33, 51), (129, 65)] {
        for a in [0, 67, 255] {
            let pixels = vec![[70, 210, 21, a]; (w * h) as usize];
            let (_, err) = check(&pixels, w, h, 80);
            assert!(err < 5 * 5 * 3 * u64::from(w * h));
        }
    }
}

#[test]
fn rejects_invalid_dimensions_quality_and_headers() {
    assert_eq!(encode_lossy_rgba8(&[0; 4], 1, 1, 101), Err(Error::Quality));
    for (w, h) in [(0, 1), (1, 0), (2, 2), (16384, 1), (1, 16384), (u32::MAX, u32::MAX)] {
        assert_eq!(encode_lossy_rgba8(&[0; 4], w, h, 50), Err(Error::Dimensions));
    }
    for file in [OPAQUE, ALPHA] {
        for len in 0..file.len() {
            assert!(decode_rgba8(&file[..len]).is_none());
        }
    }
    for offset in [20, 23, 24, 25] {
        let mut bytes = OPAQUE.to_vec();
        bytes[offset] ^= 1;
        assert!(decode_rgba8(&bytes).is_none());
    }
    let mut bytes = OPAQUE.to_vec();
    bytes[26..30].copy_from_slice(&[255, 63, 255, 63]);
    assert!(decode_rgba8(&bytes).is_none());
    let mut bytes = OPAQUE.to_vec();
    bytes[20..23].copy_from_slice(&[0xf0, 255, 255]);
    assert!(decode_rgba8(&bytes).is_none());
    for (offset, mask) in [(20, 2), (24, 1), (46, 2)] {
        let mut bytes = ALPHA.to_vec();
        bytes[offset] ^= mask;
        assert!(decode_rgba8(&bytes).is_none());
    }
}

proptest::proptest! {
    #[test]
    fn proptests_lossy(
        w in 1u32..=49, h in 1u32..=49, quality in 0u8..=100,
        palette in proptest::collection::vec(proptest::prelude::any::<[u8; 4]>(), 1..=32),
        span in 1usize..=16, opaque in proptest::bool::ANY,
    ) {
        let pixels: Vec<_> = (0..(w*h) as usize).map(|i| {
            let [r, g, b, a] = palette[(i / span) % palette.len()];
            [r, g, b, if opaque { 255 } else { a }]
        }).collect();
        check(&pixels, w, h, quality);
    }
}
