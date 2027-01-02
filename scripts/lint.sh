#!/bin/sh
# Every lint of the repository: `pnpm lint` and the lint job of .github/workflows/build.yml run this file.
set -eux
cd "$(dirname "$0")/.."

# Any warning fails, including those of Cargo itself (unused dependencies), which `-D warnings` does not reach.
export CARGO_BUILD_WARNINGS=deny

cargo fmt --check
rustfmt --edition 2024 --check fuzz/*.rs

# Native, with each optional feature of the library.
cargo clippy --all-targets --locked --workspace
cargo clippy --all-targets --locked -p ml2drender -p ml2drender-cli --features font-faces
cargo clippy --locked -p ml2drender --features word-breaks
cargo clippy --locked -p ml2drender --lib --tests --features gpu-prototype
cargo clippy --locked -p ml2drender --lib --tests --no-default-features

# The Wasm module and each of its features. pages.yml deploys the one with buildings but without the extra encoders.
wasm="cargo clippy --target wasm32-unknown-unknown -p ml2drender-wasm --locked"
$wasm
$wasm --no-default-features
$wasm --no-default-features --features cpu-extrusion
for feature in font-faces gpu-prototype interruptible; do
  $wasm --features "$feature"
done
# The scalar paths. An empty RUSTFLAGS overrides .cargo/config.toml, which turns on simd128.
RUSTFLAGS="" cargo clippy --target wasm32-unknown-unknown -p ml2drender --locked

uv run --project crates/python --only-group dev ruff check crates/python
uv run --project crates/python --only-group dev ruff format --check crates/python
