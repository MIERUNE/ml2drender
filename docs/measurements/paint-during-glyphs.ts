// Run from the candidate checkout. Both modules use the same host and local snapshots.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { MapRenderer, type GlyphRequest } from '../../packages/ml2drender/src/index.ts';

const [, , snapshot, tiles, previous, rounds = '11', waits = '25,0', coverage, concurrency] = process.argv;
assert(snapshot && tiles && previous, 'expected snapshot, tile directory and baseline .wasm');
const cities = coverage === 'cities';
const ranges = cities || coverage === 'ranges';
const ttlMs = cities && concurrency === 'retained' ? Infinity : 0;
const binaries = [previous, 'packages/ml2drender/wasm/ml2drender_wasm.wasm'].map(file => readFileSync(file));
const files = new Map<string, Uint8Array>();
const substitutes = new Set<string>();
function fixture(url: string) {
  if (!files.has(url)) {
    const t = url.match(/\/14\/(\d+)\/(\d+)\.(pbf|mvt)$/);
    let file = t ? resolve(tiles, `14-${t[1]}-${t[2]}.mvt`) : resolve(snapshot, 'cache', url.replaceAll('/', '%2F'));
    if (cities && /\d+-\d+\.pbf$/.test(url)) {
      file = resolve(tiles, url.split('/').at(-1)!);
      assert.ok(existsSync(file), file);
    }
    if (!existsSync(file) && /\d+-\d+\.pbf$/.test(url)) {
      substitutes.add(url);
      file = resolve(snapshot, 'cache', 'https:%2F%2Ftiles.openfreemap.org%2Ffonts%2FNoto Sans Regular%2F0-255.pbf');
    }
    files.set(url, new Uint8Array(readFileSync(file)));
  }
  return files.get(url)!;
}

function glyphBatches(pattern: string, requests: readonly GlyphRequest[]) {
  return requests.map(({ font, codepoints }) => {
    const ranges = new Set(codepoints.map(cp => cp & ~255));
    return Buffer.concat([...ranges].map(lo =>
      fixture(pattern.replace('{fontstack}', font).replace('{range}', lo + '-' + (lo + 255)))));
  });
}

const median = (xs: number[]) => Number(xs.toSorted((a, b) => a - b)[xs.length >> 1].toFixed(2));
const views = coverage === 'children'
  ? Array.from({ length: 16 }, (_, child) => ({ z: 16, dx: child % 4, dy: Math.floor(child / 4) }))
  : [14, 16].map(z => ({ z, dx: 0, dy: 0 }));
if (coverage === 'shared' || coverage === 'separate') {
  await concurrent(Number(concurrency), coverage === 'shared', waits === 'hold');
} else if (cities) {
  for (const [city, [x, y]] of Object.entries({
    Tokyo: [14552, 6451], Berlin: [8802, 5373], 'New York': [4824, 6157],
    Beijing: [13489, 6207], Seoul: [13970, 6344], Cairo: [9613, 6757],
  })) await replay('liberty', city, x, y);
} else {
  for (const name of ['liberty', 'americana']) await replay(name);
}
console.log('Missing glyph ranges', substitutes.size);

async function replay(name: string, label = name, x = 14552, y = 6452) {
  const style = JSON.parse(readFileSync(resolve(snapshot, 'styles', name + '.json'), 'utf8'));
  if (cities) {
    for (const layer of style.layers) {
      if (layer.type === 'symbol' && layer.layout?.['text-field']) layer.layout['text-font'] = ['Noto Sans Regular'];
    }
  }
  for (const { z, dx, dy } of views) for (const pixelRatio of [1, 2]) {
    if (cities && (z !== 14 || pixelRatio !== 2)) continue;
    const k = 2 ** (z - 14);
    const tile = { z, x: x * k + dx, y: y * k + dy, tileSize: 512, pixelRatio, margin: 0 };
    let expected: Buffer | undefined;
    let expectedCalls: number | undefined;
    for (const latency of waits.split(',').map(Number)) {
      const variants = binaries.map(bytes => ({
        observed: undefined as Record<string, unknown> | undefined, painted: 0,
        wasm: new WebAssembly.Module(bytes), total: [] as number[], tail: [] as number[], peak: 0,
      }));
      for (let i = -2; i < Number(rounds); i++) {
        for (const v of i % 2 ? [...variants].reverse() : variants) {
          let delivered = 0, calls = 0;
          const renderer = await MapRenderer.init(style, {
            wasm: v.wasm, overlapGlyphs: true, cache: ttlMs ? { ttlMs } : { ttlMs, reuseStyle: true }, imageDecoder: 'wasm',
            loadResource: async url => {
              const bytes = fixture(url);
              if (ranges && /\d+-\d+\.pbf$/.test(url)) {
                calls++;
                if (latency) await delay(latency);
                delivered = performance.now();
              }
              return bytes;
            },
            loadGlyphs: ranges ? undefined : async requests => {
              calls++;
              const batches = glyphBatches(style.glyphs, requests);
              if (latency) await delay(latency);
              delivered = performance.now();
              return batches;
            },
          });
          if (ranges) {
            // Suppress the timer on the baseline as in the previous range loader.
            const backend = (renderer as any).backend;
            const w = backend.wasm;
            if (ttlMs) v.observed = undefined; // Retained renderers each own a fresh instance.
            v.observed ??= { ...w, renderer_prepare_base: v === variants[0] ? undefined : (handle: number) => {
              const result = w.renderer_prepare_base(handle);
              v.painted += result;
              return result;
            } };
            backend.wasm = v.observed;
          }
          const start = performance.now();
          const image = await renderer.renderTile(tile);
          const end = performance.now();
          v.peak = Math.max(v.peak, (renderer as any).backend.wasm.memory.buffer.byteLength / 1048576);
          expected ??= Buffer.from(image.data);
          assert.ok(expected.equals(Buffer.from(image.data)), 'RGBA mismatch');
          expectedCalls ??= ranges ? calls : 1;
          assert.ok(calls > 0);
          assert.equal(calls, expectedCalls);
          renderer.dispose();
          if (i >= 0) {
            v.total.push(end - start);
            v.tail.push(end - delivered);
          }
        }
      }
      if (ranges) console.log('PBF requests', expectedCalls, 'prepared including warmup', variants[1]!.painted,
        'paired ms', median(variants[1]!.total.map((ms, i) => ms - variants[0]!.total[i]!)));
      if (coverage === 'children') {
        const [base, head] = variants;
        console.log(JSON.stringify({ name, tile, latency, peakMiB: variants.map(v => v.peak),
          deltaMs: head!.total.map((ms, i) => ms - base!.total[i]!) }));
        continue;
      }
      console.log(label, z, pixelRatio, latency, JSON.stringify(variants.map(v => ({
        ms: median(v.total), tail: median(v.tail), MiB: v.peak,
      }))), 'wins', variants[1]!.total.filter((ms, i) => ms < variants[0]!.total[i]!).length);
    }
  }
}

// One zero-TTL renderer per request, or a single renderer serving the whole batch.
// Use a fresh module for each variant. Wasm memory cannot shrink between batches.
async function concurrent(count: number, shared: boolean, hold: boolean) {
  assert(Number.isInteger(count) && count >= 1 && count <= 16);
  const style = JSON.parse(readFileSync(resolve(snapshot, 'styles/liberty.json'), 'utf8'));
  const variants = ['off', 'before', 'after'].map((mode, i) => ({
    mode, wasm: new WebAssembly.Module(binaries[i === 1 ? 0 : 1]!),
    times: [] as number[], prepared: [] as number[], peak: 0, held: 0, cold: 0,
    painted: 0, observed: undefined as Record<string, unknown> | undefined,
  }));
  const expected: Buffer[] = [];
  for (let i = -2; i < Number(rounds); i++) {
    for (let j = 0; j < variants.length; j++) {
      const v = variants[(i + j + variants.length) % variants.length]!;
      const release = Promise.withResolvers<void>();
      v.painted = 0;
      const renderers = await Promise.all(Array.from({ length: shared ? 1 : count }, () =>
        MapRenderer.init(style, {
          wasm: v.wasm, overlapGlyphs: true, cache: { ttlMs: 0, reuseStyle: true }, imageDecoder: 'wasm',
          loadResource: async url => fixture(url),
          loadGlyphs: async requests => {
            const batches = glyphBatches(style.glyphs, requests);
            if (hold) await release.promise;
            else await delay(25);
            return batches;
          },
        })));
      const w = (renderers[0] as any).backend.wasm;
      const memory = () => w.memory.buffer.byteLength / 1048576;
      // Compiled styles are cached by exports identity. Reuse the wrapper across rounds.
      v.observed ??= { ...w, renderer_prepare_base: v.mode === 'off' ? undefined : (handle: number) => {
        const result = w.renderer_prepare_base(handle);
        v.painted += result;
        return result;
      } };
      for (const renderer of renderers) {
        const backend = (renderer as any).backend;
        assert.equal(backend.wasm.memory, w.memory);
        backend.wasm = v.observed;
      }
      const start = performance.now();
      const drawing = Promise.all(Array.from({ length: count }, (_, k) =>
        renderers[k % renderers.length]!.renderTile({
          z: 16, x: 14552 * 4 + k % 4, y: 6452 * 4 + (k >> 2), tileSize: 512, pixelRatio: 2, margin: 0,
        })));
      if (hold) {
        await delay(100);
        if (i === -2) v.held = memory();
        release.resolve();
      }
      const frames = await drawing;
      const elapsed = performance.now() - start;
      if (i === -2) v.cold = memory();
      v.peak = Math.max(v.peak, memory());
      if (i >= 0) {
        v.times.push(elapsed);
        v.prepared.push(v.painted);
      }
      for (const [k, frame] of frames.entries()) {
        expected[k] ??= Buffer.from(frame.data);
        assert.ok(expected[k]!.equals(Buffer.from(frame.data)), 'RGBA mismatch');
      }
      for (const renderer of renderers) renderer.dispose();
    }
  }
  console.log(JSON.stringify({ count, shared, hold, substitutes: substitutes.size,
    variants: variants.map(v => ({ mode: v.mode, cold: v.cold, peak: v.peak, held: v.held,
      painted: median(v.prepared), ms: median(v.times) })) }));
}
