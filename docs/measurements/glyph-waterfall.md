---
type: Measurement
title: Overlapping glyph requests with slow tiles
status: stable
---

# Overlapping glyph requests with slow tiles

The browser demo enables `overlapGlyphs` for blocking Wasm draws. A short-lived host can opt in with the same option and use its own `loadGlyphs` callback. The best case is a label-bearing tile that arrives well before an independent resource. With `loadGlyphs`, the renderer waits until no more tiles with labels are missing, so that one batch covers all characters. Late label tiles therefore gain nothing with that loader, but they no longer cost another batch.

## Painting during PBF range requests

When only glyphs remain, a blocking Mercator tile can start painting below labels while its PBF requests are in flight. The browser demo already enables `overlapGlyphs`. The same path works for custom batches. The host waits for a 1 ms timer to win a race with the loader. A fast hit can finish immediately. The core checks that no source or sprite is pending and reuses the pixels only for the same ticket and view. A registered PBF response can change symbol placement. If the response also changes a source or sprite, the core discards the pixels. A failed or cancelled draw releases its own reservation even when the renderer stays alive.

The worker can have two active tiles. We skip early paint when the core is busy or another draw started during the timer. An exploratory variant that let the most recent of two simultaneous draws start painting lost work when the other draw changed the view. On two adjacent Tokyo tiles with a retained renderer, its median paired completion time increased by 13.8 ms over seven pairs. A draw starting after early paint can still invalidate it. The timings below cover single draws only.

`renderTile` returns the complete image once. Continuous views already display an incomplete frame and redraw on arrival. In a separate check on the six cities below, holding the glyph responses open still allowed a 480 × 480 CSS pixel view at 2× to display map content. With fades disabled, releasing the responses triggered notifications and the settled RGBA matched a blocking view.

### Six cities at z14

The table shows median milliseconds per tile with 25 ms simulated latency on each concurrent PBF request. Both columns for each cache policy compare the same range requests before and after early painting. The last column measures time from the last loader response to the final image with zero TTL.

| City | Ranges | Zero TTL before → after | Retained before → after | Zero TTL after last response |
|---|---:|---:|---:|---:|
| Tokyo | 73 | 46.87 → 34.41 | 47.65 → 35.68 | 16.11 → 4.39 |
| Berlin | 1 | 38.15 → 29.99 | 40.02 → 31.46 | 9.94 → 1.98 |
| New York | 1 | 43.15 → 31.37 | 45.07 → 32.40 | 14.83 → 2.81 |
| Beijing | 58 | 35.26 → 30.39 | 36.85 → 31.22 | 6.66 → 1.63 |
| Seoul | 39 | 42.42 → 32.34 | 44.25 → 33.38 | 12.78 → 2.84 |
| Cairo | 3 | 37.59 → 30.61 | 39.54 → 32.10 | 9.17 → 2.70 |

All 132 timed pairs with latency improved. With no delay, early paint never ran and the median paired changes by case ranged from −0.28 to +0.27 ms. The largest increase in peak linear memory was 1.375 MiB in Cairo with zero TTL (10.375 → 11.75 MiB). All 624 images including warm-ups matched their reference bytes. No glyph ranges were missing. Request counts matched. There was no bandwidth limit, browser scheduling, image transfer or live network in this replay.

The [replay](paint-during-glyphs.ts) uses one OpenFreeMap tile per city, 512 CSS pixels at 2×, zero margin and Liberty with all text set to Noto Sans Regular. Each condition alternates 11 pairs after two warm-up pairs in Node 24.22.1. The control uses the `a31f747` Wasm module with the early paint export hidden. Both variants use the same host. Timing excludes initialization. Zero TTL reuses the compiled style. The retained case measures the first draw on a fresh renderer with infinite TTL, so it does not estimate steady-state cache hits.

Use the local snapshot layout described below. Put the six files named `14-{x}-{y}.mvt` at the coordinates in the script and Noto Sans Regular files named `{first}-{last}.pbf` together in the tile directory. The optional `ranges` mode instead uses the original Tokyo fixtures and font stacks. Its 95 missing ranges used stand-ins, so the table excludes those results. At z16 and 2×, the median for Americana moved only from 37.68 to 36.79 ms in that mode. An earlier run regressed, so the small difference is inconclusive.

```sh
node docs/measurements/paint-during-glyphs.ts /path/to/snapshot /path/to/tiles /path/to/base.wasm 11 25,0 cities
node docs/measurements/paint-during-glyphs.ts /path/to/snapshot /path/to/tiles /path/to/base.wasm 11 25,0 cities retained
```

## One waiting output per Wasm instance

With zero TTL, separate renderers using the same Wasm module share an instance. A check on one renderer's request count cannot see the other renderers. The core now shares one reservation between early frame allocation and static painting during glyph I/O. Only a lone renderer can reserve an empty output buffer. A rendered prefix can take over that reservation or claim a free one. The saved pixels occupy at most 4 MiB. Other requests keep fetching and draw when ready. Resuming, invalidating or dropping the pending draw frees its reservation. The rule applies separately to each single-threaded Wasm instance. It does not bound total linear memory or impose a shared limit on native threads.

Tokyo Liberty z16, 512 CSS pixels at 2×, zero margin, zero TTL and a custom glyph loader with 25 ms simulated latency. Each request used a separate renderer on the same instance. The three columns show peak Wasm linear memory in MiB and median wall time in ms for the entire batch. All three ran the same host code with glyph request overlap enabled. The control omitted the optional paint export. The uncapped build (`50ea63a`) already contains the lone-renderer rule for empty frame buffers.

| Requests | No early paint (MiB / ms) | Uncapped (MiB / ms) | One reservation (MiB / ms) |
|---:|---:|---:|---:|
| 1 | 27.81 / 41.92 | 19.63 / 33.66 | 19.63 / 33.23 |
| 4 | 47.81 / 81.73 | 52.13 / 61.39 | 38.88 / 74.71 |
| 8 | 61.00 / 132.38 | 71.69 / 115.43 | 52.00 / 125.95 |

The guard saved 19.69 MiB at eight concurrent requests while adding 10.52 ms to batch completion versus unrestricted early painting. Holding all eight glyph responses for 100 ms increased the uncapped peak to 81.63 MiB. The guarded build still peaked at 52.00 MiB. With four or eight simultaneous requests on a single renderer, the host already skips early painting. All three variants peaked at 33.69 and 34.31 MiB respectively in that control. Linear memory includes allocator effects and cannot shrink. A lower peak than the control is not guaranteed.

Run the following from the candidate checkout using the fixtures and build instructions below with `50ea63a` as the baseline. Each invocation starts a fresh Node process. Each variant uses a separate module, reuses its compiled style across batches and runs in rotating order. Peak memory includes two warm-up batches per variant. Times exclude both warm-ups and renderer initialization. All 603 draws matched the corresponding RGBA reference, including warm-ups. Up to 28 missing glyph ranges used substitute PBFs. Real network and production workloads remain untested.

```sh
for n in 1 4 8; do
  node docs/measurements/paint-during-glyphs.ts "$SNAPSHOT" "$TILES" "$BASELINE_WASM" 7 25 separate "$n"
done
for n in 4 8; do
  node docs/measurements/paint-during-glyphs.ts "$SNAPSHOT" "$TILES" "$BASELINE_WASM" 3 25 shared "$n"
done
node docs/measurements/paint-during-glyphs.ts "$SNAPSHOT" "$TILES" "$BASELINE_WASM" 1 hold separate 8
```

### Mixed city tiles with short-lived renderers

A separate replay of the [city tile workload](short-lived-caches.md#setup) compared early painting off and on before boxing `PreparedBase`. Both paths overlapped requests and shared compiled styles, glyphs and sprites. Each concurrency level used three sequences of 100 tiles at z14–16, mixing three styles and both 1× and 2×. Each sequence started with an empty cache. Tile and glyph batch responses had independent simulated delays with a median of 50 ms. All nine pairs of sequence image hashes matched.

| Concurrent draws | Mean ms per draw, off → on | Mean of three Wasm peaks, MiB | Highest observed peak, MiB |
| ---: | ---: | ---: | ---: |
| 1 | 131.3 → 123.7 | 25.4 → 24.4 | 26.7 → 25.0 |
| 4 | 157.3 → 148.7 | 26.9 → 30.0 | 27.8 → 30.9 |
| 8 | 233.1 → 226.0 | 30.5 → 34.4 | 31.1 → 35.0 |

Each time covers a single request from renderer initialization through image return. At four and eight concurrent draws, early painting saved 7–9 ms per request while increasing the mean peak by 3–4 MiB. These measurements cover Wasm linear memory only. The local driver and snapshot are not included.

### Cost with early painting disabled

Keeping the optional prepared frame inline changed the size of every renderer. In the 47-case Wasm benchmark on Node 26.13.0, `bright z15` used 9.125 MiB before early painting (`ed92b8b`), 10.1875 MiB with the inline field (`ae9b128`) and 9.125 MiB with a boxed field. Only a draw that suspends allocates the box. The pixel buffer moves into it without copying.

Allocation boundaries vary by workload. For `bright z16.5 bearing 17°`, boxing increased the peak from 10.375 to 10.8125 MiB. The suite peak stayed at 18.375 MiB in all three builds. All 47 RGBA checks matched.

## Painting a static tile during a glyph request

The first experiment prepared just fill and line buckets. With zero TTL the median cost of preparing both on a Tokyo tile was 0.56–0.61 ms at z14 and 0.15–0.19 ms at z16 (11 runs, no artificial delay). The extra Wasm export in that experiment is unnecessary for the second approach.

The second experiment moves rasterization of the layers below the first visible symbol into the wait for a custom glyph batch. It starts only when `overlapGlyphs` is enabled, a blocking tile with zero TTL has no other outstanding resources, the core has served only this request and a 1 ms timer fires before the loader settles. It runs on the same thread as the loader. A cache hit can finish without waiting for the timer. A change of camera or style invalidates the saved pixels. Ticket matching prevents another request from resuming the draw.

The raster target holds at most 4 MiB of premultiplied pixels for the pause. This is a limit on the saved pixels only. It does not cap Wasm memory growth. The final draw takes ownership of the pixels and places labels with the newly delivered glyphs. Heatmaps, projected views, animation, queries and larger outputs use the ordinary path. The initial implementation at `cfc65e3` also excluded styles with visible non-symbol layers above a symbol. Both Tokyo styles fell into that category at z16. The next experiment below lifts that restriction.

Median wall time in milliseconds for the baseline → candidate at each simulated delay. The tail is the time from the loader returning its batch until `renderTile` completed, measured in the 25 ms case. The memory column also uses the 25 ms case.

| Style | Zoom | Scale | 25 ms | 3 ms | 0 ms | Tail (ms) | Wasm (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Liberty | 14 | 1× | 40.32 → 33.02 | 14.88 → 12.66 | 11.47 → 11.73 | 11.49 → 4.41 | 23.38 → 16.44 |
| Liberty | 14 | 2× | 47.79 → 34.43 | 25.41 → 23.22 | 24.07 → 23.88 | 18.19 → 5.01 | 25.19 → 30.31 |
| Liberty | 16 | 1× | 34.23 → 33.92 | 9.47 → 9.89 | 6.27 → 6.28 | 5.32 → 5.15 | 22.25 → 22.25 |
| Liberty | 16 | 2× | 41.44 → 41.39 | 16.70 → 16.62 | 13.92 → 14.61 | 12.30 → 12.36 | 24.06 → 24.06 |
| Americana | 14 | 1× | 37.31 → 32.36 | 13.21 → 11.42 | 9.58 → 9.55 | 7.61 → 1.97 | 20.81 → 20.81 |
| Americana | 14 | 2× | 43.85 → 32.63 | 20.01 → 18.13 | 16.35 → 16.42 | 13.24 → 2.47 | 20.81 → 20.81 |
| Americana | 16 | 1× | 34.00 → 34.01 | 10.10 → 10.20 | 7.45 → 7.63 | 4.14 → 4.12 | 20.81 → 20.81 |
| Americana | 16 | 2× | 37.36 → 37.15 | 13.33 → 13.38 | 13.78 → 15.19 | 6.30 → 6.11 | 20.81 → 20.81 |

All 624 draws matched, including warm-ups. The original replay sorted both timing arrays before counting wins, so its win counts cannot be interpreted as paired comparisons. The medians are unaffected. At z16 there was no consistent gain. Liberty at z14 and 2× grew by 5.125 MiB of linear memory. The Wasm binary grew from 1,783,960 to 1,785,604 bytes with `gzip -9nc`. Keep this opt-in. The timer lets slow I/O overlap synchronous painting, which can delay callbacks for other requests sharing the event loop. Multi-request throughput under load remains unmeasured.

Immediate batches showed noise in both directions. The largest slowdown in the table (Americana z16 at 2×) did not repeat in a separate 31-pair run with arguments `31 0` (9.69 → 9.63 ms). Across all eight configurations in that repeat, median differences ranged from −0.62 to +0.36 ms, with no change to the memory peak. All 528 draws matched.

Run from the candidate checkout with Node 24.22.1 and the same local snapshot and tile directory as the Tokyo replay below. Build `ml2drender-wasm` at `677ce57` and `cfc65e3` with `cargo build --locked -p ml2drender-wasm --target wasm32-unknown-unknown --profile wasm`. Pass the earlier module as the third argument and place the candidate module under `packages/ml2drender/wasm/`. The [replay script](paint-during-glyphs.ts) uses the same TypeScript host for both. The old module lacks the optional export and takes the ordinary path.

```sh
node docs/measurements/paint-during-glyphs.ts "$SNAPSHOT" "$TILES" "$BASELINE_WASM" 11 25,3,0
```

Each pair uses the Tokyo z14 tile at 14552/6452 or its northwest z16 descendant, 512 CSS pixels, zero margin, one custom batch and a reused compiled style. Reported times cover `renderTile` after initialization. The script alternates order, discards two warm-up pairs per condition and compares RGBA bytes on every draw. Each variant has its own module and memory. The memory figure is the maximum Wasm linear memory size observed after a draw, including warm-ups. Responses come from local files with simulated glyph latency. The snapshot lacks 31 glyph ranges, so the replay supplies the same substitute PBF on both sides. The comparison covers those fixture inputs. Full glyph coverage and real network latency remain untested.

## Roads interleaved with icons at z16

While the glyph batch is pending, limit the opaque pass to layers below the first visible symbol. Continue past an icon-only layer only when the shared filter results for every contributing tile are already available and empty. Otherwise pause before the layer. Once the glyphs arrive, place all symbols together and draw the remaining layers in style order. This keeps later opaque fills out of the saved pixels and requires no extra filter evaluation.

The comparison below uses `cfc65e3` as the baseline. The candidate combines both changes. A separate instrumented run on the same tiles reached the second arrow layer on 6 of 16 Americana tiles. Liberty always stopped at its first arrow layer. The table measures the combined benefit.

| Style | Scale | Median paired change (ms) | Faster pairs | Peak Wasm (MiB) |
|---|---:|---:|---:|---:|
| Liberty | 1× | −1.78 | 79/80 | 24.88 → 26.00 |
| Liberty | 2× | −7.36 | 79/80 | 26.69 → 31.81 |
| Americana | 1× | −0.67 | 62/80 | 20.81 → 20.81 |
| Americana | 2× | −1.39 | 70/80 | 20.81 → 20.81 |

Using Node 24.22.1 and the same setup as above, replay all 16 z16 children of the Tokyo tile with 25 ms simulated glyph latency. Each row pools five timed pairs per child after two warm-up pairs. All 896 draws including warm-ups matched their respective RGBA reference. This wider area needed substitutes for 62 missing glyph ranges. The larger Liberty memory peak at 2× matters for concurrent draws, which this sequential replay does not measure.

```sh
node docs/measurements/paint-during-glyphs.ts "$SNAPSHOT" "$TILES" "$CFC65E3_WASM" 5 25 children
```

## TileJSON arriving during a custom glyph batch

A terrain source can need two requests. The first returns a TileJSON document with tile URL templates. The second returns the elevation tile. At `08ca6d5`, a blocking draw fetching glyphs waited for the entire glyph batch before processing a newly available template. The updated host checks for dependent tiles when a TileJSON document arrives. It keeps the original glyph subscription until completion and skips additional glyph planning while that batch is pending.

In the first 1× pair with 75 ms of simulated TileJSON latency, metadata arrived at 77.6 ms. The terrain tile request started at 142.2 ms, after the glyphs were ready. With the change, metadata arrived at 77.5 ms, the tile request ran from 77.9 to 128.3 ms and the glyph request ran from 57.4 to 138.2 ms. Times are relative to the start of the draw.

| TileJSON latency | 1× before → after (ms) | 2× before → after (ms) |
| --- | ---: | ---: |
| 25 ms | 157.61 → 157.51 | 173.25 → 172.75 |
| 75 ms | 213.16 → 157.41 | 226.72 → 172.65 |
| 150 ms | 220.25 → 223.83 | 241.90 → 242.70 |

The middle case saves roughly one tile request. An earlier document already overlapped the other downloads. A later document arrived after the glyphs had finished. The direct DEM and vector-only controls changed by less than 2% in either direction. These are simulated delays with no bandwidth contention. A host that delivers all resources together cannot take advantage of separate arrival times.

Run with a local baseline checkout at `08ca6d5`, Node 24.22.1, the Berlin fixtures below and a Wasm build that exports `renderer_labels_pending`.

```sh
node scripts/bench-waterfall.ts tilejson.json 7 /path/to/baseline
```

Both hosts used the same Wasm module, zero TTL, `overlapGlyphs: true` and a custom loader. The chained cases delayed glyphs by 80 ms and tiles and sprites by 50 ms. Each condition alternated seven pairs. The medians cover drawing through RGBA output and exclude initialization and encoding. All 196 timed draws matched reference pixels. Every draw used one glyph batch. Within each condition the total number of loader calls, character counts, glyph bytes, median number of needs checks and maximum Wasm pages matched. The chained cases requested 115 characters and received 323,044 bytes of full fixture ranges. No JavaScript heap or live network measurements were made.

## Original offline replay

Run `node scripts/bench-waterfall.ts trace.json 5` from the repository root with the render fixtures and Wasm built. The script prints medians and maximum Wasm page counts as JSON lines. It records the first pair of each condition in Trace Event format. In the trace, each draw starts at its own time zero. Read the independent request lanes alongside the synchronous Wasm calls. Loader times include scheduling delays. No resource URLs or label text are recorded.

The tables come from a run on 2026-12-26 at `f05a1df` with Node 24.22.1. The early response budget is 32 MiB with a positive TTL, more than the four Berlin ranges need. Each condition alternated five pairs with the option off and on. Time covers the render call including resource waits, excluding initialization and encoding. Both modes used the same Bright Berlin vector and font fixtures, one sprite sheet at both pixel ratios and 512 CSS pixels per side. The range loader used a fresh renderer with infinite TTL. The code-point loader used zero TTL and returned the relevant fixture ranges together per font, with one delay per batch. The simulation has no bandwidth limit or network cache.

## Slower elevation tile

A single z14 output tile at 8802/5374 combines the vector tile with an independent hillshade layer. Its elevation bytes come from a terrain fixture at another location. The DEM takes 150 ms and each other resource takes 50 ms. In the first range-loader pair of an earlier run at 1x, glyph downloads started at 154 ms with the option off and 56 ms with it on. All four ranges finished before the DEM in the latter draw.

| Loader | Pixel ratio | Off (ms) | On (ms) | Glyph calls per draw |
| --- | --- | ---: | ---: | ---: |
| Range URLs | 1x | 212.3 | 161.6 | 4 |
| Range URLs | 2x | 222.4 | 171.8 | 4 |
| Code points | 1x | 213.0 | 160.4 | 1 |
| Code points | 2x | 224.0 | 174.6 | 1 |

## Slower vector tile

A view at z15.25 covers four vector tiles without a DEM. Each resource takes 50 ms except the named tile, which takes 150 ms.

| Late tile | Range URLs 1x, off → on (ms) | Code points 1x, off → on (ms) | Code-point batches, off → on |
| --- | ---: | ---: | ---: |
| None | 110.2 → 109.5 | 114.1 → 114.1 | 1 → 1 |
| 8802/5374 | 208.4 → 208.7 | 208.0 → 208.6 | 1 → 1 |
| 8802/5375 | 209.3 → 209.4 | 209.0 → 208.8 | 1 → 1 |
| 8803/5374 | 209.1 → 156.9 | 209.4 → 208.3 | 1 → 1 |
| 8803/5375 | 208.5 → 157.4 | 207.9 → 207.9 | 1 → 1 |

At 2x the range loader saved a round trip on the same two tiles. For 8803/5374 the late characters belong to ranges already delivered, and the host supplies those bytes again locally. The code-point loader sent one batch in every draw at both pixel ratios. Its 2x medians moved by between −5.6 and +6.1 ms with the same requests, which we read as noise.

Before `08ca6d5` the code-point loader started with the first label tile. Three of the four late tiles then needed a second batch and saved nothing. 8803/5375 adds no characters and saved a round trip (211.1 → 159.4 ms). Waiting gives that case up. The nine-tile comparison under [Rejected alternatives](#rejected-alternatives) shows why.

All 280 measured renders matched the corresponding reference RGBA bytes, including the zero-delay controls. Maximum Wasm pages did not increase in any pair of conditions. This excludes JavaScript memory. Early range responses are retained per draw up to 32 MiB, or 1 MiB with zero TTL. Check request counts, traffic, peak memory and latency on the target host before enabling this for large character sets. These numbers measure synthetic delays and do not predict browser frame rates or production latency.

## Tokyo with nine tiles

The [Tokyo replay](tokyo-glyphs.ts) tests what happens when a later tile needs additional characters from a range that has already arrived. The host can feed the same PBF back into Wasm if it still has the bytes. With a positive TTL, 32 MiB covered all requested ranges for both styles. The previous 4 MiB budget left Liberty requesting about 7 MB more per draw at the median. Americana saw little change between budgets.

| Style | TTL | Overlap budget | Draw (ms) | Paired change vs off (ms) | Glyph calls | Glyph MB | Total needs (ms) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| Liberty | 5 min | Off | 488.7 | — | 151 | 28.47 | 3.0 |
| Liberty | 5 min | 4 MiB | 431.5 | −49.6 | 187.5 | 35.49 | 9.3 |
| Liberty | 5 min | 32 MiB | 384.9 | −98.9 | 151 | 28.47 | 9.2 |
| Americana | 5 min | Off | 465.1 | — | 231 | 6.48 | 5.1 |
| Americana | 5 min | 4 MiB | 398.7 | −61.3 | 231 | 6.48 | 17.5 |
| Americana | 5 min | 32 MiB | 399.9 | −61.4 | 231 | 6.48 | 17.4 |
| Liberty | 0 | Off | 489.0 | — | 151 | 28.47 | 3.5 |
| Liberty | 0 | 1 MiB | 439.3 | −47.6 | 201 | 38.12 | 9.4 |
| Americana | 0 | Off | 463.7 | — | 231 | 6.48 | 5.3 |
| Americana | 0 | 1 MiB | 402.8 | −60.8 | 237 | 6.98 | 17.7 |

The [140 measured draws](tokyo-glyphs.json) matched the reference RGBA hash for each style. Values are medians of 14 seeds after two warmups. Paired changes use per-seed differences at the same TTL. At 32 MiB all 14 seeds improved for each style. Zero TTL retains at most 1 MiB to limit memory per concurrent draw. It still repeated some loader calls and improved 9 of 14 seeds for Liberty. These figures count bytes returned by the loader, including repeated responses. Actual network traffic depends on HTTP caching. The replay keeps fixtures in memory and cannot measure peak host memory.

The camera covers 1536 × 1536 CSS pixels at pixel ratio 1, centered on 14/14552/6452. Each tile and glyph request has a simulated lognormal delay with median 50 ms and log standard deviation 0.6 keyed by seed, URL and attempt. TileJSON and sprites have no added delay. There is no connection or bandwidth limit. The 76 missing glyph responses across both styles use the same Noto Sans Regular 0–255 stand-in, which affects byte counts and text coverage.

Run from the checkout root with a built Wasm package. Supply a local snapshot containing `styles/liberty.json`, `styles/americana.json` and `cache/` keyed by URL with slashes replaced by `%2F`. The tile directory contains `14-{x}-{y}.mvt` for x 14551–14553 and y 6451–6453. No resources are downloaded. Variant 0 disables overlap, and variant 1 uses the current budgets. An optional fourth argument pointing to a checkout with the positive TTL budget set to 4 MiB adds variant 2. All variants use the same Wasm module.

```sh
node docs/measurements/tokyo-glyphs.ts /path/to/snapshot /path/to/tiles /tmp/tokyo-results.json
```

## Rejected alternatives

These trials ran on 2026-12-26 with simulated delays around `08ca6d5`. Their drivers are not checked in.

**Requesting code points before the last label tile.** The nine-tile Tokyo view with `loadGlyphs` was slower with overlap than without it, because the characters were split across two batches.

| Style | Off (ms) | Early first batch (ms) | One batch, current (ms) |
| --- | ---: | ---: | ---: |
| Liberty | 261 | 288 | 259 |
| Americana | 241 | 266 | 221 |

The gain for Americana is not from overlap. In the run of the current version, off took 220 ms as well.

**Starting the second batch without waiting for the first.** With glyph responses three times slower, Americana took 327 ms with overlap off, 452 ms with an early first batch and 408 ms with both batches in flight. Splitting the request was the cost, so one batch replaced this.

**Not fetching early what the budget cannot keep.** At zero TTL the host keeps 1 MiB of early ranges, and late tiles load the others again. Holding those back removed nearly all repeated calls for Liberty on the Tokyo replay (201.5 → 152, against 151 with overlap off). It also removed the gain: 458.3 ms, against 457.0 ms with overlap off. Without the hold the draw took 414.1 ms, against 460.7 ms with overlap off in that run.

**Scanning for glyphs without the 4 ms timer that groups arrivals.** On single 512 px city tiles with `loadGlyphs`, four sequences of 150 draws averaged 129.1 ms with the timer, 129.1 ms without it and 137.5 ms with overlap off. On the Tokyo replay Liberty at zero TTL took 421.7 ms with the timer and 416.5 ms without it, while overlap off varied by 3 ms between the two runs. The timer stays.

The city tiles also show the limit of the option. It saved about 6% when each tile arrived on its own, with no extra glyph calls. When the host returned all tiles of a draw together, two sequences took the same time with it on and off (112.1 and 125.7 ms on average, off).
