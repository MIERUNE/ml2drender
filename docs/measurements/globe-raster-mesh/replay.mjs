// Run from a disposable archive of 39e899f after applying probe.patch.
import assert from 'node:assert/strict';
import {readFileSync, writeFileSync} from 'node:fs';
import {MapRenderer} from './packages/ml2drender/src/index.ts';

const [fixtures, series] = process.argv.slice(2);
assert(['time', 'move', 'sweep'].includes(series));
const wasm = await WebAssembly.compile(readFileSync('target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm'));
globalThis.fetch = async (url) => {
  assert.match(String(url), /^local:\/\/tiles\/1-[01]-[01]\.satellite\.png$/);
  return new Response(readFileSync(fixtures + '/assets/' + String(url).slice(8)));
};

for (const id of ['raster-planet', 'raster-pole']) {
  const style = JSON.parse(readFileSync(fixtures + '/tests/projection/globe/' + id + '/style.json', 'utf8'));
  const frame = {width: 512, height: 512, center: style.center, zoom: style.zoom, bearing: 0, pixelRatio: 1};
  const modes = 5;
  const renderers = [], memory = [], initial = [];
  for (let i = 0; i < modes; i++) {
    globalThis.meshMode = i;
    const r = await MapRenderer.init(structuredClone(style), {wasm});
    renderers.push(r);
    memory.push(globalThis.meshMemory);
    const pixels = Buffer.from((await r.renderView(frame)).data);
    initial.push(pixels);
    const path = id + i + '.raw';
    if (series === 'time') writeFileSync(path, pixels);
    else assert(pixels.equals(readFileSync(path)), 'first render changed');
  }

  const sweep = series === 'sweep';
  for (let round = sweep ? 0 : -4; round < (sweep ? 49 : 16); round++) {
    if (series === 'move') frame.center = [style.center[0] + (round + 5) * 0.25, style.center[1]];
    if (sweep) frame.center = [(style.center[0] + round * 7.5 + 180) % 360 - 180, style.center[1]];
    const results = [];
    for (let j = 0; j < modes; j++) {
      const i = sweep ? j : (j + round + modes) % modes;
      const start = process.threadCpuUsage();
      const image = await renderers[i].renderView(frame);
      const {user, system} = process.threadCpuUsage(start);
      results[i] = Buffer.from(image.data);
      if (series === 'time' || (sweep && round === 48)) assert(results[i].equals(initial[i]), 'redraw changed');
      if (!sweep && round >= 0) console.log([id, round, i, user + system].join(','));
    }
    if (series === 'time') continue;
    if (!sweep) assert(!results[0].equals(initial[0]), 'camera did not move');
    let alpha = 0, changed = 0, peak = 0;
    assert(results[1].equals(results[2]), 'vertex optimization changed pixels');
    assert(results[3].equals(results[4]), 'banded streaming changed pixels');
    for (let b = 0; b < results[0].length; b++) {
      if (b % 4 === 3 && results[0][b] !== results[3][b]) alpha++;
      const d = Math.abs(results[3][b] - results[1][b]);
      if (d) changed++;
      peak = Math.max(peak, d);
    }
    if (sweep) console.log([id, frame.center[0], alpha, changed, peak].join(','));
    assert.equal(alpha, 0, 'coverage changed');
  }
  console.error(id, series, 'pages', memory.map(m => m.buffer.byteLength / 65536));
}
