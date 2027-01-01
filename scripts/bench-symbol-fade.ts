import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {ContinuousRenderer} from '../packages/ml2drender/internal/continuous.ts';
import {type StyleSpecification} from '../packages/ml2drender/src/index.ts';
import {shift, tokyoNames, tokyoView} from './bench-labels.ts';

// Reuse the Japanese benchmark grid with normal collision detection. Change
// the name at every anchor without panning or fetching glyphs while timing.
const wasm = await WebAssembly.compile(readFileSync(new URL('../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const loadResource = async (url: string) => {
  assert.match(url, /^local:\/\/glyphs\/NotoCJK\/\d+-\d+\.pbf$/);
  return readFileSync(new URL('../fixtures/render/assets/' + url.slice(8), import.meta.url));
};
let time = 0;
performance.now = () => time;
const cpu = () => {
  const {user, system} = process.threadCpuUsage();
  return (user + system) / 1000;
};

for (const rows of [4, 32]) {
  const view = {...tokyoView, height: rows * 24};
  const style: StyleSpecification = {
    version: 8, glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
    sources: {p: {type: 'geojson', data: {type: 'FeatureCollection',
      features: Array.from({length: rows * 16}, (_, i) => ({
        type: 'Feature' as const,
        properties: {a: tokyoNames[i % tokyoNames.length], b: tokyoNames[(i + 1) % tokyoNames.length]},
        geometry: {type: 'Point' as const, coordinates: shift(view.center, view.zoom,
          (i % 16 - 7.5) * 64, (Math.floor(i / 16) - (rows - 1) / 2) * 24)},
      })),
    }}},
    layers: [{id: 'places', type: 'symbol', source: 'p', layout: {
      'text-field': ['step', ['zoom'], ['get', 'a'], 14, ['get', 'b']], 'text-font': ['NotoCJK'], 'text-size': 12,
    }, paint: {'text-halo-width': 1, 'text-halo-color': 'white'}}],
  };
  const r = await ContinuousRenderer.init(style, {wasm, loadResource, symbolFadeDuration: 200});
  const samples = new Map<number, number[]>();
  for (let round = 0; round < 24; round++) {
    time += 250;
    const lower = {...view, zoom: 13.9999};
    await r.renderView(lower);
    time += 250;
    await r.renderView(lower);
    const start = (await r.renderView(view)).data;
    assert.ok(r.isFading && start.some(Boolean));
    const began = time;
    for (const elapsed of [16, 50, 100, 150, 184, 200, 250]) {
      time = began + elapsed;
      const before = cpu();
      const {data} = await r.renderView(view);
      const ms = cpu() - before;
      assert.equal(r.isFading, elapsed < 200);
      if (elapsed === 100) assert.notDeepEqual(data, start);
      if (round < 3 || elapsed === 200) continue;
      if (!samples.has(elapsed)) samples.set(elapsed, []);
      samples.get(elapsed)!.push(ms);
    }
  }
  for (const [at, times] of samples) {
    times.sort((a, b) => a - b);
    console.log(rows * 16, 'labels', at === 250 ? 'settled' : at + 'ms', times[times.length >> 1].toFixed(3), 'ms CPU');
  }
}
