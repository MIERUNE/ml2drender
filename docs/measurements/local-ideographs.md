# Local ideograph render comparisons

Five GL JS fixtures request a local font family through the test host.
The optional host draws the required graphemes from pinned font files in
Rust. It uses the same inventory for all styles requesting a given family.
No browser captures are needed.

## Reproduction

Use the standard render fixtures and font assets for this checkout.
Prepare the following Ubuntu 24.04 packages under one directory. The
installer searches recursively and verifies the input files by SHA-256.

| Package | Version |
| --- | --- |
| fonts-noto-cjk | 20230817+repack1-3 |
| fonts-dejavu-core | 2.37-8 |
| fonts-liberation | 1:2.1.5-3 |

Run these commands from the workspace root with Python 3.10 or newer,
fontTools 4.69.1, Node with TypeScript support and the wasm32-wasip1 target.
The font directory can be an extracted package tree. Only the preparation
step needs fontTools. The CLI reads the installed fixtures directly.

```sh
python3 scripts/prepare-ideograph-fonts.py /path/to/fonts
ML2D_IDEOGRAPHS=1 ML2D_VERIFY_REUSE=1 cargo run --release --locked -p ml2drender-cli --features font-faces -- render-tests
cargo build --profile wasm --locked --target wasm32-wasip1 -p ml2drender-cli --features font-faces
ML2D_IDEOGRAPHS=1 node scripts/render-wasm.ts
```

With the variable unset the existing exclusions and coverage checks remain
in force. Enabling it adds five required IDs and their own regression limits.
The optional families use their own font tables, independent of the default
host glyph table and its environment overrides.

## Results

Measured on macOS arm64 and Node WASI with release builds based on 40b277b.
Each number is the lowest pixelmatch count across the upstream reference
images for that fixture. The two targets have the same counts. Their raw
RGBA hashes can differ.

| Fixture | Native | Wasm SIMD | Upstream limit |
| --- | ---: | ---: | ---: |
| text-local-glyphs/cjk | 55 | 55 | 480 |
| text-local-glyphs/missing | 46 | 46 | 480 |
| text-local-glyphs/no-glyphs | 50 | 50 | 480 |
| text-local-ideographs/cjk-symbols | 55 | 55 | 480 |
| text-local-ideographs/font-fallback | 214 | 214 | 256 |

The closest reference for missing is the Mac image. Its Ubuntu image alone
differs by 870 pixels. The other four match within the Ubuntu limits.
The local regression limits keep the measured pixel counts and round
the HyAB RMSE ceilings up to six decimal places.

## Scope

The host provides the kana and punctuation page U+3000 through U+30FF
locally while keeping Latin PBF pages available. A last-resort Latin face
retains the advance of a missing glyph. Synthetic bold centers a 1/32 em
stroke around the outline. The named layer face uses the fixture's
three-quarter size. The extra face controls are gated by render-tests.
The inventory is finite and does not discover system fonts or implement
arbitrary CSS font selection.
