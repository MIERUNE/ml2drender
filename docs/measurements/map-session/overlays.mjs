import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createMapSession } from '../../../packages/ml2drender/src/index.ts';

const [, , vm, assets] = process.argv;
const { fixture, snapshot, paint, filter, view } = await import(pathToFileURL(
  resolve(vm, 'docs/measurements/reactive-map/fixture.mjs'),
));
const wasm = await WebAssembly.compile(await readFile('target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm'));
for (const name of ['liberty', 'americana']) {
  const f = await fixture(process.cwd(), assets, name);
  // Move just the test source, state and layer into a fragment. A fresh
  // renderer with the original flat style serves as the pixel reference.
  const { local, ...sources } = f.base.sources;
  const { selectedId, ...state } = f.base.state;
  const style = { ...f.base, sources, state };
  const input = (radius, rank) => ({
    style, view, overlays: [{
      scope: 'points', style: {
        sources: { local }, state: { selectedId },
        layers: [{ id: 'dots', source: 'local', type: 'circle', paint: paint(radius), filter: filter(rank) }],
      },
    }],
  });
  const session = createMapSession({ wasm, immutable: true, loadResource: async () => null });
  try {
    for (const [radius, rank] of [[5, 1], [11, 2], [5, 1]]) {
      const result = await session.submit(input(radius, rank));
      assert.equal(result.status, 'applied', JSON.stringify(result));
      assert.deepEqual((await session.render()).image.data, await f.fresh(snapshot(f.base, paint(radius), filter(rank))));
    }
    const times = [];
    for (let i = 0; i < 112; i++) {
      const next = i % 2 ? input(5, 1) : input(11, 2);
      const start = performance.now();
      const result = await session.submit(next);
      if (i >= 12) times.push((performance.now() - start) * 1000);
      assert.equal(result.status, 'applied');
    }
    times.sort((a, b) => a - b);
    console.log(name, { p50_us: times[49].toFixed(1), p95_us: times[94].toFixed(1) });
  } finally {
    session.dispose();
  }
}
