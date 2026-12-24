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
git -C "$repo" archive 23f7aa03acf6f1276b433987ba7e1b6476eb2f09 \
    docs/measurements/cold-bind/assets.sha256 docs/measurements/cold-bind/lookup.patch | tar -x -C "$work"
inputs="$work/docs/measurements/cold-bind"
(cd "$assets" && shasum -a 256 -c "$inputs/assets.sha256")
mkdir "$work/vm" "$work/renderer"
git -C "$repo" archive 239a813da640b13b7ba1a6018abc95f1981d57bd \
    Cargo.toml Cargo.lock src cli benches examples tests reference README.md docs/measurements/vm-profile \
    | tar -x -C "$work/vm"
git -C "$renderer" archive c7a397f86ac4d559ec9e512f6b0c90d5df3fd674 \
    Cargo.toml Cargo.lock crates/core/Cargo.toml crates/core/src | tar -x -C "$work/renderer"
git -C "$work/vm" apply "$here/capture.patch"
host="$work/vm/docs/measurements/vm-profile"
cd "$work/renderer"
git apply "$host/renderer.patch"
cp "$here/probe.rs" crates/core/src/probe.rs
cp "$host/frame.mjs" replay.mjs
git apply "$here/host.patch"
cp replay.mjs "$work/"
cargo metadata --offline --format-version 1 > /dev/null
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/renderer/target}"
for variant in original lookup; do
    if [ "$variant" = lookup ]; then
        git -C "$work/vm" apply "$inputs/lookup.patch"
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
cmp "$work/original-trace/out.bin" "$work/lookup-trace/out.bin"
python3 -B "$here/paired.py" "$work" "$assets"
