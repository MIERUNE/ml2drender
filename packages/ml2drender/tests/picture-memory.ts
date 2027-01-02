// Each picture uses the memory the last one left: Wasm memory never shrinks, and a host such as
// Cloudflare Workers allows 128 MiB. A picture takes 16 MiB here.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const memories: WebAssembly.Memory[] = [];
const { Memory } = WebAssembly;
WebAssembly.Memory = class extends Memory {
  constructor(limits: WebAssembly.MemoryDescriptor) {
    super(limits);
    memories.push(this);
  }
};
const { MapRenderer } = await import('../src/index.ts');
const wasm = await WebAssembly.compile(readFileSync(
  process.argv[2] ?? new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const presets = JSON.parse(readFileSync(
  new URL('../../../examples/browser/src/projjson-presets.json', import.meta.url), 'utf8')) as { label: string; projjson: object }[];
const laea = presets.find(p => p.label === 'LAEA Europe (EPSG:3035)')!.projjson;
const ring = Array.from({ length: 61 }, (_, i) => {
  const angle = i / 30 * Math.PI;
  return [13.4 + 3 * Math.cos(angle), 52.5 + 2 * Math.sin(angle)];
});
const style = (type: 'fill' | 'circle', projection: 'mercator' | 'globe') => ({
  version: 8 as const,
  projection: { type: projection },
  sources: { s: { type: 'geojson' as const, data: { type: 'Feature' as const, properties: {}, geometry: { type: 'Polygon' as const, coordinates: [ring] } } } },
  layers: [
    { id: 'b', type: 'background' as const, paint: { 'background-color': 'white' } },
    { id: 'l', type, source: 's' },
  ],
});
const size = { width: 1024, height: 1024, pixelRatio: 2 };
const picture = 2048 * 2048 * 4;

for (const type of ['fill', 'circle'] as const) {
  for (const view of ['mercator', 'globe', 'projected'] as const) {
    test(`${type} layers in ${view} views take less than two pictures`, async () => {
      memories.length = 0;
      const renderer = await MapRenderer.init(style(type, view === 'globe' ? 'globe' : 'mercator'), { wasm });
      const camera = view === 'projected' ? renderer.projected({
        projjson: laea, tileMatrixSet: { origin: [-2e7, 2e7], extentAtZoom0: 2 * Math.PI * 6378137 },
      }) : renderer;
      for (let i = 0; i < 4; i++) {
        await camera.renderView({ center: [13.4, 52.5], zoom: (view === 'globe' ? 3 : 6) + i / 10, ...size });
      }
      const peak = memories.reduce((sum, memory) => sum + memory.buffer.byteLength, 0);
      assert.ok(peak > picture && peak < 2 * picture, `${(peak / picture).toFixed(2)} pictures`);
      renderer.dispose();
    });
  }
}
