---
type: Measurement
title: "Host image decoding"
status: stable
---

# Host image decoding

Measured on 2026-12-25 on macOS arm64 in headless Chrome 159. `imageDecoder: 'auto'` decodes WebP raster tiles and image sources with `createImageBitmap` and reads them through a WebCodecs `VideoFrame`. JPEG requires `'host'`.

| Tiles | WASM (ms) | Host (ms) | Differing pixels | Largest channel difference |
|---|---:|---:|---:|---:|
| Lossy WebP, 256 px | 13.51 | 5.37 | 0% | 0 |
| Lossy WebP, 512 px | 40.74 | 18.79 | 0% | 0 |
| Lossy WebP with alpha, 512 px | 51.44 | 22.06 | 0% | 0 |
| Lossless WebP, 512 px | 45.63 | 22.00 | 0% | 0 |
| Lossless WebP with alpha, 512 px | 41.21 | 24.50 | 0% | 0 |
| JPEG quality 85, 512 px | 19.01 | 16.82 | 7.26% | 4 |

Each time is the median of 28 calls to `renderView` after 8 warmups, for **four uncached tiles through the RGBA frame**, alternating the order of the two renderers. The images come from eight satellite fixtures. This covers one browser. Firefox and Safari have not been checked.

## Why not ImageDecoder

The [earlier browser comparison](integration/renderer-wasm-size.md#browser-decoding-speed) read frames from `ImageDecoder` and matched WASM on eight WebP tiles encoded by Chrome. On opaque lossy tiles encoded by `cwebp`, Chrome returned I420 frames instead. Copying three of them to RGBA changed 24% of the pixels, by up to 38 levels, compared with `dwebp`. The result was within one level of `dwebp -nofancy`, which repeats chroma samples instead of interpolating them. `createImageBitmap` matched `dwebp` exactly, as did the Rust decoder.

## Size

The default Wasm build grew from 4,999,264 to 5,001,709 bytes, or from 1,781,564 to 1,782,923 with `gzip -9`.

## Reproduction

Build the package with `pnpm build:wasm` and `pnpm --filter @ml2drender/wasm build`. With libwebp's `cwebp` and Pillow installed, create the images from the renderer fixtures, then run the [comparison](host-image-decoding.mjs). Pass the path of Chrome as a second argument on other systems.

```sh
images=$(mktemp -d)
python3 - fixtures/render/assets/tiles "$images" <<'PY'
import glob, subprocess, sys
from PIL import Image
source, out = sys.argv[1:]
def cwebp(image, name, *options):
    image.save(f"{out}/tmp.png")
    subprocess.run(["cwebp", "-quiet", *options, f"{out}/tmp.png", "-o", f"{out}/{name}"], check=True)
for i, path in enumerate(sorted(glob.glob(source + "/1[27]-*.satellite.png"))[:8]):
    tile = Image.open(path).convert("RGB")
    small, large = (tile.resize((n, n), Image.LANCZOS) for n in (256, 512))
    alpha = large.convert("RGBA")
    alpha.putalpha(Image.linear_gradient("L").resize((512, 512)))
    cwebp(small, f"lossy256q75_{i}", "-q", "75")
    cwebp(large, f"lossy512q75_{i}", "-q", "75")
    cwebp(large, f"lossless512_{i}", "-lossless")
    cwebp(alpha, f"alpha512_{i}", "-q", "75")
    cwebp(alpha, f"alphall512_{i}", "-lossless")
    large.save(f"{out}/jpeg512_{i}", format="JPEG", quality=85)
PY
node docs/measurements/host-image-decoding.mjs "$images"
```
