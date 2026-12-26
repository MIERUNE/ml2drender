// Run from the candidate checkout. Both modules use the same host and local snapshots.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { MapRenderer } from '../../packages/ml2drender/src/index.ts';

const [, , snapshot, tiles, previous, rounds = '11', waits = '25,0'] = process.argv;
assert(snapshot && tiles && previous, 'expected snapshot, tile directory and baseline .wasm');
const binaries = [previous, 'packages/ml2drender/wasm/ml2drender_wasm.wasm'].map(file => readFileSync(file));
const files = new Map<string, Uint8Array>();
const substitutes = new Set<string>();
function fixture(url: string) {
  if (!files.has(url)) {
    const t = url.match(/\/14\/(\d+)\/(\d+)\.(pbf|mvt)$/);
    let file = t ? resolve(tiles, `14-${t[1]}-${t[2]}.mvt`) : resolve(snapshot, 'cache', url.replaceAll('/', '%2F'));
    if (!existsSync(file) && /\d+-\d+\.pbf$/.test(url)) {
      substitutes.add(url);
      file = resolve(snapshot, 'cache', 'https:%2F%2Ftiles.openfreemap.org%2Ffonts%2FNoto Sans Regular%2F0-255.pbf');
    }
    files.set(url, new Uint8Array(readFileSync(file)));
  }
  return files.get(url)!;
}

const median = (xs: number[]) => Number(xs.sort((a, b) => a - b)[xs.length >> 1].toFixed(2));
for (const name of ['liberty', 'americana']) {
  const style = JSON.parse(readFileSync(resolve(snapshot, 'styles', name + '.json'), 'utf8'));
  for (const z of [14, 16]) for (const pixelRatio of [1, 2]) {
    const k = 2 ** (z - 14);
    const tile = { z, x: 14552 * k, y: 6452 * k, tileSize: 512, pixelRatio, margin: 0 };
    let expected: Buffer | undefined;
    for (const latency of waits.split(',').map(Number)) {
      const variants = binaries.map(bytes => ({
        wasm: new WebAssembly.Module(bytes), total: [] as number[], tail: [] as number[], peak: 0,
      }));
      for (let i = -2; i < Number(rounds); i++) {
        for (const v of i % 2 ? [...variants].reverse() : variants) {
          let delivered = 0, calls = 0;
          const renderer = await MapRenderer.init(style, {
            wasm: v.wasm, overlapGlyphs: true, cache: { ttlMs: 0, reuseStyle: true }, imageDecoder: 'wasm',
            loadResource: async url => fixture(url),
            loadGlyphs: async requests => {
              calls++;
              const batches = requests.map(({ font, codepoints }) => {
                const ranges = new Set(codepoints.map(cp => cp & ~255));
                return Buffer.concat([...ranges].map(lo =>
                  fixture(style.glyphs.replace('{fontstack}', font).replace('{range}', lo + '-' + (lo + 255)))));
              });
              if (latency) await delay(latency);
              delivered = performance.now();
              return batches;
            },
          });
          const start = performance.now();
          const image = await renderer.renderTile(tile);
          const end = performance.now();
          v.peak = Math.max(v.peak, (renderer as any).backend.wasm.memory.buffer.byteLength / 1048576);
          expected ??= Buffer.from(image.data);
          assert.ok(expected.equals(Buffer.from(image.data)), 'RGBA mismatch');
          assert.equal(calls, 1);
          renderer.dispose();
          if (i >= 0) {
            v.total.push(end - start);
            v.tail.push(end - delivered);
          }
        }
      }
      console.log(name, z, pixelRatio, latency, JSON.stringify(variants.map(v => ({
        ms: median(v.total), tail: median(v.tail), MiB: v.peak,
      }))), 'wins', variants[1]!.total.filter((ms, i) => ms < variants[0]!.total[i]!).length);
    }
  }
}
console.log('Missing glyph ranges', substitutes.size);
