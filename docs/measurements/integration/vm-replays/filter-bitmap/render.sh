#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -ne 3 ]; then
    echo "usage: bash render.sh DATA ML2DRENDER ML_STYLE_VM" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
data=$(cd "$1" && pwd)
tiles=("$data"/cache/*20261220_080001_pt%2F14%2F{14549,14550}%2F{6451,6452,6453}.pbf
       "$data"/cache/*20261220_080001_pt%2F14%2F{8802,8803}%2F{5374,5375,5376}.pbf)
[[ ${#tiles[@]} == 12 ]]
for tile in "${tiles[@]}"; do test -f "$tile"; done
work=$(mktemp -d)
echo "$work"
git -C "$2" archive cdb97b0 Cargo.toml Cargo.lock crates | tar xf - -C "$work"
git -C "$3" archive 23f7aa03acf6f1276b433987ba7e1b6476eb2f09 \
    docs/measurements/filter-specialization/runner.mjs \
    docs/measurements/filter-bitmap/{probe,delivery}.rs | tar -x -C "$work"
inputs="$work/docs/measurements"
cd "$work"
python3 "$here/renderer.py" "$inputs/filter-bitmap"
build=(cargo +1.100 build --release --offline --locked -p ml2drender --example bitmap)
RUSTFLAGS='-C target-feature=+simd128' "${build[@]}" --target wasm32-wasip1
"${build[@]}"
for i in {1..3}; do
    node --no-warnings --no-liftoff --no-wasm-lazy-compilation "$inputs/filter-specialization/runner.mjs" \
        target/wasm32-wasip1/release/examples/bitmap.wasm "$data" "${tiles[@]}" > "render-wasm$i.csv"
    target/release/examples/bitmap "$data/styles" "${tiles[@]}" > "render-native$i.csv"
done
python3 "$here/render_report.py"
