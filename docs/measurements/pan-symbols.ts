// Compare two local Wasm builds against the same camera and animation clock.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { setImmediate } from 'node:timers/promises';
import { center } from '../../examples/browser/replay/trajectory.ts';
import { ContinuousRenderer } from '../../packages/ml2drender/internal/continuous.ts';
import { getFrameUpdate, type StyleSpecification, type View } from '../../packages/ml2drender/src/index.ts';

const assets = 'fixtures/render/assets/';
const [before, after, mode] = process.argv.slice(2);
const forceFull = before === '--direct';
const crossings = mode === '--crossings';
const corners = mode === '--corners';
const direct = forceFull || crossings;
assert(!mode || crossings || (forceFull && (mode === '--matrix' || corners)));
assert(before && after, 'Pass a baseline .wasm or --direct, followed by the candidate .wasm');
const builds = await Promise.all([forceFull ? after : before, after].map(file => WebAssembly.compile(readFileSync(file))));
if (direct) {
  for (const build of builds) assert(WebAssembly.Module.exports(build).some(e => e.name === 'renderer_set_pixel_pan'));
}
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
    r: await ContinuousRenderer.init(forceFull && !i ? full : style, {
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
  // The smaller view can put any corner on the Berlin tile intersection
  // without requesting data outside the four local z14 fixtures.
  const width = Math.round((corners ? 970 : 1660) / pixelRatio);
  const height = Math.round((corners ? 883 : 1440) / pixelRatio);
  let frames = 0;
  async function draw(dx: number, dy: number, measure = false) {
    const view: View = {
      width, height, zoom, pixelRatio,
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
  if (corners) {
    const halfX = Math.round(width * pixelRatio / 2);
    const halfY = Math.round(height * pixelRatio / 2);
    // Cross each edge separately and together, in both directions.
    const steps = [[-5,-5], [-3,-4], [-1,-3], [1,1], [3,-1], [5,2], [4,4], [2,1], [0,-1], [-2,0], [-4,3], [-6,-4]];
    for (const sx of [1, -1]) for (const sy of [1, -1]) {
      for (const [x, y] of steps) {
        await draw(sx * (halfX + x), sy * (halfY + y));
        await setImmediate();
      }
    }
    await draw(-48.25, 71.8);
    for (const { r } of runs) r.dispose();
    console.log(name, { zoom, pixelRatio, frames });
    return;
  }
  for (let round = 0; round < (crossings ? 12 : 3); round++) {
    await draw(0, 0);
    for (let i = 1; i <= 12; i++) await draw(i * 8, 0, true);
  }
  for (let i = 1; i <= 24; i++) await draw(96 - i * 6, i * 3);
  await draw(-48.25, 71.8);
  console.log(name, { zoom, pixelRatio, fade, frames }, runs.map(({ ms, r }) => {
    // The origin lies on a tile corner. Detect cover changes on either
    // side of the viewport, including the epsilon in Renderer::viewport_box.
    let crossing;
    if (crossings) {
      const tile = scale / (2 ** Math.floor(zoom));
      const half = width * pixelRatio / 2 - tile * 1e-6;
      const changes = ms.filter((_, i) => {
        const x = (i % 12 + 1) * 8;
        return Math.floor((x - half) / tile) !== Math.floor((x - 8 - half) / tile)
          || Math.ceil((x + half) / tile) !== Math.ceil((x - 8 + half) / tile);
      });
      assert.equal(changes.length, 12);
      const first = changes[0].toFixed(2);
      changes.sort((a, b) => a - b);
      crossing = { first, median: ((changes[5] + changes[6]) / 2).toFixed(2) };
    }
    ms.sort((a, b) => a - b);
    const { memory } = (r as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm;
    const wasmMiB = memory.buffer.byteLength / 2 ** 20;
    r.dispose();
    const percentile = (p: number) => ms[Math.ceil(ms.length * p) - 1].toFixed(2);
    return { p50: percentile(0.50), p95: percentile(0.95), wasmMiB, ...(crossing && { crossing }) };
  }));
}

if (corners) {
  for (const zoom of [15, 15.25, 16, 17.33]) {
    for (const ratio of [1, 1.25, 1.5, 2]) await compare('corners', bright(false), ratio, 180, zoom);
  }
} else if (crossings) {
  for (const ratio of [1.25, 1.5]) await compare('original', bright(false), ratio, 180);
} else {
  await compare('dots', points(), 2, 180);
  await compare('solid', bright(true), 1, 180);
  await compare('solid', bright(true), 2, 180);
  await compare('solid', bright(true), 1, 0);
  await compare('original', bright(false), 1, 180);
}

// Count actual scrolls separately. The frame update metadata is only emitted
// for an unlabelled frame whose overlap can also be reused by the presenter.
async function diagonal(pixelRatio: number) {
  const origin: View['center'] = [13.405, 52.52];
  const style = points(origin);
  style.layers.pop();
  const zoom = 15.25, scale = 512 * 2 ** zoom * pixelRatio;
  const create = () => ContinuousRenderer.init(style, {
    wasm: builds[1], cache: { ttlMs: Infinity }, onInvalidate() {}, symbolFadeDuration: 180,
  });
  const active = await create(), reference = await create();
  let reused = 0;
  try {
    for (let i = 0; i <= 64; i++) {
      const t = Math.min(i / 63, 1);
      const x = 145.32 * pixelRatio * t, y = 56.27 * pixelRatio * t;
      const view = { width: 496, height: 384, center: move(origin, scale, x, y), zoom, pixelRatio };
      const draw = (r: ContinuousRenderer) => i === 64 ? r.renderView(view)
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

if (forceFull && !crossings && !corners) {
  for (const ratio of [1, 1.25, 1.5, 2]) await diagonal(ratio);
  // At integer zooms some building edges go exactly through a pixel boundary.
  if (mode === '--matrix') {
    for (const zoom of [15, 15.25, 15.5, 16, 16.75, 17, 17.33]) {
      for (const ratio of [1, 1.25, 1.5, 2]) {
        if (zoom !== 15.25 || ratio !== 1) await compare('original', bright(false), ratio, 180, zoom);
      }
    }
  }
}
