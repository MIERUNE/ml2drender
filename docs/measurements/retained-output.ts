// Compare complete MapSession frames from two builds, including the copy to JS.
// Run with the two .wasm paths, baseline first. No downloads or renderer hooks.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mock } from 'node:test';
import { createMapSession, type StyleSpecification } from '../../packages/ml2drender/src/index.ts';

const files = process.argv.slice(2);
assert.equal(files.length, 2, 'expected baseline.wasm and candidate.wasm');
const modules = await Promise.all(files.map(path => WebAssembly.compile(readFileSync(path))));
const memory = new Map<WebAssembly.Module, WebAssembly.Memory>();
const instantiate = WebAssembly.instantiate;
const spy = mock.method(WebAssembly, 'instantiate', async (module: WebAssembly.Module, imports?: WebAssembly.Imports) => {
  const instance = await instantiate(module, imports);
  memory.set(module, instance.exports.memory as WebAssembly.Memory);
  return instance;
});

async function compare(size: number, opacity: number) {
  const sessions = modules.map(wasm => createMapSession({ wasm, immutable: true, queryable: true, cache: { ttlMs: Infinity } }));
  const elapsed: number[][] = [[], []];
  const view = { center: [0, 0] as [number, number], zoom: 12, width: size, height: size, margin: 0 };
  memory.clear();
  try {
    for (let step = 0; step < 40; step++) {
      const x = (step * 7 % 60) * 360 / (512 * 2 ** view.zoom);
      const style: StyleSpecification = {
        version: 8,
        sources: { point: { type: 'geojson', data: {
          type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [x, 0] },
        } } },
        layers: [
          { id: 'bg', type: 'background', paint: { 'background-color': '#ea7437', 'background-opacity': opacity } },
          { id: 'marker', type: 'circle', source: 'point', paint: {
            'circle-color': '#70eece', 'circle-opacity': 0.65, 'circle-radius': 8,
          } },
        ],
      };
      const pixels: Buffer[] = [];
      for (const i of step % 2 ? [0, 1] : [1, 0]) {
        const session = sessions[i];
        assert.equal((await session.submit({ style, view })).status, 'applied');
        const start = performance.now();
        const frame = await session.render();
        const ms = performance.now() - start;
        if (step >= 8) elapsed[i].push(ms);
        assert(frame && !frame.image.isLoading && session.present(frame, () => {}));
        const { data } = frame.image;
        assert.equal(data.byteLength, size * size * 4);
        pixels[i] = Buffer.from(data.buffer, data.byteOffset, data.byteLength);
      }
      assert(pixels[0].equals(pixels[1]), `RGBA mismatch at ${size}, opacity ${opacity}, step ${step}`);
    }
    const medianMs = elapsed.map(times => {
      times.sort((a, b) => a - b);
      return Number(((times[15] + times[16]) / 2).toFixed(3));
    });
    const linearMiB = modules.map(module => memory.get(module)!.buffer.byteLength / 1048576);
    console.log(JSON.stringify({ size, opacity, medianMs, linearMiB }));
  } finally {
    for (const session of sessions) session.dispose();
  }
}

try {
  for (const size of [512, 1024, 2048]) for (const opacity of [0.5, 0, 1]) await compare(size, opacity);
} finally {
  spy.mock.restore();
}
