// Controlled drag from one fixed pointer-down view. No DOM, network or timers.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import * as wasmApi from '../../../packages/ml2drender/src/index.ts';
import * as nodeApi from '../../../packages/ml2drender-node/src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL(
  '../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url,
)));
const view = { center: [0, 0], zoom: 4, width: 320, height: 200 };
const style = {
  version: 8, sources: { g: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
  layers: [{ id: 'dot', type: 'circle', source: 'g', paint: { 'circle-color': 'red' } }],
};
const from = [160, 100];
const percentiles = times => {
  times.sort((a, b) => a - b);
  return [0.5, 0.95].map(p => +(times[Math.ceil(times.length * p) - 1] * 1000).toFixed(1));
};
for (const [binding, api] of [['wasm', wasmApi], ['node', nodeApi]]) {
  const methods = [
    ['direct', x => ({ ...view, center: [(from[0] - x) * 360 / (512 * 2 ** view.zoom), 0] })],
    ['gesture', x => api.transformMercatorView(view, { from, to: [x, 100] })],
  ].map(([name, move]) => ({
    name, move, session: api.createMapSession({ wasm, immutable: true, queryable: true }),
    accept: [], present: [], total: [],
  }));
  for (let i = 0; i < 220; i++) {
    const x = 80 + Math.abs(i % 320 - 160);
    // Alternate which session draws first. Both see the same pointer samples.
    for (const method of methods.reverse()) {
      const { move, session } = method;
      const start = performance.now();
      const result = await session.submit({ view: move(x), style });
      const applied = performance.now();
      const frame = await session.render();
      const presented = session.present(frame, () => {});
      const end = performance.now();
      assert.equal(result.status, 'applied');
      assert.ok(presented);
      const map = session.presented.getSnapshot();
      assert.deepEqual(map.project([0, 0]), [x, 100]);
      assert.equal(map.queryRenderedFeatures([x, 100]).features.length, 1);
      assert.equal(frame.image.data[(100 * view.width + x) * 4], 255);
      if (i >= 20) {
        method.accept.push(applied - start);
        method.present.push(end - applied);
        method.total.push(end - start);
      }
    }
  }
  for (const { name, session, accept, present, total } of methods) {
    session.dispose();
    console.log({ binding, name, accept: percentiles(accept), present: percentiles(present), total: percentiles(total) });
  }
}
