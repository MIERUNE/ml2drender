#!/bin/sh
# Every lint of the repository: `pnpm lint` and the lint job of .github/workflows/build.yml run this file.
set -eux
cd "$(dirname "$0")/.."

cargo fmt --check
rustfmt --edition 2024 --check fuzz/*.rs

# Native, with each optional feature of the library.
cargo clippy --all-targets --locked --workspace -- -D warnings
cargo clippy --all-targets --locked -p ml2drender -p ml2drender-cli --features font-faces -- -D warnings
cargo clippy --locked -p ml2drender --features word-breaks -- -D warnings
cargo clippy --locked -p ml2drender --lib --tests --features gpu-prototype -- -D warnings
cargo clippy --locked -p ml2drender --lib --tests --features cpu-extrusion -- -D warnings

# The Wasm module and each of its features. pages.yml deploys the one without default features.
wasm="cargo clippy --target wasm32-unknown-unknown -p ml2drender-wasm --locked"
$wasm -- -D warnings
$wasm --no-default-features -- -D warnings
for feature in font-faces gpu-prototype cpu-extrusion interruptible; do
  $wasm --features "$feature" -- -D warnings
done
# The scalar paths. An empty RUSTFLAGS overrides .cargo/config.toml, which turns on simd128.
RUSTFLAGS="" cargo clippy --target wasm32-unknown-unknown -p ml2drender --locked -- -D warnings

uv run --project crates/python --only-group dev ruff check crates/python
uv run --project crates/python --only-group dev ruff format --check crates/python
