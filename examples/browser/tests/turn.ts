import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import type { StyleSpecification } from '@ml2d/render';
import { ContinuousRenderer } from '../../../packages/ml2drender/internal/continuous.ts';

const style: StyleSpecification = {
  version: 8,
  sources: { east: { type: 'geojson', data: { type: 'Polygon', coordinates: [[[1, -60], [60, -60], [60, 60], [1, 60], [1, -60]]] } } },
  layers: [
    { id: 'paper', type: 'background', paint: { 'background-color': '#ffffff' } },
    { id: 'east', type: 'fill', source: 'east', paint: { 'fill-color': '#ff0000', 'fill-antialias': false } },
  ],
};

test('a continuous view rolls, tilts and returns to level', async t => {
  const url = new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url);
  const renderer = await ContinuousRenderer.init(style, { wasm: await WebAssembly.compile(readFileSync(url)) });
  t.after(() => renderer.dispose());
  const view = { center: [0, 0] as [number, number], zoom: 3, width: 64, height: 64 };
  const draw = async (turn: { bearing?: number; pitch?: number; roll?: number }) => (await renderer.renderView({ ...view, ...turn })).data;
  const level = await draw({});
  // Without a tilt, a roll looks like as much bearing.
  const rolled = await draw({ roll: 90 });
  assert.notDeepEqual(rolled, level);
  assert.deepEqual(rolled, await draw({ bearing: 90 }));
  // With one, they differ: the far side of the map goes to the side of the screen.
  assert.notDeepEqual(await draw({ pitch: 50, roll: 90 }), await draw({ pitch: 50, bearing: 90 }));
  assert.deepEqual(await draw({}), level);
  // Moves by whole pixels are only for level maps. This one is drawn in full.
  const pan = { origin: view.center, dx: 0, dy: 0 };
  for (const turn of [{ pitch: 50 }, { roll: 90 }]) {
    assert.deepEqual((await renderer.renderPixelPan({ ...view, ...turn }, pan)).data, await draw(turn));
  }
  await assert.rejects(draw({ roll: NaN }), /roll must be finite/);
});
