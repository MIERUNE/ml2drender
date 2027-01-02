// How a picture's requests wait for each other, on a clock that only moves when every draw is waiting. The numbers
// are the same on every machine, so a request that starts waiting for another, or a second download, shows up here.
// Drawing takes no time on this clock: it says nothing about CPU time, nor about real speed.
//
// After an intended change, rewrite waterfall.json and explain the difference in the pull request:
//   UPDATE_SNAPSHOTS=1 node packages/ml2drender/tests/waterfall.ts
import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import test from 'node:test';
import { setImmediate as nextTurn } from 'node:timers/promises';
import { MapRenderer, type RenderedImage, type StyleSpecification } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const snapshots = new URL('waterfall.json', import.meta.url);

const varint = (n: number): number[] => n < 128 ? [n] : [n % 128 + 128, ...varint(Math.floor(n / 128))];
const field = (tag: number, value: number[] | string) => {
  const bytes = typeof value === 'string' ? [...new TextEncoder().encode(value)] : value;
  return [tag * 8 + 2, ...varint(bytes.length), ...bytes];
};
const number = (tag: number, value: number) => [tag * 8, ...varint(value)];
const json = (value: unknown) => new TextEncoder().encode(JSON.stringify(value));

// Every tile of zoom 2 has a label in Latin and in a glyph range of its own.
const names = Array.from({ length: 16 }, (_, i) => 'A' + String.fromCodePoint(0x4e00 + i * 256));
/** A tile with a named point in the middle. */
function vectorTile(name: string) {
  const feature = [...field(2, [0, 0]), ...number(3, 1), ...field(4, [9, ...varint(4096), ...varint(4096)])];
  return new Uint8Array(field(3, [
    ...field(1, 'places'), ...field(2, feature), ...field(3, 'name'), ...field(4, field(1, name)),
    ...number(5, 4096), ...number(15, 2),
  ]));
}
function glyphs(start: number) {
  const points = [...new Set(names.join(''))].map(c => c.codePointAt(0)!).filter(c => c >= start && c < start + 256);
  return new Uint8Array(field(1, points.flatMap(point => field(3, [
    ...number(1, point), ...field(2, Array(100).fill(255)),
    ...number(3, 4), ...number(4, 4), ...number(5, 6), ...number(6, 20), ...number(7, 10),
  ]))));
}
const pixel = new Uint8Array(Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==', 'base64'));

const label = (source: string, font: string) => ({
  id: source, type: 'symbol' as const, source, 'source-layer': 'places',
  layout: { 'text-field': ['get', 'name'] as ['get', string], 'text-font': [font], 'icon-image': 'dot', 'text-optional': true },
});
// A source whose tiles are known only after its TileJSON, one that starts at once, a raster, a sprite and two fonts.
const style: StyleSpecification = {
  version: 8, glyphs: 'test://glyphs/{fontstack}/{range}', sprite: 'test://sprite/dot',
  sources: {
    described: { type: 'vector', url: 'test://tiles.json' },
    direct: { type: 'vector', tiles: ['test://direct/{z}/{x}/{y}'], maxzoom: 2 },
    raster: { type: 'raster', tiles: ['test://raster/{z}/{x}/{y}'], tileSize: 512, maxzoom: 2 },
  },
  layers: [{ id: 'raster', type: 'raster', source: 'raster' }, label('described', 'Regular'), label('direct', 'Italic')],
};
function resource(url: string) {
  const parts = url.slice('test://'.length).split('/');
  if (parts[0] === 'tiles.json') return json({ tiles: ['test://described/{z}/{x}/{y}'], maxzoom: 2 });
  if (parts[0] === 'described' || parts[0] === 'direct') {
    assert.equal(parts[1], '2');
    return vectorTile(names[Number(parts[2]) + 4 * Number(parts[3])]);
  }
  if (parts[0] === 'raster' || url.endsWith('.png')) return pixel;
  if (parts[0] === 'sprite') return json({ dot: { x: 0, y: 0, width: 1, height: 1, pixelRatio: 1 } });
  assert.equal(parts[0], 'glyphs', url);
  return glyphs(parseInt(parts[2]));
}

/** One slow resource of each kind, so that whatever waits for it without need is late. */
function latency(url: string) {
  const kinds: [string, number][] = [
    ['sprite', 310], ['raster/2/1', 230], ['tiles.json', 70], ['described/2/2', 190], ['described', 90], ['direct/2/1', 130],
    ['direct', 50], ['raster', 110], ['glyphs/Regular', 60], ['glyphs/Italic', 80],
  ];
  return kinds.find(([prefix]) => url.startsWith('test://' + prefix))![1];
}

const R = 6378137;
const crs = {
  projjson: {
    type: 'ProjectedCRS',
    base_crs: { datum: { ellipsoid: { semi_major_axis: R, inverse_flattening: 298.257223563 } } },
    conversion: { method: { name: 'Popular Visualisation Pseudo Mercator' }, parameters: [] },
  },
  // Half a tile away from the Web Mercator grid: each tile needs four of the sources' tiles.
  tileMatrixSet: { origin: [-Math.PI * R * 0.75, Math.PI * R * 0.75] as [number, number], extentAtZoom0: 2 * Math.PI * R },
};
const places = [[1, 1], [2, 1], [1, 2], [2, 2]];
const draws: Record<string, (renderer: MapRenderer) => (() => Promise<RenderedImage>)[]> = {
  renderTile: r => places.map(([x, y]) => () => r.renderTile({ z: 2, x, y, tileSize: 512 })),
  renderView: r => places.map(([x, y]) => () => r.renderView({
    center: [(x - 1.5) * 60, (1.5 - y) * 60], zoom: 2, width: 512, height: 512,
  })),
  projected: r => {
    const projected = r.projected(crs);
    return places.map(([x, y]) => () => projected.renderTile({ z: 2, x: x - 1, y: y - 1, tileSize: 512 }));
  },
};

type Delay = (url: string) => number;
/** Draws the four pictures, `parallel` at a time. `turns` is how long to look for work before the clock moves. */
async function replay(kind: string, ttlMs: number, parallel: number, delay: Delay, turns: number) {
  let now = 0, done = false;
  type Event = { time: number; run: () => void };
  const events: Event[] = [];
  const requests: { time: number; url: string }[] = [];
  const schedule = (ms: number, run: () => void) => {
    const event = { time: now + ms, run };
    events.push(event);
    return event;
  };
  // The package also waits on timers, e.g. to collect tiles that arrive together.
  const { setTimeout, clearTimeout } = globalThis;
  Object.assign(globalThis, {
    setTimeout: (run: () => void, ms = 0) => schedule(ms, run),
    clearTimeout: (event?: Event) => { if (event && events.includes(event)) events.splice(events.indexOf(event), 1); },
  });
  try {
    const renderer = await MapRenderer.init(style, {
      wasm, imageDecoder: 'wasm', cache: { ttlMs },
      loadResource: url => {
        requests.push({ time: now, url });
        return new Promise(resolve => schedule(delay(url), () => resolve(resource(url))));
      },
    });
    const queue = draws[kind](renderer);
    const worker = async () => {
      for (let draw; (draw = queue.shift());) assert.ok((await draw()).data.some(x => x));
    };
    const drawing = Promise.all(Array.from({ length: parallel }, worker)).finally(() => { done = true; });
    drawing.catch(() => {}); // Reported below, once the clock has stopped.
    for (let idle = 0; !done;) {
      for (let i = 0; i < turns && !done; i++) await nextTurn();
      if (done) break;
      if (!events.length) {
        assert.ok(++idle < 10_000, 'a draw waits for something that is not on the clock');
        continue;
      }
      idle = 0;
      now = Math.min(...events.map(event => event.time));
      const due = events.filter(event => event.time === now);
      events.splice(0, events.length, ...events.filter(event => event.time !== now));
      for (const event of due) event.run();
    }
    await drawing;
    renderer.dispose();
  } finally {
    Object.assign(globalThis, { setTimeout, clearTimeout });
  }
  return { ms: now, requests };
}

const update = !!process.env.UPDATE_SNAPSHOTS;
const expected = update ? {} : JSON.parse(readFileSync(snapshots, 'utf8'));
const actual: Record<string, object> = {};
for (const kind of Object.keys(draws)) for (const ttlMs of [0, Infinity]) for (const parallel of [1, 4]) {
  const name = `${kind}, ${ttlMs ? 'kept' : 'ttlMs: 0'}, ${parallel} at a time`;
  test(name, { timeout: 20_000 }, async () => {
    const { ms, requests } = await replay(kind, ttlMs, parallel, latency, 1);
    assert.deepEqual(await replay(kind, ttlMs, parallel, latency, 4), { ms, requests }, 'the replay depends on real time');
    assert.ok(requests.some(r => r.url.startsWith('test://glyphs/')));
    // With equal latencies, the time counts the requests that waited for one another.
    const second = 1000;
    const stages = Math.round((await replay(kind, ttlMs, parallel, () => second, 1)).ms / second);
    actual[name] = { stages, ms, requests: requests.length, repeated: requests.length - new Set(requests.map(r => r.url)).size };
    if (!update) {
      const timeline = requests.map(r => `${String(r.time).padStart(6)} ms  ${r.url}`).join('\n');
      assert.deepEqual(actual[name], expected[name], `${name}: ${JSON.stringify(actual[name])}, expected ${JSON.stringify(expected[name])}\n${timeline}`);
    }
  });
}
test.after(() => {
  if (update) writeFileSync(snapshots, JSON.stringify(actual, null, 2) + '\n');
  else assert.deepEqual(Object.keys(expected), Object.keys(actual));
});
