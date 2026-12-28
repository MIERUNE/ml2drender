// Compare two local Wasm builds against the same camera and animation clock.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { setImmediate } from 'node:timers/promises';
import { center } from '../../examples/browser/replay/trajectory.ts';
import { getFrameUpdate, MapRenderer, type StyleSpecification, type View } from '../../packages/ml2drender/src/index.ts';

const assets = 'fixtures/render/assets/';
const [before, after, matrix] = process.argv.slice(2);
const direct = before === '--direct';
assert(!matrix || (direct && matrix === '--matrix'));
assert(before && after, 'Pass a baseline .wasm or --direct, followed by the candidate .wasm');
const builds = await Promise.all([direct ? after : before, after].map(file => WebAssembly.compile(readFileSync(file))));
if (direct) assert(WebAssembly.Module.exports(builds[1]).some(e => e.name === 'renderer_set_pixel_pan'));
let time = 0;
performance.now = () => time;

function points(origin = center): StyleSpecification {
  const features = Array.from({ length: 10_000 }, (_, i) => ({
    type: 'Feature' as const, properties: {}, geometry: { type: 'Point' as const, coordinates: [
      origin[0] + (i % 100 - 50) * .00015, origin[1] + (Math.floor(i / 100) - 50) * .00009,
    ] },
  }));
  return {
    version: 8, glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
    sources: {
      dots: { type: 'geojson', data: { type: 'FeatureCollection', features } },
      names: { type: 'geojson', data: { type: 'FeatureCollection', features: features.filter((_, i) => i % 251 === 0) } },
    },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': '#225' } },
      { id: 'dots', type: 'circle', source: 'dots', paint: { 'circle-radius': 2, 'circle-color': 'orange' } },
      { id: 'names', type: 'symbol', source: 'names',
        layout: { 'text-field': 'Berlin', 'text-font': ['Noto Sans Regular'] }, paint: { 'text-color': 'white' } },
    ],
  };
}

function bright(solid: boolean): StyleSpecification {
  const style = JSON.parse(readFileSync(assets + 'styles/bright-v9.json', 'utf8'));
  style.sources.maplibre = { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 };
  if (solid) {
    const layers = style.layers;
    style.layers = layers.filter((layer: { type?: string; ref?: string; paint?: Record<string, unknown> }) => {
      const type = layer.type ?? layers.find((l: { id: string }) => l.id === layer.ref)?.type;
      if (type === 'line' || layer.paint?.['fill-pattern']) return false;
      if (type === 'fill') (layer.paint ??= {})['fill-antialias'] = false;
      return true;
    });
  }
  return style;
}

function move(origin: View['center'], scale: number, dx: number, dy: number): View['center'] {
  return [origin[0] + dx * 360 / scale,
    Math.atan(Math.sinh(Math.asinh(Math.tan(origin[1] * Math.PI / 180)) - dy * 2 * Math.PI / scale)) * 180 / Math.PI];
}

async function compare(name: string, style: StyleSpecification, pixelRatio: number, fade: number, zoom = 15.25) {
  const scale = 512 * 2 ** zoom * pixelRatio;
  // A transparent layer after symbols excludes the reference from pan reuse
  // while keeping the same placement and fade history on the exact pixel grid.
  const full = structuredClone(style);
  full.layers.push({ id: 'end', type: 'background', paint: { 'background-opacity': 0 } });
  const runs = await Promise.all(builds.map(async (wasm, i) => ({
    ms: [] as number[],
    r: await MapRenderer.init(direct && !i ? full : style, {
      wasm, cache: { ttlMs: Infinity }, symbolFadeDuration: fade, onInvalidate() {}, onError(e) { throw e; },
      async loadResource(url) {
        assert(url.startsWith('local://'));
        const path = assets + decodeURIComponent(url.slice(8));
        if (existsSync(path)) return readFileSync(path);
        if (path.includes('/glyphs/')) return readFileSync(assets + 'glyphs/Noto Sans Regular/' + path.split('/').pop());
        return readFileSync(path.replace('@2x', ''));
      },
    }),
  })));
  let frames = 0;
  async function draw(dx: number, dy: number, measure = false) {
    const view: View = {
      width: Math.round(1660 / pixelRatio), height: Math.round(1440 / pixelRatio), zoom, pixelRatio,
      center: move(center, scale, dx, dy),
    };
    time += 1000 / 60;
    const pixels = [];
    for (const { r, ms } of ++frames % 2 ? runs : runs.toReversed()) {
      const start = process.hrtime.bigint();
      const { data } = direct && Number.isInteger(dx) && Number.isInteger(dy)
        ? await r.renderPixelPan(view, { origin: center, dx, dy }) : await r.renderView(view);
      if (measure) ms.push(Number(process.hrtime.bigint() - start) / 1e6);
      pixels.push(Buffer.from(data.buffer, data.byteOffset, data.byteLength));
    }
    assert(pixels[0].equals(pixels[1]), name + ' RGBA at frame ' + frames);
    assert.equal(runs[0].r.isLoading, runs[1].r.isLoading);
    assert.equal(runs[0].r.isFading, runs[1].r.isFading);
  }
  for (let i = 0; i < 16; i++) {
    await draw(i % 2 * 8, 0);
    await setImmediate();
  }
  assert(!runs[0].r.isLoading);
  time += 300;
  for (let round = 0; round < 3; round++) {
    await draw(0, 0);
    for (let i = 1; i <= 12; i++) await draw(i * 8, 0, true);
  }
  for (let i = 1; i <= 24; i++) await draw(96 - i * 6, i * 3);
  await draw(-48.25, 71.8);
  console.log(name, { zoom, pixelRatio, fade, frames }, runs.map(({ ms, r }) => {
    ms.sort((a, b) => a - b);
    const { memory } = (r as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm;
    const wasmMiB = memory.buffer.byteLength / 2 ** 20;
    r.dispose();
    return { p50: ms[17].toFixed(2), p95: ms[34].toFixed(2), wasmMiB };
  }));
}

await compare('dots', points(), 2, 180);
await compare('solid', bright(true), 1, 180);
await compare('solid', bright(true), 2, 180);
await compare('solid', bright(true), 1, 0);
await compare('original', bright(false), 1, 180);

// Count actual scrolls separately. The frame update metadata is only emitted
// for an unlabelled frame whose overlap can also be reused by the presenter.
async function diagonal(pixelRatio: number) {
  const origin: View['center'] = [13.405, 52.52];
  const style = points(origin);
  style.layers.pop();
  const zoom = 15.25, scale = 512 * 2 ** zoom * pixelRatio;
  const create = () => MapRenderer.init(style, {
    wasm: builds[1], cache: { ttlMs: Infinity }, onInvalidate() {}, symbolFadeDuration: 180,
  });
  const active = await create(), reference = await create();
  let reused = 0;
  try {
    for (let i = 0; i <= 64; i++) {
      const t = Math.min(i / 63, 1);
      const x = 145.32 * pixelRatio * t, y = 56.27 * pixelRatio * t;
      const view = { width: 496, height: 384, center: move(origin, scale, x, y), zoom, pixelRatio };
      const draw = (r: MapRenderer) => i === 64 ? r.renderView(view)
        : r.renderPixelPan(view, { origin, dx: Math.round(x), dy: Math.round(y) });
      const frame = await draw(active);
      if (getFrameUpdate(frame)?.previous !== undefined) reused++;
      // A viewport change forces a full draw at the next size.
      await reference.renderView({ ...view, width: 494 });
      const full = await draw(reference);
      assert.equal(getFrameUpdate(full)?.previous, undefined);
      assert(Buffer.from(frame.data).equals(Buffer.from(full.data)), 'diagonal RGBA at frame ' + i);
    }
    assert.equal(reused, 62);
    console.log('diagonal', { pixelRatio, frames: 65, reused });
  } finally {
    active.dispose();
    reference.dispose();
  }
}

if (direct) {
  for (const ratio of [1, 1.25, 1.5, 2]) await diagonal(ratio);
  // At integer zooms some building edges go exactly through a pixel boundary.
  if (matrix) {
    for (const zoom of [15, 15.25, 15.5, 16, 16.75, 17, 17.33]) {
      for (const ratio of [1, 1.25, 1.5, 2]) {
        if (zoom !== 15.25 || ratio !== 1) await compare('original', bright(false), ratio, 180, zoom);
      }
    }
  }
}
