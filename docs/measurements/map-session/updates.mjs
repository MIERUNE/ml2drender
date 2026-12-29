import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createMapSession } from '../../../packages/ml2drender/src/index.ts';

// Use the exact same point layer, view and fresh-render oracle as ADR 0002.
const [, , vm, assets] = process.argv;
const { fixture, snapshot, paint, filter, view } = await import(pathToFileURL(
  resolve(vm, 'docs/measurements/reactive-map/fixture.mjs'),
));
const wasm = await WebAssembly.compile(await readFile('target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm'));
for (const name of ['liberty', 'americana']) {
  const f = await fixture(process.cwd(), assets, name);
  for (const immutable of [false, true]) {
    const session = createMapSession({ wasm, immutable, loadResource: async () => null });
    try {
      const submit = style => session.submit({ style, view });
      assert.equal((await submit(f.initial)).status, 'applied');
      const times = [];
      for (let i = 0; i < 112; i++) {
        const style = snapshot(f.base, paint(5), filter(1));
        const start = performance.now();
        const result = await submit(style);
        if (i >= 12) times.push((performance.now() - start) * 1000);
        assert.equal(result.status, 'unchanged');
      }
      times.sort((a, b) => a - b);
      for (const [radius, rank] of [[5, 1], [11, 2], [5, 1]]) {
        const style = snapshot(f.base, paint(radius), filter(rank));
        const result = await submit(style);
        assert.ok(['applied', 'unchanged'].includes(result.status));
        const frame = await session.render();
        assert.deepEqual(frame.image.data, await f.fresh(style));
      }
      console.log(name, { immutable, p50_us: times[49].toFixed(1), p95_us: times[94].toFixed(1) });
    } finally {
      session.dispose();
    }
  }
}
