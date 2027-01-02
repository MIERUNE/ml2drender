#[cfg(feature = "decode")]
use ml2d_png::decode_rgba8;
use ml2d_png::{Error, encode_rgba8};

#[cfg(feature = "decode")]
proptest::proptest! {
    #[test]
    fn proptests_png(
        w in 1u32..=129, h in 1u32..=65,
        colors in proptest::collection::vec(proptest::prelude::any::<[u8; 4]>(), 1..=64),
        span in 1usize..=32, opaque in proptest::bool::ANY,
        filter in 0usize..6, cut in proptest::prelude::any::<usize>(),
    ) {
        use png::Filter::*;
        let n = (w * h) as usize;
        let pixels: Vec<_> = (0..n).map(|i| {
            let [r, g, b, a] = colors[(i / span) % colors.len()];
            [r, g, b, if opaque { 255 } else { a }]
        }).collect();
        roundtrip(pixels.as_flattened(), w, h);
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_filter([NoFilter, Sub, Up, Avg, Paeth, Adaptive][filter]);
        encoder.write_header().unwrap().write_image_data(pixels.as_flattened()).unwrap();
        let image = decode_rgba8(&file, n).unwrap();
        proptest::prop_assert_eq!((image.width, image.height), (w, h));
        proptest::prop_assert_eq!(image.rgba, pixels.as_flattened());
        proptest::prop_assert!(decode_rgba8(&file[..cut % file.len()], n).is_err());
    }
}

fn roundtrip(data: &[u8], w: u32, h: u32) -> Vec<u8> {
    let bytes = encode_rgba8(data, w, h).unwrap();
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
    decoder.ignore_checksums(false);
    let mut reader = decoder.read_info().unwrap();
    let opaque = data.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let (color, channels) = if opaque { (png::ColorType::Rgb, 3) } else { (png::ColorType::Rgba, 4) };
    let mut decoded = vec![0; data.len() / 4 * channels];
    let frame = reader.next_frame(&mut decoded).unwrap();
    reader.finish().unwrap();
    assert_eq!((frame.width, frame.height), (w, h));
    assert_eq!((frame.color_type, frame.bit_depth), (color, png::BitDepth::Eight));
    if opaque {
        decoded = decoded.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
    }
    assert_eq!(decoded, data);
    // Exercise the distance-one decoder with every run length the encoder
    // emits, including runs crossing a sliding-window boundary.
    #[cfg(feature = "decode")]
    assert_eq!(decode_rgba8(&bytes, data.len() / 4).unwrap().rgba, data);
    bytes
}

#[test]
fn widths_and_zero_runs() {
    // Include every possible match tail, with and without a preceding literal.
    for w in (1..=521).chain([8192, 16384, 16385, 32769]) {
        let mut data = vec![0; w * 4 * 3];
        data[4 * w..4 * w + 4].copy_from_slice(&[3, 1, 255, 0]);
        data[8 * w - 4..8 * w].copy_from_slice(&[0, 5, 4, 0]);
        roundtrip(&data, w as u32, 3);
    }
}

fn opaque(mut data: Vec<u8>) -> Vec<u8> {
    for p in data.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    data
}

fn random(bytes: usize) -> Vec<u8> {
    let mut x = 9182736u32;
    (0..bytes)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            (x >> 24) as u8
        })
        .collect()
}

#[test]
fn opaque_images() {
    // Sparse, repeated and dense rows, across 64 KiB parts and vector tails.
    for w in (1..=130).chain([511, 512, 513, 16384, 16385, 32769]) {
        let mut data = vec![9; w * 4 * 5];
        data[4 * w..4 * w + 4].copy_from_slice(&[3, 1, 255, 0]);
        data[12 * w - 4..12 * w].copy_from_slice(&[0, 5, 4, 0]);
        let tail = random(8 * w);
        data[12 * w..].copy_from_slice(&tail);
        roundtrip(&opaque(data), w as u32, 5);
    }
    // Incompressible, with stored blocks that split RGB pixels.
    for (w, h) in [(257, 257), (32768, 2)] {
        let out = roundtrip(&opaque(random(w * h * 4)), w as u32, h as u32);
        assert!(out.len() < w * h * 3 + h + 200);
    }
}

#[test]
fn first_row_spans_and_mask_boundaries() {
    // Sub on row 0 and Up on row 1. Exercise a leading gap, consecutive
    // changes, an empty mask and a change in the final partial mask.
    for alpha in [0, 255] {
        for gap in [0, 1, 62, 63, 64, 65, 127, 128, 129] {
            let w = 321;
            let mut data = [80, 41, 15, alpha].repeat(w * 2);
            for x in [63, 64 + gap, 65 + gap, w - 1] {
                data[4 * x] = 170;
                data[4 * (w + x)] = 171;
            }
            roundtrip(&data, w as u32, 2);
        }
    }
}

#[test]
fn alpha_after_opaque_rows() {
    // One translucent pixel anywhere must switch the whole image to RGBA.
    for w in [1, 31, 32, 64, 100, 16385] {
        for dense in [false, true] {
            for (x, y) in [(0, 0), (w - 1, 0), (0, 1), (w / 2, 3), (w - 1, 4), (w - 1, 5)] {
                let mut data = opaque(if dense { random(w * 4 * 6) } else { vec![7; w * 4 * 6] });
                data[4 * (y * w + x) + 3] = 254;
                roundtrip(&data, w as u32, 6);
            }
        }
    }
}

#[test]
fn alpha_inside_and_outside_edge_bands() {
    // The two outer rows at each end are probed for this height.
    let (w, h) = (65, 257);
    for y in [1, 2, h - 3, h - 2] {
        let mut data = [19, 70, 253, 255].repeat(w * h);
        data[(y * w + w - 1) * 4 + 3] = 0;
        roundtrip(&data, w as u32, h as u32);
    }
}

#[test]
fn dense_and_transparent() {
    let mut data = vec![0; 256 * 4 * 19];
    for (i, p) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = i as u8;
        p.copy_from_slice(&[x, x.wrapping_mul(31), !x, if i % 13 == 0 { 255 } else { 0 }]);
    }
    roundtrip(&data, 256, 19);
    roundtrip(&[0, 21, 254, 0], 1, 1);
    roundtrip(&[255; 4 * 17 * 31], 17, 31);
}

#[test]
fn stored_block_boundaries() {
    let mut x = 1771234u32;
    // 65,534, 65,535 and 65,537 filtered bytes, two full blocks, a
    // scanline spanning three blocks and blocks ending inside pixels or
    // immediately after a filter byte (302 * 217 + 1).
    for (w, h) in [(1170, 14), (64, 255), (16384, 1), (64, 510), (32768, 1), (257, 257), (54, 303)] {
        let data: Vec<_> = (0..w * h * 4)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        let out = roundtrip(&data, w, h);
        let mut remaining = data.len() + h as usize;
        let mut offset = 43; // First DEFLATE block, after the zlib header.
        while remaining != 0 {
            let len = remaining.min(65535) as u16;
            remaining -= len as usize;
            assert_eq!(out[offset], u8::from(remaining == 0));
            assert_eq!(&out[offset + 1..offset + 3], &len.to_le_bytes());
            assert_eq!(&out[offset + 3..offset + 5], &(!len).to_le_bytes());
            offset += 5 + len as usize;
        }
        assert_eq!(out.len(), offset + 4 + 4 + 12); // Adler-32, IDAT CRC and IEND
    }
}

#[test]
fn sparse_random_changes() {
    let mut state = 363636u32;
    for w in [1, 3, 23, 64, 120, 251, 65537] {
        let mut data = vec![0; 4 * w * 13];
        for i in w * 4..data.len() {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            data[i] = if state >> 28 == 0 { state as u8 } else { data[i - 4 * w] };
        }
        roundtrip(&data, w as u32, 13);
    }
}

#[test]
fn invalid_dimensions() {
    for (w, h) in [(0, 0), (0, 1), (1, 0), (1, 1), (u32::MAX, u32::MAX), (1 << 31, 1 << 31)] {
        std::assert_matches!(encode_rgba8(&[], w, h), Err(Error::Dimensions));
    }
    assert!(encode_rgba8(&[0; 5], 1, 1).is_err());
}

#[cfg(feature = "decode")]
#[test]
fn limits_and_malformed_input() {
    let mut data = encode_rgba8(&[7; 128 * 4], 128, 1).unwrap();
    std::assert_matches!(decode_rgba8(&data, 127), Err(Error::TooLarge));
    assert!(decode_rgba8(&data[..data.len() - 12], 128).is_err());
    let crc = data.len() - 13;
    data[crc] ^= 1;
    assert!(decode_rgba8(&data, 128).is_err());
}

#[cfg(feature = "decode")]
#[test]
fn expand_other_color_types() {
    use png::{BitDepth::*, ColorType::*};
    for (color, depth, src, want) in [
        (Indexed, Eight, vec![1, 0], [4, 5, 6, 12, 1, 2, 3, 0]),
        (Grayscale, One, vec![0x40], [0, 0, 0, 255, 255, 255, 255, 255]),
        (GrayscaleAlpha, Eight, vec![2, 3, 8, 9], [2, 2, 2, 3, 8, 8, 8, 9]),
        (Rgb, Eight, vec![1, 2, 3, 4, 5, 6], [1, 2, 3, 255, 4, 5, 6, 255]),
        (Grayscale, Sixteen, vec![2, 3, 8, 9], [2, 2, 2, 255, 8, 8, 8, 255]),
    ] {
        let mut bytes = Vec::new();
        let mut e = png::Encoder::new(&mut bytes, 2, 1);
        e.set_color(color);
        e.set_depth(depth);
        if color == Indexed {
            e.set_palette(vec![1, 2, 3, 4, 5, 6]);
            e.set_trns(vec![0, 12]);
        }
        e.write_header().unwrap().write_image_data(&src).unwrap();
        assert_eq!(decode_rgba8(&bytes, 2).unwrap().rgba, want);
    }
}

#[cfg(feature = "decode")]
#[test]
fn rejects_animation() {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_animated(1, 0).unwrap();
    encoder.write_header().unwrap().write_image_data(&[1, 2, 3, 4]).unwrap();
    std::assert_matches!(decode_rgba8(&bytes, 1), Err(Error::Animated));
}
