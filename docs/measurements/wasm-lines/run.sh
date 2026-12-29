#!/bin/sh
# Run from a full renderer checkout. Only the temporary source tree is patched.
set -eu
: "${SNAPSHOT:?Set SNAPSHOT to an absolute path to the offline Americana snapshot}"
case "$SNAPSHOT" in /*) ;; *) echo "Expected an absolute SNAPSHOT path" >&2; exit 2 ;; esac
case "${1:-profile}" in profile|timing|check) mode=${1:-profile} ;; *) exit 2 ;; esac
root=$(git rev-parse --show-toplevel)
tools=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
echo "Profile directory: $work"
git -C "$root" archive b5ce9bd7ce1e47d7e3b1ab5aa121ac1e29e62335 \
    Cargo.toml Cargo.lock .cargo/config.toml crates > "$work/base.tar"
cp "$tools/../../../scripts/wasm-line-replay.mjs" "$work/replay.mjs"
cd "$work"
tar -xf base.tar
git apply "$tools/baseline.patch"

build() {
    cargo +1.100 build --offline --locked --profile wasm --target wasm32-unknown-unknown \
        --target-dir "$work/target" -p ml2drender-wasm
    cp target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm "$1.wasm"
}

profile() {
    module=$1
    label=$2
    shift 2
    for i in 1 2 3; do
        node "$@" --cpu-prof --cpu-prof-interval=150 --cpu-prof-name="$label$i.cpuprofile" \
            replay.mjs "$SNAPSHOT" "$module.wasm" "$module.wasm" 10 > "$label$i.csv"
    done
}

build base
if [ "$mode" = timing ]; then
    git apply "$tools/strip.patch"
    build strip
    for i in 1 2 3 4; do
        order=forward
        if [ $((i % 2)) = 0 ]; then order=reverse; fi
        node replay.mjs "$SNAPSHOT" base.wasm strip.wasm 7 "$order" > "ab-$i.csv"
        node replay.mjs "$SNAPSHOT" base.wasm base.wasm 7 "$order" > "aa-$i.csv"
    done
    node replay.mjs summary ab-*.csv
    node replay.mjs summary aa-*.csv
    exit 0
fi

git apply "$tools/markers.patch"
export CARGO_PROFILE_WASM_STRIP=none
if [ "$mode" = profile ]; then
    build named
    node replay.mjs "$SNAPSHOT" base.wasm named.wasm 1 > check-named.csv
    profile named main
fi
git apply "$tools/split.patch"
if [ "$mode" = profile ]; then
    build split
    node replay.mjs "$SNAPSHOT" base.wasm split.wasm 1 > check-split.csv
    profile split split
    profile split attr --no-wasm-inlining
fi
git apply "$tools/counts.patch"
build counted
node replay.mjs "$SNAPSHOT" base.wasm counted.wasm 1 > check-counted.csv 2> histogram.csv || {
    cat histogram.csv >&2
    exit 1
}
cmp "$tools/expected.csv" histogram.csv
if [ "$mode" = profile ]; then python3 "$tools/summary.py"; fi
