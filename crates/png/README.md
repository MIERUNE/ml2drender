# ml2d-png

Single-threaded PNG encoder and decoder for static RGBA8 (straight alpha) images, written in safe Rust.

```rust
let rgba = [1, 2, 3, 0, 4, 5, 6, 255];
let png = ml2d_png::encode_rgba8(&rgba, 2, 1).unwrap();
#[cfg(feature = "decode")]
assert_eq!(ml2d_png::decode_rgba8(&png, 2).unwrap().rgba, rgba);
```

## API

* `encode_rgba8(pixels, width, height)` — writes non-interlaced RGB (opaque) or RGBA, preserving RGB under zero alpha.
* `decode_rgba8(bytes, max_pixels)` / `decode_rgba8_with_limits(bytes, limits)` / `decode_pixels(bytes, limits)` — decodes static PNGs (all color types, bit depths, Adam7; rejects APNG). `DecodeLimits::default()` caps images at 4,194,304 pixels.

Default features: `decode`, `simd`.

[Implementation and tests](docs/README.md) · [Measurements](docs/index.md#measurements)
