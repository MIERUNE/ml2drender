# Layer edit render coverage

Compared with `main` at `28c8c53` using GL JS fixtures `e99b5ba` and
demotiles `601ae60`. The batch editor uses ml-style-vm `51da3e4`.

| Revision | GL JS passes | Known failures | Skips | Projected passes |
| --- | ---: | ---: | ---: | ---: |
| Base | 1,218 | 14 | 634 | 11 |
| Layer edits | 1,274 | 14 | 578 | 11 |

All 1,243 previously rendered cases kept the same results and image hashes.
The 56 newly enabled cases met the default quality limits. Each had a
reference with zero pixelmatch differences and HyAB RMSE at most 0.001085.
All 1,299 second renders matched the first render.

## Reproduction

Use separate checkouts with the same fixtures. In each, run

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
```

Compare `target/test-report/render/results.json` by ID, including the hash,
and check the reuse summary. For IDs that changed from skip to pass, look
up each case in `target/test-report/render/hyab.json`. Among references
with `diff == 0`, take the smallest square root of `squares / (width * height)`
using the case's reported size. Take the maximum across the new cases.

## Global state after a batch

Run the focused test in this checkout.

```sh
cargo test --locked --release -p ml2drender --lib edits::tests::edited_filters_follow_global_state_changes -- --exact
```

The test compares a reused renderer with freshly compiled styles when a
filter changes which global state key it reads. It then removes the
border's state-dependent filter and adds one to the fill in a single
batch. Only the fill should remain in the reader list. With the default
state the image stays unchanged. Setting `show` to false must change the
next frame without recompiling the entire style.
