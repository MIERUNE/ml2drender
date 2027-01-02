# Rendering maps in a Cloudflare Worker

This example runs the workspace Wasm module in a real local Worker. Each draw owns its renderer and disposes it in a finally block. Renderers share a Wasm instance with `ttlMs: 0`. A bounded `createCache()` keeps compiled styles and decoded glyphs across tile and static requests. Static requests fetch the style each time and reuse the compiled version only when the serialized style matches. Only tile requests reuse sprites, so a static overlay can have different pixels under the same image URL.

## Run locally

Use the repository's Node and pnpm versions. From the repository root, run the following commands.

```sh
pnpm install --frozen-lockfile
pnpm build:wasm
pnpm test:workers
pnpm bench:workers
pnpm --filter demo-workers dev
```

After dependency installation and the Wasm build, tests and benchmarks need no external fixtures or network services. The runner starts a loopback HTTP server and Wrangler with `wrangler.local.jsonc`. The server synthesizes a vector point with a two-range label, a DEM, a sprite sheet and glyphs. Both glyph delivery modes use the same glyph records. The local presets exercise the pipeline and do not reproduce the public cartography.

Open these paths on `http://127.0.0.1:8787` in dev mode. Set `PORT` to change the port.

- `/health` checks that Wrangler supplied a compiled Wasm module.
- `/tiles/liberty/14/14552/6452.png` returns a 512-pixel tile.
- `/tiles/bright/14/14552/6452@2x.webp` returns a 1024-pixel tile. Use either the suffix or `?ratio=1|2`.
- `/static?style=liberty&center=139.76,35.68&zoom=14&width=640&height=400&bearing=15` returns a PNG.
- `/static?bbox=139.74,35.66,139.78,35.70&width=640&height=400&ratio=2` fits west, south, east and north into the output using the same camera helper as the JS API. Supply a non-wrapping box or a center and zoom.

Static sizes are CSS pixels. Each physical dimension is capped at 2048. Styles are limited to `liberty` and `bright`. Invalid parameters return 400 and unknown styles return 404. Missing data resources use the renderer's normal missing-resource behavior. Failure to obtain a style or a required batch returns 502. The Worker passes the request signal through rendering and upstream fetches. The local proxy may finish a disconnected request. The test also injects a timed signal inside workerd and checks that the specific pending batch socket closes.

## Offline experiments

Both routes use `renderEncoded()` so only the finished file crosses from Wasm into JavaScript. The [paired measurements](../../docs/measurements/static-worker.md) compare it with returning RGBA and then encoding the file.

```sh
TILES_MS=5 DEM_MS=15 GLYPHS_MS=25 SPRITES_MS=2 ROUNDS=20 pnpm bench:workers
```

See [a local replay](benchmark.md) for example results. The four independent delays above are the defaults. The default round count is five. To substitute your own tile files, set `SNAPSHOT` to a directory containing `tiles/{z}/{x}/{y}.mvt` and `dem/{z}/{x}/{y}.png`. Provide a `places` layer with a point and a `name` attribute, and Terrarium DEMs. The test font only has A and あ. The mock serves assets locally with no fallback to the Internet. Run CI tests with the generated data and default delays.

Set `METADATA_MS=15` to serve the vector source through TileJSON and add 15 ms each to the style and TileJSON responses. This mode explicitly marks both documents public and fresh. Without the variable the fixture uses an inline tile template and an uncached style.

Tile requests with sharing enabled also keep up to four style or TileJSON responses per condition in JS, each at most 128 KiB. Only successful draws publish them. Reuse requires explicit `public` and `max-age` directives and lasts at most 60 seconds within the remaining freshness lifetime. Unknown directives, cookies and variants other than Accept-Encoding bypass reuse. Static requests skip this cache. `X-Document-Hits` and the benchmark's `documentHits` count avoided requests. `X-Cache-Size-KiB` covers the renderer cache only.

Every run tests 1, 4 and 8 concurrent draws, mixing 1× and 2× at four z14 coordinates. The synthetic tile repeats at every coordinate. This makes cache reuse unusually favorable. Varying the coordinates does not simulate a real city's character distribution. Each of the eight combinations of `cache=on|off`, `overlap=0|1` and `glyphs=range|batch` runs in sequence. Each enabled cache has an independent budget of 4 MiB for compiled styles, 2 MiB for glyphs and 3 MiB for sprites. Changes to concurrency reuse the same condition's cache. Isolate memory and JIT state persist across conditions. Repeat runs for timing comparisons.

The mock accepts one POST to `/batch` with the JSON array of font stacks and missing code points supplied by `loadGlyphs`. It returns one glyph PBF per stack, in order, each prefixed by its byte length as a little-endian uint32. No range fetches occur on the Worker in this mode.

The runner writes two local files under `examples/cloudflare-workers/dist/`.

- `bench.json` reports client p50, p95 and mean times, first and last completion per group, errors, fetch counts, payload bytes, server timings and linear memory samples. A first draw per isolate and a first draw per condition are identified by separate counters. These are observations of the running process. A warm request may still miss an asset. A missing series is reported as null. Inspect the memory history across long runs for growth.
- `trace.json` contains Chrome Trace events for the first round of each local case. Open the file in a trace viewer such as Perfetto. Relative Worker offsets are aligned to the client request start, so cross-request timing is approximate. The local harness observes synchronous Wasm calls using an instance-stable wrapper and async context. Base painting only occurs on eligible tiles during an outstanding glyph request. Final rendering includes symbol work and any remaining layers. The public API cannot time symbols alone. A zero duration can reflect timer resolution.

`X-Glyph-Wait` counts draws that requested glyphs even if other work covered all the latency. `X-Upstream-Bytes` counts response payload bytes read by the loader. `Server-Timing` reports summed upstream durations, which can overlap, and total elapsed time. The local probe splits `render` and `encode` at the Wasm encoder entry. Render time includes I/O. Encode time includes the copy of the finished file. Without this probe the optional trace records a combined `render_encoded` span. `X-Wasm-Memory-MiB` is available only with the local probe. The cache size estimate overlaps with linear memory. JS heap and in-flight buffers also count toward the [128 MB per-isolate limit](https://developers.cloudflare.com/workers/platform/limits/). Local concurrency tests cannot certify production memory usage.

### Memory during overlapping requests

After the standard Wasm build, run each concurrency level in a fresh local Worker from the repository root.

```sh
pnpm --filter demo-workers exec node tools/local.ts memory 1
pnpm --filter demo-workers exec node tools/local.ts memory 4
pnpm --filter demo-workers exec node tools/local.ts memory 8
```

Each run issues the same 80 requests, alternating 1024 × 1024 PNG tiles and static maps. The JSON records the baseline after the health check, each batch and a sample after one idle second. Compare later batches to see what stays allocated after the cache warms up. No garbage collection is forced.

- `active` is the most handlers active at a request's start in this batch, including that request. It checks how much work actually overlapped in the isolate.
- `wasmMiB` is the largest shared linear memory size reported by the responses. It can include growth from earlier batches.
- `peak` and `end` give the sampled maximum and the end of the batch in bytes. The local inspector reports V8 heap in use (`usedSize`), embedder heap in use (`embedderHeapUsedSize`) and backing storage such as ArrayBuffers (`backingStorageSize`). The driver waits 10 ms between samples. Synchronous work can delay them and hide short spikes.

Keep the counters separate. Their peaks can occur at different times, and the inspector does not account for all runtime allocations. This local experiment cannot certify a deployment against the Workers isolate limit. The synthetic resources favor cache reuse and the inspector itself adds overhead.

## Private deployment (Cloudflare Workers Builds)

`wrangler.jsonc` disables `workers.dev` and preview URLs (`"workers_dev": false`, `"preview_urls": false`), caps per-request CPU time at 15 seconds and enables Workers observability. Attach a Custom Domain protected by [Cloudflare Access](https://developers.cloudflare.com/cloudflare-one/policies/access/) so unauthorized requests are blocked before the Worker starts. For an extra application-layer guard, set `AUTH_TOKEN` via `wrangler secret put AUTH_TOKEN` to require `Authorization: Bearer <token>` on every route including `/health`.

Each successful CI run on `main` uploads `ml2drender_wasm.wasm` and `wasm-main.json` to the rolling `wasm-main` prerelease (`.github/workflows/wasm-release.yml`). To deploy with Cloudflare Workers Builds without installing Rust or storing a Cloudflare API token in GitHub:

- **Production branch**: `main` (disable non-production / PR preview builds)
- **Root directory**: `/`
- **Build command**: `pnpm --filter demo-workers run fetch-wasm`
- **Deploy command**: `pnpm --filter demo-workers exec wrangler deploy`
- Optionally set `STRICT_WASM_COMMIT=1` in Workers Builds and add the Worker's Deploy Hook URL as the `WORKERS_DEPLOY_HOOK` GitHub secret so deployments trigger right after `wasm-main` updates for the matching commit.

From this directory, run `pnpm bundle` for a dry run, or `pnpm exec wrangler deploy` to deploy manually. Only deploy `wrangler.jsonc`. It imports the precompiled module, uses OpenFreeMap styles and range PBFs, restricts upstream URLs to HTTPS on tiles.openfreemap.org and rejects redirects. Observe [OpenFreeMap attribution requirements](https://openfreemap.org/) when displaying images. Responses are uncached to allow measurement. Add appropriate rate limits and access controls before exposing the service.

The default configuration disables experimental query parameters. Use a private benchmark deployment with `ENABLE_BENCH_CONTROLS=1` to compare range requests. Run `pnpm bench:workers https://your-worker.example` from the repository root against a deployment you control. Set `CF_ACCESS_CLIENT_ID` and `CF_ACCESS_CLIENT_SECRET` when targeting a Cloudflare Access-protected hostname, and `BENCH_AUTH_TOKEN` when `AUTH_TOKEN` is configured. For the full matrix, also set a trusted HTTPS `GLYPH_BATCH_URL` in that deployment and set `BATCH=1` on the driver. The endpoint must implement the batch protocol above and return matching font data. Do not direct a load test at public services without permission.

[Workers limits](https://developers.cloudflare.com/workers/platform/limits/) include 10 ms CPU and 50 subrequests per request on Free. Paid allows up to five minutes of CPU with suitable configuration and 10,000 subrequests. Large maps may exceed the Free limits. The current bundle limit is 64 MiB uncompressed. [Production clocks](https://developers.cloudflare.com/workers/runtime-apis/performance/) advance after I/O. Use client latency and Workers CPU metrics in deployment. Error 1102 may indicate CPU or memory exhaustion. Check the invocation outcome to distinguish them.
