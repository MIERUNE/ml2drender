// Draws the same wind field with the layer in TypeScript and in a Wasm module of its own, and times it.
// node examples/custom-layer/compare.ts <renderer with custom-layers.wasm> <wind-barbs.wasm> [picture.png]
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { build as inTypeScript } from './wind-barbs.ts';

const [rendererPath, layerPath, picture] = process.argv.slice(2);
type Exports = Record<string, (...args: number[]) => number> & { memory: WebAssembly.Memory };
const memory = new WebAssembly.Memory({ initial: 64, maximum: 2048 });
const w = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(rendererPath)), {
  env: { memory }, ml2drender: { word_starts: () => 0 },
}).exports as unknown as Exports;
const layer = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(layerPath))).exports as unknown as Exports;

function inWasm(input: Uint8Array): Uint8Array {
  const at = layer.layer_alloc(input.length);
  new Uint8Array(layer.memory.buffer, at, input.length).set(input);
  const out = layer.layer_build(at, input.length);
  const length = new DataView(layer.memory.buffer).getUint32(out, true);
  const bytes = new Uint8Array(layer.memory.buffer, out + 4, length).slice();
  layer.layer_free(out, length + 4);
  return bytes;
}

function put(bytes: Uint8Array): [number, number] {
  const at = w.alloc(bytes.length);
  new Uint8Array(w.memory.buffer, at, bytes.length).set(bytes);
  return [at, bytes.length];
}
const output = () => new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len()).slice();
const text = (s: string) => put(new TextEncoder().encode(s));

const type = 'com.example:wind-barbs';
function style(side: number, kind: 'barbs' | 'circles' | 'none' = 'barbs') {
  const features = Array.from({ length: side * side }, (_, i) => {
    const [x, y] = [(i % side) / side, Math.floor(i / side) / side];
    return {
      type: 'Feature', properties: { from: (x * 400 + y * 200) % 360, knots: 2 + x * 70 + y * 45 },
      geometry: { type: 'Point', coordinates: [128 + x * 20, 28 + y * 18] },
    };
  });
  return JSON.stringify({
    version: 8, sources: { wind: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
    'ml2drender:custom-layers': { [type]: { paint: [
      { name: 'com.example:from', type: 'number', default: 0 },
      { name: 'com.example:knots', type: 'number', default: 0 },
      { name: 'com.example:width', type: 'number', default: 1.5 },
      { name: 'com.example:color', type: 'color', default: '#000' },
    ] } },
    layers: [
      { id: 'sea', type: 'background', paint: { 'background-color': '#dfeaf2' } },
      ...kind === 'circles' ? [{ id: 'dots', type: 'circle', source: 'wind' }] : [],
      ...kind === 'barbs' ? [{ id: 'barbs', type, source: 'wind', paint: {
        'com.example:from': ['get', 'from'], 'com.example:knots': ['get', 'knots'],
        'com.example:color': ['interpolate', ['linear'], ['get', 'knots'], 0, '#2b6cb0', 50, '#6b46c1', 110, '#c53030'],
      } }] : [],
    ],
  });
}

const view = [138, 37, 5, 20, 1024, 1024, 1, 0, 0];
type Stage = 'needs' | 'transfer' | 'build' | 'render';
function draw(source: string, build: (input: Uint8Array) => Uint8Array) {
  const [at, length] = text(source);
  const r = w.renderer_new(at, length, ...view);
  w.dealloc(at, length);
  assert.ok(r, new TextDecoder().decode(output()));
  const time = { needs: 0, build: 0, transfer: 0, render: 0, again: 0, tiles: 0, bytes: 0 };
  const clock = <T>(key: Stage, run: () => T) => {
    const start = performance.now();
    const result = run();
    time[key] += performance.now() - start;
    return result;
  };
  for (;;) {
    const urls = clock('needs', () => w.renderer_needs(r) ? new TextDecoder().decode(output()).split('\n') : []);
    if (!urls.length) break;
    for (const url of urls) {
      const name = text(url);
      const input = clock('transfer', () => (assert.ok(w.renderer_custom_layer_input(r, ...name)), output()));
      const shapes = clock('build', () => build(input));
      clock('transfer', () => {
        const data = put(shapes);
        w.renderer_provide(r, ...name, ...data, 1);
        w.dealloc(...data);
      });
      w.dealloc(...name);
      time.tiles++;
      time.bytes += input.length + shapes.length;
    }
  }
  clock('render', () => assert.ok(w.renderer_render(r, 0), new TextDecoder().decode(output())));
  const pixels = output();
  w.renderer_free(r);
  return { pixels, time };
}

const middle = (times: number[]) => times.sort((a, b) => a - b)[times.length >> 1];
for (const side of [30, 100]) {
  // What the same draw costs without the layer, and with circles at the same points.
  for (const kind of ['none', 'circles'] as const) {
    const plain = style(side, kind);
    const times = Array.from({ length: 15 }, () => draw(plain, inTypeScript).time.render);
    console.log(`${side * side} points, ${kind}: render ${middle(times).toFixed(2)} ms`);
  }
  const source = style(side);
  const pictures: Uint8Array[] = [];
  for (const [name, build] of Object.entries({ TypeScript: inTypeScript, Wasm: inWasm })) {
    const runs = Array.from({ length: 15 }, () => draw(source, build));
    pictures.push(runs[0].pixels);
    const median = (key: keyof (typeof runs)[0]['time']) => middle(runs.map(r => r.time[key]));
    const stages: Stage[] = ['needs', 'transfer', 'build', 'render'];
    console.log(`${side * side} points, ${name}: ${median('tiles')} tiles, ${(median('bytes') / 1024).toFixed(0)} KiB; ms:`,
      stages.map(k => `${k} ${median(k).toFixed(2)}`).join(', '));
  }
  assert.ok(Buffer.from(pictures[0]).equals(pictures[1]), 'both languages must draw the same picture');
  if (side === 30 && picture) {
    const data = put(pictures[0]);
    assert.ok(w.encode_png(...data, 1024, 1024));
    writeFileSync(picture, output());
    w.dealloc(...data);
  }
}
console.log('identical pictures');
