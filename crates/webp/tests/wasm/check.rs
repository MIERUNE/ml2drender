//! Built for wasm32 with overflow checks and an 8 MiB memory by run.ts.
use ml2d_webp as webp;

#[unsafe(no_mangle)]
pub extern "C" fn dimensions() {
    assert_eq!(webp::encode_rgba8(&[], 65536, 65536), Err(webp::Error::Dimensions));
    let mut bytes = webp::encode_rgba8(&[0; 4], 1, 1).unwrap();
    // Maximum VP8L dimensions exceed the tile pixel limit.
    bytes[21..25].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
    assert!(webp::decode_rgba8(&bytes).is_none());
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
