// Unknown layers leave the white background intact; fill-extrusion renders and pitch/roll work in standard builds.
// Run: node tests/unsupported-layers.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const unknownStyle: StyleSpecification = {
  version: 8,
  sources: {},
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ffffff' } },
    { id: 'future', type: 'unknown' } as never,
  ],
};
const unknownRenderer = await MapRenderer.init(unknownStyle, { wasm });
const unknown = await unknownRenderer.renderView({ center: [140, 37], zoom: 4, width: 64, height: 32 });
assert.deepEqual([...unknown.data.subarray((16 * 64 + 32) * 4, (16 * 64 + 32) * 4 + 4)], [255, 255, 255, 255]);

const style: StyleSpecification = {
  version: 8,
  sources: { box: { type: 'geojson', data: { type: 'Feature', properties: {}, geometry: { type: 'Polygon', coordinates: [[[130, 30], [150, 30], [150, 45], [130, 45], [130, 30]]] } } } },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ffffff' } },
    { id: 'box', type: 'fill-extrusion', source: 'box', paint: { 'fill-extrusion-color': '#0000ff', 'fill-extrusion-height': 10 } },
    { id: 'future', type: 'unknown' } as never,
  ],
};
const renderer = await MapRenderer.init(style, { wasm });
const { data } = await renderer.renderView({ center: [140, 37], zoom: 4, width: 64, height: 32 });
const [r, g, b, a] = data.subarray((16 * 64 + 32) * 4, (16 * 64 + 32) * 4 + 4);
assert.ok(r < 50 && g < 50 && b > 150 && a === 255, `expected blue extrusion, got [${r}, ${g}, ${b}, ${a}]`);

// Verify pitch (0..=85) and roll (finite) work on MapRenderer.renderView and reject invalid values.
const buildingStyle: StyleSpecification = {
  version: 8,
  sources: {
    box: {
      type: 'geojson',
      data: {
        type: 'Feature',
        properties: {},
        geometry: {
          type: 'Polygon',
          coordinates: [[[139.7665, 35.6808], [139.7675, 35.6808], [139.7675, 35.6816], [139.7665, 35.6816], [139.7665, 35.6808]]],
        },
      },
    },
  },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ffffff' } },
    { id: 'box', type: 'fill-extrusion', source: 'box', paint: { 'fill-extrusion-color': '#0000ff', 'fill-extrusion-height': 20 } },
  ],
};
const buildingRenderer = await MapRenderer.init(buildingStyle, { wasm });
const flat = await buildingRenderer.renderView({ center: [139.767, 35.6812], zoom: 16, width: 128, height: 128 });
const pitched = await buildingRenderer.renderView({ center: [139.767, 35.6812], zoom: 16, pitch: 45, width: 128, height: 128 });
assert.notDeepEqual(pitched.data, flat.data, 'pitch: 45 should change the rendered view');
const rolled = await buildingRenderer.renderView({ center: [139.767, 35.6812], zoom: 16, pitch: 45, roll: 90, width: 128, height: 128 });
assert.notDeepEqual(rolled.data, pitched.data, 'roll: 90 should change the rendered view');
await assert.rejects(buildingRenderer.renderView({ center: [139.767, 35.6812], zoom: 16, pitch: -1, width: 128, height: 128 }), RangeError);
await assert.rejects(buildingRenderer.renderView({ center: [139.767, 35.6812], zoom: 16, pitch: 86, width: 128, height: 128 }), RangeError);
await assert.rejects(buildingRenderer.renderView({ center: [139.767, 35.6812], zoom: 16, roll: Number.NaN, width: 128, height: 128 }), RangeError);
console.log('ok: unknown layers are left out, fill-extrusion renders, and pitch/roll work');
