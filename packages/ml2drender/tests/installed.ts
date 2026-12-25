// The packed package, installed from its tarball, renders in Node.
// Run from a directory where the tarball is installed: cp tests/installed.ts <dir> && node <dir>/installed.ts
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { MapRenderer } from '@ml2drender/wasm';

const require = createRequire(import.meta.url);
for (const file of ['renderer.wasm', 'renderer-full.wasm']) {
  const wasm = await WebAssembly.compile(readFileSync(require.resolve(`@ml2drender/wasm/${file}`)));
  const renderer = await MapRenderer.init({ version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#f00' } }] }, { wasm });
  const image = await renderer.renderTile({ z: 0, x: 0, y: 0 });
  assert.deepEqual([...image.data.subarray(0, 4)], [255, 0, 0, 255]);
  assert.deepEqual([...(await image.toPng()).subarray(1, 4)], [...Buffer.from('PNG')]);
  const jpeg = await image.toJpeg(80);
  const webp = await image.toWebp();
  assert.deepEqual([...jpeg.subarray(0, 2)], [0xff, 0xd8]);
  assert.deepEqual([...webp.subarray(8, 12)], [...Buffer.from('WEBP')]);
  if (file === 'renderer-full.wasm') {
    for (const bytes of [jpeg, webp]) {
      const raster = await MapRenderer.init({
        version: 8,
        sources: { s: { type: 'raster', tiles: ['local://tile/{z}/{x}/{y}'] } },
        layers: [{ id: 'r', type: 'raster', source: 's' }],
      }, { wasm, loadResource: async () => bytes });
      const { data } = await raster.renderTile({ z: 0, x: 0, y: 0 });
      // Allow for lossy JPEG rounding.
      assert.ok(data[0] >= 250 && data[1] <= 5 && data[2] <= 5 && data[3] === 255);
    }
  }
  console.log(`ok: installed package renders with ${file}`);
}
