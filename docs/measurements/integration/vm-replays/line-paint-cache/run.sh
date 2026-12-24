#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -ne 3 ]; then
    echo "usage: bash run.sh ML2DRENDER ASSETS ML_STYLE_VM" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$3" && pwd)
renderer=$(cd "$1" && pwd)
assets=$(cd "$2" && pwd)
work=$(mktemp -d)
echo "Temporary sources and results in $work"
git -C "$repo" archive 23f7aa03acf6f1276b433987ba7e1b6476eb2f09 docs/measurements/cold-bind/assets.sha256 | tar -x -C "$work"
(cd "$assets" && shasum -a 256 -c "$work/docs/measurements/cold-bind/assets.sha256")
git -C "$repo" show 833b0280710a728a5d7ed1e4e47be3052ca1dd3f:docs/render/integration/line-paint-cache/seven.patch > "$work/seven.patch"
mkdir "$work/vm" "$work/renderer"
git -C "$repo" archive 12b332cfd2e80cb112b651a06049773b1825ad8a \
    Cargo.toml Cargo.lock src cli benches examples tests reference README.md docs/measurements/vm-profile \
    | tar -x -C "$work/vm"
git -C "$renderer" archive c7a397f86ac4d559ec9e512f6b0c90d5df3fd674 \
    Cargo.toml Cargo.lock crates/core/Cargo.toml crates/core/src | tar -x -C "$work/renderer"
host="$work/vm/docs/measurements/vm-profile"
cd "$work/renderer"
git apply "$host/renderer.patch"
cp "$here/probe.rs" crates/core/src/probe.rs
cp "$host/frame.mjs" replay.mjs
git apply "$here/../cold-bind/host.patch" "$here/replay.patch"
cp replay.mjs "$work/"
cargo metadata --offline --format-version 1 > /dev/null
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/renderer/target}"
for variant in six seven; do
    if [ "$variant" = seven ]; then
        git -C "$work/vm" apply "$work/seven.patch"
    fi
    cargo build --offline --locked --release --bin frame
    cp "$CARGO_TARGET_DIR/release/frame" "$work/$variant"
    RUSTFLAGS="-C target-feature=+simd128" cargo build --offline --locked --release --lib \
        --target wasm32-unknown-unknown
    cp "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/ml2drender.wasm" "$work/$variant.wasm"
    cargo build --offline --locked --release --features trace --bin frame
    mkdir "$work/$variant-trace"
    (cd "$work/$variant-trace" && "$CARGO_TARGET_DIR/release/frame" "$assets" 1 </dev/null 2>trace.log)
done
cmp "$work/six-trace/out.bin" "$work/seven-trace/out.bin"
python3 -B "$here/compare.py" "$work" "$assets"
