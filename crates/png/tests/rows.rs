use ml2d_png::{Error, RowEncoder, encode_rgba8};

fn encode(data: &[u8], width: u32, opaque: bool, split: &[usize]) -> Vec<u8> {
    let stride = width as usize * 4;
    let mut encoder = RowEncoder::start(width, (data.len() / stride) as u32, opaque).unwrap();
    let mut rest = data;
    for &rows in split.iter().cycle() {
        let (band, tail) = rest.split_at((rows * stride).min(rest.len()));
        encoder.push_rows(band).unwrap();
        rest = tail;
        if rest.is_empty() {
            break;
        }
    }
    encoder.finish().unwrap()
}

fn check(data: &[u8], w: u32, h: u32, opaque: bool, split: &[usize]) {
    let bytes = encode(data, w, opaque, split);
    let whole = encode_rgba8(data, w, h).unwrap();
    // The one-shot encoder may replace its dynamic DEFLATE block with stored blocks.
    if whole[43] & 6 != 0 {
        assert_eq!(bytes, whole);
    }
    assert_eq!(bytes, encode(data, w, opaque, &[1]));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.ignore_checksums(false);
    let mut reader = decoder.read_info().unwrap();
    let mut decoded = vec![0; data.len()];
    let info = reader.next_frame(&mut decoded).unwrap();
    reader.finish().unwrap();
    if opaque {
        assert_eq!(info.color_type, png::ColorType::Rgb);
        for (rgb, rgba) in decoded.as_chunks::<3>().0.iter().zip(data.as_chunks::<4>().0) {
            assert_eq!(rgb, &rgba[..3]);
        }
    } else {
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(decoded, data);
    }
}

/// Lengths of the IDAT chunks, and the file with a single one.
fn joined(png: &[u8]) -> (Vec<usize>, Vec<u8>) {
    let (mut lengths, mut data, mut at) = (Vec::new(), Vec::new(), 33);
    while &png[at + 4..at + 8] == b"IDAT" {
        let length = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let body = &png[at + 4..at + 8 + length];
        assert_eq!(png[at + 8 + length..][..4], crc32fast::hash(body).to_be_bytes());
        data.extend_from_slice(&body[4..]);
        lengths.push(length);
        at += length + 12;
    }
    let mut out = png[..33].to_vec();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let body = [b"IDAT", &data[..]].concat();
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
    out.extend_from_slice(&png[at..]);
    (lengths, out)
}

/// Takes the bytes that are ready after every `every` calls.
fn check_taken(data: &[u8], w: u32, h: u32, opaque: bool, split: &[usize], every: usize) -> usize {
    let stride = w as usize * 4;
    let mut encoder = RowEncoder::start(w, h, opaque).unwrap();
    let (mut rest, mut out) = (data, Vec::new());
    for (i, &rows) in split.iter().cycle().enumerate() {
        let (band, tail) = rest.split_at((rows * stride).min(rest.len()));
        encoder.push_rows(band).unwrap();
        rest = tail;
        if i % every == 0 {
            out.extend(encoder.take().unwrap());
            // Nothing is ready twice.
            assert!(encoder.take().unwrap().is_empty());
        }
        if rest.is_empty() {
            break;
        }
    }
    out.extend(encoder.finish().unwrap());
    let (lengths, joined) = joined(&out);
    assert!(lengths.iter().all(|&n| n > 0));
    assert_eq!(joined, encode(data, w, opaque, split));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(out));
    decoder.ignore_checksums(false);
    let mut reader = decoder.read_info().unwrap();
    let mut decoded = vec![0; data.len()];
    reader.next_frame(&mut decoded).unwrap();
    reader.finish().unwrap();
    lengths.len()
}

proptest::proptest! {
    #[test]
    fn taken_bytes_make_the_same_picture(
        w in 1u32..=267, h in 1u32..=84,
        colors in proptest::collection::vec(proptest::prelude::any::<[u8; 4]>(), 1..=40),
        span in 1usize..=32, opaque in proptest::bool::ANY,
        split in proptest::collection::vec(1usize..=21, 1..=12),
        every in 1usize..=4,
    ) {
        let pixels: Vec<_> = (0..(w * h) as usize).map(|i| {
            let [r,g,b,a] = colors[(i / span) % colors.len()];
            [r,g,b,if opaque {255} else {a}]
        }).collect();
        check_taken(pixels.as_flattened(), w, h, opaque, &split, every);
    }

    #[test]
    fn arbitrary_bands(
        w in 1u32..=267, h in 1u32..=84,
        colors in proptest::collection::vec(proptest::prelude::any::<[u8; 4]>(), 1..=40),
        span in 1usize..=32, opaque in proptest::bool::ANY,
        split in proptest::collection::vec(1usize..=21, 1..=12),
    ) {
        let mut pixels: Vec<_> = (0..(w * h) as usize).map(|i| {
            let [r,g,b,a] = colors[(i / span) % colors.len()];
            [r,g,b,if opaque {255} else {a}]
        }).collect();
        if !opaque { pixels.last_mut().unwrap()[3] = 0; }
        check(pixels.as_flattened(), w, h, opaque, &split);
    }
}

#[test]
fn bytes_can_be_taken_after_every_band() {
    let pixels: Vec<_> = (0..64 * 40u32).map(|i| (i.wrapping_mul(0x9e37_79b9) | 0xff00_0000).to_le_bytes()).collect();
    // The last band goes with `finish`.
    assert_eq!(check_taken(pixels.as_flattened(), 64, 40, true, &[8], 1), 5);
}

#[test]
fn late_alpha_and_wide_rows() {
    let mut pixels = [11, 42, 83, 255].repeat(8193 * 17);
    check(&pixels, 8193, 17, true, &[1, 15, 1]);
    let last = pixels.len() - 1;
    pixels[last] = 1;
    check(&pixels, 8193, 17, false, &[16, 1]);
}

#[test]
fn invalid_input() {
    assert!(matches!(RowEncoder::start(0, 1, true), Err(Error::Dimensions)));
    assert!(matches!(RowEncoder::start(i32::MAX as u32, i32::MAX as u32, true), Err(Error::TooLarge)));
    let mut e = RowEncoder::start(1, 2, true).unwrap();
    e.push_rows(&[]).unwrap();
    assert!(matches!(e.push_rows(&[0; 3]), Err(Error::Dimensions)));
    assert!(matches!(e.push_rows(&[0; 4]), Err(Error::NotOpaque)));
    e.push_rows(&[255; 4]).unwrap();
    assert!(matches!(e.push_rows(&[255; 8]), Err(Error::Dimensions)));
    assert!(matches!(e.push_rows(&[0; 4]), Err(Error::NotOpaque)));
    assert!(matches!(e.finish(), Err(Error::Dimensions)));
}
