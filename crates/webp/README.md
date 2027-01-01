# ml2d-webp

Single-threaded WebP encoder and decoder for still RGBA8 (straight alpha) images, written in safe Rust.

```rust
let rgba = [23, 45, 67, 255, 89, 10, 11, 0];
let bytes = ml2d_webp::encode_rgba8(&rgba, 2, 1).unwrap();
assert_eq!(ml2d_webp::decode_rgba8(&bytes).unwrap().pixels.as_flattened(), rgba);

let lossy = ml2d_webp::encode_lossy_rgba8(&rgba, 2, 1, 80).unwrap();
assert_eq!(ml2d_webp::decode_rgba8(&lossy).unwrap().pixels[1][3], 0);
```

## API

* `encode_rgba8(rgba, width, height)` — lossless VP8L (up to 16,384 px per side; preserves RGB under zero alpha).
* `encode_lossy_rgba8(rgba, width, height, quality)` — lossy VP8 with exact alpha (`quality` 0–100; up to 16,383 px per side).
* `decode_rgba8(bytes)` — decodes still simple/extended WebP into `DecodedImage` (up to 4,194,304 pixels; animations return `None`). `decode_rgba8_with_limit(bytes, max_pixels)` sets another limit.

Default feature: `simd` (disable with `default-features = false` for zero runtime dependencies).

[Implementation and tests](docs/README.md) · [Measurements](docs/index.md#measurements)
