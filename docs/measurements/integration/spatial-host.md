---
type: Measurement
title: Call-scoped spatial evaluation in ml2drender
status: stable
---

# Call-scoped spatial evaluation in ml2drender

Compared the coordinate-owning VM at `8fbdc9e` and ml2drender at `50ffba5` with this branch and its companion renderer changes. Both builds used a sibling path dependency. The size comparison uses the browser artifact on macOS arm64, Rust 1.100.1, the default renderer features and no benchmark exports.

| Variant | Raw bytes | gzip bytes | gzip change from baseline |
| --- | ---: | ---: | ---: |
| Feature coordinates | 4,945,388 | 1,752,941 | 0 |
| Provider stored in EvalContext (rejected) | 4,953,765 | 1,753,593 | +652 |
| Provider passed per call | 4,955,523 | 1,755,566 | +2,625 |
| Per call with shared tree evaluation | 4,954,100 | 1,755,533 | +2,592 |

Embedding a worker-local evaluator in `EvalContext` broke the existing thread-safety contract. Passing the provider only during evaluation preserved that contract and let the host use local mutable state. Compared with the rejected variant, the initial per-call build grew by 1,629 bytes in the code section, 128 bytes in data and one byte elsewhere. The link map showed separate entry points for binding globals around ordinary and spatial evaluation. Sharing the tree entry point saved 1,423 raw bytes and 33 compressed bytes. Compression depends on the whole module, so per-function raw sizes cannot account exactly for the gzip delta.

## Reproduction

Use sibling VM and renderer checkouts. In the renderer, point the `ml2drender-style` dependency in `crates/core/Cargo.toml` at the VM checkout, refresh the lockfile and run the following from the renderer root for each revision pair. Use the same target directory and toolchain. The intermediate builds were local experiments.

```sh
cargo rustc --locked --target wasm32-unknown-unknown --profile wasm -p ml2drender-wasm -- -C link-arg=--Map="$PWD/link.map"
file=target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm
wc -c < "$file"
gzip -9cn "$file" | wc -c
```

To verify the input contract run `cargo test --locked --features archive,internal-testing --test spatial_host --test thread_safety --test evaluation --test expression` in the VM checkout. The host tests include missing input, skipped errors, archive restoration, global state, repeated original indices and spatial paint after attribute filter reuse. The renderer tests exercise borrowed paths and queries against an index after the renderer is dropped.

## Scan input checks and non-spatial controls

The new baseline includes #189 and #194. Compare VM `34415c4` with ml2drender `50ffba5` against the API in VM `3b99ce9` with ml2drender `5e7e1da`. Use the sibling path setup above. The browser artifact grew from 4,946,885 to 4,957,580 bytes, or 1,752,896 to 1,756,059 bytes with gzip (+3,163 bytes against a 4,096-byte limit). Omit all probe code from both size builds.

For timings use Rust 1.100.1, the renderer’s `wasm` profile and `wasm32-wasip1` SIMD on macOS arm64 with Node 26.13.0 and `--no-liftoff`. Start a fresh process for each sample. Alternate A then B and B then A for twelve pairs. Repeat with the identical baseline binary for A and B to estimate run-to-run variation. The timed candidate used the same runtime code as the size comparison except for the wording of a missing-state error. The renderer test for state changes is excluded from release builds.

Use the public Americana and Liberty styles with locally cached assets. Start each round with a new renderer. After construction, visit four 512 px z14 tiles starting at (14549, 6451) in Tokyo or (8802, 5374) in Berlin with offsets (0, 0), (1, 0), (1, 1), (0, 1). Sum `set_view`, `needs`, `provide` and `render` time excluding asset reads and divide by four. Discard two warmups and take the median of five rounds. Fixtures and probe builds were local. The [paired samples](spatial-pairs.csv) allow recomputing the summary without fetching changing public assets.

For the synthetic z0 test, encode 10,000 points in one MVT layer at extent 4096. For index i use k = 3947i mod 10000, x = 68 + 40(k mod 100), y = 68 + 40 floor(k / 100). Give every second, tenth and hundredth point a respective marker. Use a red circle of radius 1.5. The attribute filter selects the first marker. Test containment in the rectangle from (−126, −75) to (126, 75), distance below 8,500,000 m from (0, 0), and containment after checking the tenth or hundredth marker. Time bucket construction separately from the first frame including renderer construction and tile input. Average three bucket calls per round. Discard two warmups and take the median of eleven rounds. All 26 RGBA outputs, six selections and 20 query results matched.

Times are milliseconds. The two medians summarize each build independently. The paired change is the median of 100 × (B / A − 1) computed within each pair. The last column is the median absolute paired change for the identical-binary control. It describes variability and does not establish equivalence.

| Case | A | B | Ratio of medians | Paired change | B slower | A/A variability |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Americana Tokyo | 6.354 | 6.433 | +1.3% | +0.9% | 8/12 | 2.7% |
| Americana Berlin | 4.061 | 4.140 | +1.9% | +1.0% | 7/12 | 2.9% |
| Liberty Tokyo | 8.625 | 8.799 | +2.0% | +0.7% | 7/12 | 3.2% |
| Liberty Berlin | 4.361 | 4.309 | −1.2% | −0.1% | 6/12 | 2.5% |
| Attribute bucket | 0.085 | 0.088 | +3.6% | +3.5% | 12/12 | 1.2% |
| Attribute frame | 1.626 | 1.667 | +2.5% | +2.1% | 9/12 | 2.7% |
| Within | 2.350 | 2.043 | −13.1% | −11.8% | 0/12 | 2.5% |
| Distance | 2.770 | 2.507 | −9.5% | −8.2% | 0/12 | 1.8% |
| Reject 90% | 1.369 | 0.992 | −27.6% | −27.3% | 0/12 | 2.4% |
| Reject 99% | 1.215 | 0.827 | −32.0% | −32.9% | 0/12 | 3.6% |

The initial six-process run showed 1.8–2.7% higher frame times in all four public cases. Repeating the same earlier binaries for ten pairs gave ratios of medians from −2.1% to +2.8%. With the API changes above, the four paired medians are between −0.1% and +1.0%. The absolute variation of the identical-binary control is larger in every case. This experiment cannot establish a frame regression or rule out a small one. It measures Node WASI on one machine.

The synthetic attribute-only bucket was slower in every pair. To isolate the cost of preparing host inputs for non-spatial filters, a diagnostic Wasm module selected between two paths at runtime. At bucket entry, check that neither the filter nor sort property reads coordinates and that no later reader needs stored geometry. On eligible buckets, the alternate path evaluates both expressions directly and skips construction of the host shape and spatial row. Keep all other paths unchanged. Run the same module ten times per path in alternating order with the same fixtures and warmups. The CSV labels these pairs `dispatch`, with ordinary evaluation in column B.

The alternate path reduced the attribute bucket median from 89 to 81 µs and won all ten pairs. The paired change was −9.1% for that bucket and +1.1% for the synthetic frame. The four public paired changes in table order were +1.1%, −1.0%, −2.8% and −0.4%. Preparing spatial input for every row costs time in isolation. The experiment does not isolate any one instruction or explain a consistent end-to-end slowdown. The extra path remains experimental.

## Isolating dispatch and feature preparation

This independent run compares VM `34415c4` and ml2drender `50ffba5` with VM `36b7339` and the renderer code at `5e7e1da`, before the source-options merge. Use the same Rust toolchain and builds as above. The candidate browser artifact was 4,955,926 bytes, or 1,756,209 bytes with gzip (+3,313 against 1,752,896). Size builds exclude timing probes.

The [samples in nanoseconds](spatial-controls.csv) contain three Wasm experiments and the native measurements below. Pair numbers restart for each experiment. In the Wasm rows each pair of columns represents a separate run. The first two time columns compare the two revisions. The next two compare entry points in a single candidate module. The last two repeat the same baseline binary. The table gives median times in milliseconds per tile, the ratio of medians, the median of the within-pair changes (100 × (second / first − 1)), and the number of pairs with a slower candidate. The A/A column gives the median absolute change for the identical binary. It estimates run-to-run variation. The last column gives the median paired change when using spatial entry points.

| Style and site | Main | PR | Ratio | Paired | Slower | A/A | Spatial vs ordinary |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Americana Tokyo | 6.601 | 6.620 | +0.30% | +2.25% | 8/12 | 3.87% | +0.85% |
| Americana Berlin | 4.299 | 4.290 | -0.20% | -0.47% | 4/12 | 3.55% | +0.59% |
| Liberty Tokyo | 9.098 | 9.207 | +1.20% | +1.06% | 7/12 | 5.22% | +1.48% |
| Liberty Berlin | 4.586 | 4.575 | -0.25% | +0.56% | 8/12 | 2.69% | +0.23% |

Repeat the four-tile traversal above with Node 24.22.1 and `--no-liftoff`, alternating the two builds for 12 pairs. All 26 rendered images, six selections and 20 query results matched the baseline. The four ratios of medians ranged from −0.25% to +1.20%. Only Americana Tokyo exceeded +1.8% by the paired measure. The original across-the-board slowdown did not repeat.

Neither style contains a spatial operator in its layers (378 Americana filters and 108 Liberty filters). In a single instrumented build, switch only filter and sort-key calls in bucket construction between `evaluate` and `evaluate_spatial` for 16 alternating pairs. Keep row construction and all other paths unchanged. Every real-style image matched in both modes. The spatial entry point checks `needs_geometry()` and uses ordinary evaluation for these expressions. There is no host geometry work to remove. The switch measures the cost of the entry path including the extra condition. It cannot isolate individual instructions or explain all differences between linked modules.

For the A/A control, use three timed traversals and alternate four-process blocks A1, B1, B2, A2 and B2, A2, A1, B1. Both A samples use the same baseline. B uses the earlier `8c192f7` candidate and is excluded from the A/A calculation. Other local work ran during parts of these tests. Small differences need confirmation on an idle target device.

### Native mixed_reject90

| Timed scope for 10,000 points | Main (ms) | PR (ms) | Change |
| --- | ---: | ---: | ---: |
| Feature preparation and scan | 0.7655 | 0.5240 | −31.55% |
| Scan with prebuilt inputs | 0.4720 | 0.4855 | +2.86% |

Run the two VM revisions in release mode at zoom 5 on canonical tile 0/0/0. Use shared tags for 100 cycling classes and 20 ranks. For point i, advance a wrapping u64 starting at 0x123456789abcdef0 by multiplying by 6364136223846793005 and adding 1. Use the bits starting at offsets 16 and 40 masked to 8191 for x and y, and the upper 32 bits modulo 20 for rank. Use 14 circle layers matching classes 0, 5, …, 65, then two layers testing membership in classes 0 through 9 followed by containment in the rectangle from (−90, −45) to (90, 45). Evaluate radius 2 + rank / 4 and opacity 0.8. Include scan construction and a result checksum in both timings. For the first also construct features with owned point coordinates on main or indexed rows borrowing the input coordinates on the PR. For each of 12 alternating pairs, discard three warmups and take the median of 15 iterations. All checksums matched. The gain came from preparation, where the PR avoided per-feature coordinate copies. The prebuilt scan itself took slightly longer.

## Recheck after source option comparisons

After #196, the same browser build procedure with VM `e044ebd` and renderer `50ffba5` produced 4,946,757 bytes, or 1,752,583 with gzip. VM `1f15808` and the renderer sources from `5e7e1da` produced 4,957,588 bytes, or 1,756,103 with gzip. The increase was 3,520 bytes. This recheck includes the additional state guard on direct filter plans and the encapsulated row methods. The Node 26 timings predate those API refinements. The Node 24 timings include them. Both timing runs predate #196.

Using the same Node 24 protocol as above, rebuild both timing probes after #196 and alternate 12 pairs. The PR code matches `d409e8b`. The documentation merge does not change the binaries. All 26 images, six ordered selections and 20 query results matched. The [samples](spatial-recheck.csv) are in nanoseconds. The main binary ran first in odd-numbered pairs. Times in the table are milliseconds.

| Case | Main | PR | Ratio of medians | Median paired change | PR slower |
| --- | ---: | ---: | ---: | ---: | ---: |
| Americana Tokyo | 6.325 | 6.402 | +1.21% | +1.08% | 8/12 |
| Americana Berlin | 4.155 | 4.173 | +0.43% | +1.03% | 7/12 |
| Liberty Tokyo | 8.868 | 8.605 | −2.96% | −2.92% | 4/12 |
| Liberty Berlin | 4.462 | 4.477 | +0.34% | −0.22% | 5/12 |
| Attribute bucket | 0.093 | 0.092 | −1.14% | −1.60% | 3/12 |
| Attribute frame | 1.731 | 1.764 | +1.93% | +1.08% | 8/12 |
| Reject 90% frame | 1.471 | 1.073 | −27.02% | −27.14% | 0/12 |
| Reject 99% frame | 1.314 | 0.908 | −30.91% | −31.06% | 0/12 |

The earlier 1.8–2.7% increase across all four public cases did not repeat. Even the attribute bucket changed direction between builds. The dispatch experiments identify possible costs but do not establish a single cause for the earlier frame timings.
