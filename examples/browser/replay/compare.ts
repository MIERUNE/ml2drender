import {Map, setWorkerUrl} from 'maplibre-gl';
import workerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?worker&url';
import 'maplibre-gl/dist/maplibre-gl.css';
import wasmUrl from '@ml2drender/wasm/renderer.wasm?url';
import {trajectory, markers, center} from './trajectory.ts';
import {scene} from './scene.ts';
import {canvasPresenter} from '../src/paint-frame.ts';

setWorkerUrl(workerUrl);
const report = document.querySelector('#report')!;
const actual = document.querySelector<HTMLCanvasElement>('#actual')!.getContext('2d')!;
const presenter = canvasPresenter(actual);
const readback = document.createElement('canvas');
readback.width = readback.height = 384;
const ref = readback.getContext('2d', {willReadFrequently: true})!;

// Split the two red icons along the projected axis joining their centers.
function positions(data: Uint8ClampedArray, axis: number[]) {
  const sums = [[0,0,0], [0,0,0]];
  for (let i = 0; i < data.length; i += 4) {
    if (data[i] < 200 || data[i+2] > 50 || data[i+3] < 200) continue;
    const x = i/4 % 384, y = Math.floor(i/4/384);
    const s = sums[x * axis[0] + y * axis[1] > axis[2] ? 1 : 0];
    s[0] += x; s[1] += y; s[2]++;
  }
  return sums.map(([x,y,n]) => {
    if (n < 45) throw Error(`missing icon (${n} red pixels)`);
    return [x/n, y/n];
  });
}

async function run() {
  const init = await scene(await WebAssembly.compileStreaming(fetch(wasmUrl)));
  const moving = await init({symbolFadeDuration: 180});
  const map = new Map({container: 'map', center, zoom: 15.25, pixelRatio: 1, interactive: false,
    style: {...markers, layers: []}, fadeDuration: 0, canvasContextAttributes: {preserveDrawingBuffer: true}});
  await map.once('load');
  const data = new Uint8Array(400);
  for (let i = 0; i < data.length; i += 4) data[i] = data[i+3] = 255;
  map.addImage('square', {width: 10, height: 10, data});
  for (const layer of markers.layers) map.addLayer(layer);
  const rows = [];
  for (const {phase, view, time} of trajectory(12, 384)) {
    map.jumpTo({center: view.center, zoom: view.zoom, bearing: view.bearing});
    map.triggerRepaint();
    await map.once('idle');
    ref.clearRect(0, 0, 384, 384);
    ref.drawImage(map.getCanvas(), 0, 0);
    const gl = ref.getImageData(0, 0, 384, 384).data;
    const frame = await moving.renderView(view);
    presenter.draw(frame);
    const a = map.project(center), b = map.project([center[0]+.001, center[1]+.0004]);
    const axis = [b.x-a.x, b.y-a.y, (b.x*b.x+b.y*b.y-a.x*a.x-a.y*a.y)/2];
    const expected = positions(gl, axis);
    const errors = positions(frame.data, axis).map(([x,y], i) => Math.hypot(x-expected[i][0], y-expected[i][1]));
    let changed = 0;
    for (let i = 0; i < gl.length; i += 4) {
      if ([0,1,2,3].some(c => Math.abs(gl[i+c]-frame.data[i+c]) > 16)) changed++;
    }
    rows.push({phase, time, offset: Math.max(...errors), changed});
    report.textContent = JSON.stringify(rows.at(-1));
  }
  const max = Math.max(...rows.map(row => row.offset));
  report.textContent = `${max <= 2 ? 'PASS' : 'FAIL'}  ${rows.length} frames, worst offset ${max.toFixed(2)} px\n`
    + rows.map(r => `${r.phase} ${r.time.toFixed(1)} ms   ${r.offset.toFixed(2)} px   ${r.changed} changed pixels`).join('\n');
}
run().catch(error => { report.textContent = 'FAIL ' + error; });
