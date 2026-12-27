// Moves one point at a fixed camera. It shares a collection with the other points, or has its own
// source, declared as a collection or as a bare feature. Compares pixels and queries with a fresh
// session on every eighth move.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, type StyleSpecification } from '../../packages/ml2drender/src/index.ts';

const wasm = await WebAssembly.compile(readFileSync('target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm'));
const count = Number(process.argv[2] ?? 10000);
const size = 512, zoom = 14, warmups = 8, samples = 40;
const center: [number, number] = [0, 51.5];
const world = size * 2 ** zoom;
const mercatorY = (lat: number) => (1 - Math.asinh(Math.tan(lat * Math.PI / 180)) / Math.PI) / 2;

/** The coordinates of a CSS pixel in the view. */
function at(x: number, y: number): [number, number] {
  const v = mercatorY(center[1]) + (y - size / 2) / world;
  return [center[0] + (x - size / 2) / world * 360, Math.atan(Math.sinh(Math.PI * (1 - 2 * v))) * 180 / Math.PI];
}
function point(id: number, x: number, y: number) {
  return { type: 'Feature' as const, id, properties: {}, geometry: { type: 'Point' as const, coordinates: at(x, y) } };
}
let seed = 3643;
function random() {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return seed / 2 ** 32;
}
const median = (ms: number[]) => Number(ms.toSorted((a, b) => a - b)[Math.ceil(ms.length / 2) - 1].toFixed(3));

// `spread` is the side of the square holding the points, in view widths.
for (const spread of [1, 20]) for (const queryable of [false, true]) for (const kind of ['shared', 'own', 'bare'] as const) {
  const separate = kind !== 'shared';
  const coordinate = () => size / 2 + (random() - .5) * size * spread;
  const rest = Array.from({ length: count - 1 }, (_, i) => point(i + 2, coordinate(), coordinate()));
  const base = { type: 'FeatureCollection' as const, features: rest };
  const circle = { 'circle-color': '#1075ce', 'circle-radius': 4 };
  function style(step: number): StyleSpecification {
    const moving = point(1, 200 + step * 7 % 90, 240 + step * 11 % 50);
    return {
      version: 8,
      sources: separate
        ? { points: { type: 'geojson', data: base }, moving: { type: 'geojson', data: kind === 'bare' ? moving : { ...base, features: [moving] } } }
        : { points: { type: 'geojson', data: { ...base, features: [moving, ...rest] } } },
      layers: [
        { id: 'paper', type: 'background', paint: { 'background-color': '#fffcf0' } },
        { id: 'points', type: 'circle', source: 'points', paint: circle },
        ...(separate ? [{ id: 'moving', type: 'circle' as const, source: 'moving', paint: circle }] : []),
      ],
    };
  }
  const open = () => createMapSession({ wasm, queryable, immutable: true, cache: { ttlMs: Infinity } });
  async function draw(session: ReturnType<typeof open>, step: number, times?: number[][]) {
    const next = style(step);
    const start = performance.now();
    const result = await session.submit({ style: next, view: { center, zoom, width: size, height: size, margin: 0 } });
    assert.equal(result.status, 'applied');
    const submitted = performance.now();
    const frame = await session.render();
    const rendered = performance.now();
    assert(frame && !frame.image.isLoading && session.present(frame, () => {}));
    times?.[0].push(submitted - start);
    times?.[1].push(rendered - submitted);
    const box: [[number, number], [number, number]] = [[190, 230], [300, 300]];
    const hits = queryable
      ? session.presented.getSnapshot()!.queryRenderedFeatures(box).features.map((f) => [f.layer.id, f.id])
      : [];
    return { pixels: frame.image.data.slice(), hits };
  }
  const session = open();
  const times: number[][] = [[], []];
  for (let step = 0; step < warmups + samples; step++) {
    const got = await draw(session, step, step < warmups ? undefined : times);
    if (step % 8 !== 7) continue;
    const fresh = open();
    const want = await draw(fresh, step);
    fresh.dispose();
    assert(Buffer.from(got.pixels).equals(Buffer.from(want.pixels)));
    assert.deepEqual(got.hits, want.hits);
  }
  session.dispose();
  console.log(JSON.stringify({ count, spread, queryable, source: kind, submit: median(times[0]), render: median(times[1]) }));
}
