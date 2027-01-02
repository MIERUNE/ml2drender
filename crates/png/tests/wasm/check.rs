//! Built for wasm32 with overflow checks and an 8 MiB memory by run.ts.
use ml2d_png as png;

#[unsafe(no_mangle)]
pub extern "C" fn dimensions() {
    // 65536 x 65536 exceeds usize on wasm32. Update the RGBA8 IHDR CRC
    // so that the decoder must actually inspect the dimensions.
    let mut bytes = png::encode_rgba8(&[0; 4], 1, 1).unwrap();
    bytes[16..24].copy_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0]);
    bytes[29..33].copy_from_slice(&0x6c8430e3u32.to_be_bytes());
    std::assert_matches!(png::decode_rgba8(&bytes, usize::MAX), Err(png::Error::TooLarge));
    std::assert_matches!(png::encode_rgba8(&[], 65536, 65536), Err(png::Error::Dimensions));
}

#[unsafe(no_mangle)]
pub extern "C" fn decode() {
    // Leave room for IDAT bookkeeping in the freed allocation. Otherwise
    // even a single slice can fragment the only contiguous 4 MiB region.
    let rgba = vec![17; (4 << 20) + (64 << 10)];
    let png = png::encode_rgba8(&rgba[..4 << 20], 1024, 1024).unwrap();
    // Two 4 MiB pixel buffers plus the stack cannot fit. The same
    // image must decode successfully after releasing the original.
    std::assert_matches!(png::decode_rgba8(&png, 1 << 20), Err(png::Error::TooLarge));
    drop(rgba);
    let image = png::decode_rgba8(&png, 1 << 20).unwrap();
    assert_eq!(image.rgba.len(), 4 << 20);
    assert!(image.rgba.iter().all(|&v| v == 17));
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
    std::assert_matches!(png::encode_rgba8(&rgba, 1024, 1024), Err(png::Error::TooLarge));
    assert!(png::encode_rgba8(&rgba[..4], 1, 1).is_ok());
    drop(rgba);
    // Whole RGBA would take 16 MiB, twice the linear memory limit.
    let mut stream = png::RowEncoder::start(2048, 2048, true).unwrap();
    let band = vec![255; 2048 * 4 * 32];
    for _ in 0..64 {
        stream.push_rows(&band).unwrap();
    }
    assert!(stream.finish().is_ok());

    // The compressed noise would not fit either, so hand it out after every band.
    let mut noise = vec![255; 2048 * 4 * 32];
    let (mut stream, mut x, mut total) = (png::RowEncoder::start(2048, 2048, true).unwrap(), 1u32, 0);
    for _ in 0..64 {
        for v in noise.as_chunks_mut::<4>().0 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            v[..3].copy_from_slice(&x.to_le_bytes()[1..]);
        }
        stream.push_rows(&noise).unwrap();
        total += stream.take().unwrap().len();
    }
    total += stream.finish().unwrap().len();
    assert!(total > 12 << 20);
}
