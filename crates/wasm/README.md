# ml2drender-wasm

## Memory limits

Set `memoryLimit` when initializing a renderer or session. The same compiled module can run with different limits.

```ts
const renderer = await MapRenderer.init(style, { wasm, memoryLimit: 96 * 1024 * 1024 });
```

`MapRenderer.init` and `createMapSession` default to 128 MiB per instance. `createBrowserMap` and `createBrowserSession` default to 512 MiB, in a worker or on the main thread. Memory starts at the same size with either limit and grows on demand. The JS binding accepts an integer byte count from 8 MiB through 2 GiB and rounds down to whole 64 KiB pages. The limit stays fixed for the life of the instance. Zero-TTL renderers share an instance only when both the module and the effective limit match. Older modules with internal memory still work when the option is omitted. Specifying a limit for such a module raises an error.

Static data, the stack, renderer state, input buffers and outputs count toward the limit. The host also needs memory for other instances, downloads, JavaScript and copies of the results. For zero-TTL rendering, reuse a small set of limits. Each distinct limit keeps a separate instance cached for the lifetime of the module.

Each instance accepts up to 256 simultaneous input buffers totaling at most half its memory limit. A single RGBA frame, including the pixel ratio and margins, must also fit within half the limit. These checks do not reserve space for other renderers or intermediate allocations.

## Host contract

Hosts that instantiate the module directly must now supply a fresh `env.memory` for each instance. The engine enforces its maximum. Pass the same page-aligned byte count to `init_memory_limit` once before using the renderer so its input and frame checks match. Omitting this call selects the default 128 MiB for those checks.

```js
const bytes = 96 * 1024 * 1024;
const memory = new WebAssembly.Memory({ initial: 24, maximum: bytes / 65536 });
const { exports: w } = await WebAssembly.instantiate(module, {
  env: { memory },
  ml2drender: { word_starts: () => 0 },
});
if (!w.init_memory_limit(bytes)) throw new Error('Invalid Wasm memory limit');
```

The snippet uses a compiled module and the standard build. Use `initial: 32` for the larger static tables in the `font-faces` build. The interruptible build also needs `ml2drender.interrupted`.

`ml2drender.word_starts(ptr, len)` finds the words of labels in Thai, Lao, Khmer and Burmese that are too long for one line. It receives `len` UTF-16 code units at `ptr`, replaces each with 1 where a word starts and 0 elsewhere, and returns 1. Return 0, as above, to keep such labels on one line. `packages/ml2drender/src/words.ts` does this with `Intl.Segmenter`. It must not throw or call the module.

- Check the return value of `alloc(len)` before copying. Zero indicates an empty input or a failed allocation. For nonempty inputs the JS binding throws a `RangeError` on failure. Release each successful allocation once with the original pointer and length.
- Input ranges must fit within one live allocation. Encoders can also read the current output or a renderer's settled RGBA. Copy the output before another call replaces or clears it. Never write outside the buffers assigned by `alloc`. A host with access to the exported memory is trusted.
- Renderer, projection, style, index and cache handles are opaque and local to one instance. Release them with their matching free functions. IDs are never reassigned within the instance.
- `renderer_set_view`, `renderer_set_pixel_pan` and `renderer_set_projected_view` return 1 on success and 0 on failure. Read the error via `out_ptr()` and `out_len()`. A refused frame size leaves the previous view in place.
- After an input or size rejection the instance remains usable. A trap can still occur if a deeper allocation in the renderer exhausts linear memory. Discard the entire instance on a trap, as the JS binding does. Its sessions then continue on a new instance. The handles and retained data of the old one mean nothing there.

## Local checks

Run from the repository root.

```sh
cargo test --locked -p ml2drender-wasm
pnpm build:wasm
node crates/wasm/tests/limits.ts
```

The test instantiates one compiled module with 16 MiB and 128 MiB limits. It accepts a module path as its first argument. CI runs a fixed sequence of allocations and releases, and the weekly job runs a longer sequence with a new seed.
