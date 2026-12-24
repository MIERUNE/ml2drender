---
type: Measurement
title: "Parallel GL JS render tests"
status: stable
---

# Parallel GL JS render tests

On a 12-logical-CPU macOS machine, the median elapsed time for the release CLI fell from 5.516 s to 2.731 s with four workers. The projected snapshots still run serially. The largest peak RSS observed rose from 153 to 255 MiB. Each active case holds its own renderer and image buffers, so the runner caps concurrency at four even when more CPUs are available.

| Pair | Serial seconds | Parallel seconds | Serial peak MiB | Parallel peak MiB |
| --- | ---: | ---: | ---: | ---: |
| 1 | 5.568 | 3.394 | 152.66 | 199.62 |
| 2 | 5.451 | 2.731 | 138.42 | 254.94 |
| 3 | 5.516 | 2.270 | 133.41 | 226.42 |

## Reproduction

Build the control at `27a7fbb` and this revision with `cargo build --release --locked -p ml2drender-cli`. Save the first binary before building the second in the same checkout. Use the same GL JS `e99b5ba` fixtures for both. Run each binary once with `render-tests` and save a copy of the serial report outside `target/test-report/render`.

Time three pairs, starting with the serial binary and reversing the order each pair. Redirect stdout and stderr to /dev/null. Measure process wall time with Python's `time.monotonic()` and peak RSS with `os.wait4` (bytes on macOS). Run `diff -qr` on the saved and current report directories after each invocation. All six reports matched byte for byte, including the RGBA hashes and failure images. The 1,866 GL JS cases yielded 1,096 passes, 9 known failures and 761 skips. All 11 projected snapshots passed.

These timings exclude compilation and fixture downloads. CI timing depends on runner CPU availability.

## Renderer reuse check

The table above measures one draw per case. To include the extra CI check, run `ML2D_VERIFY_REUSE=1 target/release/ml2drender render-tests` with the same fixtures and compare `results.json` with the saved control. Inspect `reuse.json` separately since its durations vary. In one local run the command took 3.04 s, all 1,116 repeated draws matched, and `results.json` matched the control byte for byte. This checks repeated draws of a fixed view. It does not exercise camera changes or cache eviction.
