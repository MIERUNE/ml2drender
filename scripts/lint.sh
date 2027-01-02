#!/bin/sh
# Every lint of the repository: `pnpm lint` and the lint job of .github/workflows/build.yml run this file.
set -eux
cd "$(dirname "$0")/.."

# The npm packages are @ml2d/*. Changes merged from the upstream repository can bring its names back.
if git grep -n '@ml2drender[/]' -- . ':!*.patch'; then
  echo 'Use the @ml2d/* package names (see "Development" in README.md).' >&2
  exit 1
fi

# Any warning fails, including those of Cargo itself (unused dependencies), which `-D warnings` does not reach.
export CARGO_BUILD_WARNINGS=deny

cargo fmt --check
rustfmt --edition 2024 --check fuzz/*.rs

# Native, with each optional feature of the library.
cargo clippy --all-targets --locked --workspace
cargo clippy --all-targets --locked -p ml2d-render -p ml2d-cli --features font-faces
cargo clippy --locked -p ml2d-render --features word-breaks
cargo clippy --locked -p ml2d-render --lib --tests --features gpu-prototype
cargo clippy --locked -p ml2d-render --lib --tests --no-default-features --features cpu

# The Wasm module and each of its features. pages.yml deploys the one with buildings but without the extra encoders,
# and @ml2d/render/webgpu.wasm omits the CPU rasterizer.
wasm="cargo clippy --target wasm32-unknown-unknown -p ml2d-wasm --locked"
$wasm
$wasm --no-default-features --features cpu
$wasm --no-default-features --features cpu-extrusion
$wasm --no-default-features --features gpu-prototype
cargo clippy --target wasm32-unknown-unknown -p ml2d-render --no-default-features --features gpu-prototype --locked
for feature in font-faces gpu-prototype interruptible; do
  $wasm --features "$feature"
done
# The scalar paths. An empty RUSTFLAGS overrides .cargo/config.toml, which turns on simd128.
RUSTFLAGS="" cargo clippy --target wasm32-unknown-unknown -p ml2d-render --locked

uv run --project crates/python --only-group dev ruff check crates/python
uv run --project crates/python --only-group dev ruff format --check crates/python
