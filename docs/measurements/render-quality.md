# Render quality limits

The CLI checks the upstream GL JS result and a local regression policy in the
same run. Both checks apply to a filtered run as well as full CI. The policy
lives in [known-failures.json](../../crates/cli/tests/known-failures.json).
The original fixture options, pass counts, results.json and hyab.json are unchanged.

- The defaults require zero pixelmatch differences and HyAB RMSE at most 0.005.
  Pixelmatch uses the fixture threshold and its antialiasing rules. RMSE is
  the square root of the mean squared OKLab HyAB distance across **all** pixels,
  including antialiased edges.
- An entry in `overrides` sets one or both limits for a passing upstream test.
  It cannot excuse an upstream failure. Each omitted limit inherits its default.
- An entry in `known_failures` records the current regression limits for an
  unresolved upstream failure. The test remains in the upstream failure count.
  A missing fixture, skip or rendering error cannot satisfy an exception.
- Both limits are inclusive. At least one reference must satisfy both together.
  For example, a perfect pixelmatch against one image and low RMSE against another
  do not suffice. Projected snapshots and renderer reuse retain their own checks.

Every exception needs a reason. For new entries, record the observed cause or
the investigation still needed. Review the measurements against each reference
in the CI summary before raising any limit. The summary flags exceptions that
meet the defaults again and known failures that now pass upstream. Remove obsolete
entries or move them to overrides if only the upstream criterion is met.

## Initial baseline

On 2026-12-21 the unmodified renderer at 629f45d compared 1,204 upstream
fixtures. Another 662 were skipped. Of the 1,193 passes, 964 met both defaults
and 229 needed overrides. The 11 known failures were measured separately.
The 11 projected snapshots are outside these counts.

The initial overrides preserve the measured 629f45d behavior pending review.
Their reasons identify the observed metric, without claiming a root cause.
The default caught four changes between f6155b0 and 629f45d that still passed
upstream. Three had zero mismatched pixels on both commits.

To reproduce, use the pinned GL JS e99b5ba fixtures and run the following on a
clean 629f45d checkout with Rust 1.100 on macOS arm64.

```sh
ML2D_VERIFY_REUSE=1 cargo run --locked --release -p ml2drender-cli -- render-tests
```

Compare target/test-report/render/hyab.json with the test-summary artifact from
[Linux CI](https://github.com/MIERUNE/ml2drender/actions/runs/50656746127).
For each reference, multiply diff by width × height and round to the nearest
integer. Compute RMSE from squares divided by that same area. Counts agreed
for every reference, and the maximum RMSE difference was below 5e-9.
For each case use the reference with fewest differences, breaking ties by the
lower of the two-platform worst RMSE values. Round the larger platform RMSE
up to six decimal places and store only limits above the default. This is a
one-time migration. Replacing the configuration with each new run would hide
regressions.
