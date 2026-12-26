---
type: Measurement
title: "World and perspective projections against PROJ 9.9"
status: stable
---

# World and perspective projections against PROJ 9.9

Hammer, Aitoff, Eckert IV, Eckert VI, Gnomonic and Vertical Perspective passed 5,832 coordinate checks against PROJ 9.9.0. The test reads nine PROJJSON definitions from `projinfo` and compares a 36 × 18 grid for each definition against the `proj` command. It covers spherical and ellipsoidal Gnomonic, two viewpoint heights for spherical Vertical Perspective, and nonzero longitude and false offsets in all cases. Hammer uses its standard parameters.

For visible points, the forward coordinate tolerance in metres is `1e-6 + 1e-12 * max(abs(x), abs(y))`. The inverse projects the reference coordinates back to within 1e-8 degrees of the input. For points outside the visible region, the test checks that the renderer rejects them too. The Wasm test draws a point at 45°E, 50°N in each projection and checks the center pixel and a transparent corner against a viewport centered on the reference coordinates. This checks placement of a point, not the shape of features crossing the horizon.

## Reproduction

Run the grid test with PROJ 9.9 on the path. It is optional in the regular test suite. The fixed reference cases run without PROJ.

```sh
cargo test --locked -p ml2drender --lib compare_world_and_perspective_grids_with_proj -- --ignored
```

With Rust 1.100.1 and the wasm profile, the gzipped module grew from 1,757,639 bytes on `e960d56` to 1,761,015 bytes with the six methods (+3,376 bytes, 0.19%). Run the build and size check on each revision, then run the rendering test on the revision with the new projections.

```sh
cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm
wasm=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
gzip -9nc "$wasm" | wc -c
cp "$wasm" packages/ml2drender/wasm/
node packages/ml2drender/tests/projected-view.ts
```
