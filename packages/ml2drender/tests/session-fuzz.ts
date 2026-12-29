// Differential fuzzing: a long-lived session must match a new session given the same declaration.
// Run: FUZZ_SEED=1 FUZZ_STEPS=2000 node tests/session-fuzz.ts (after `pnpm build:wasm`).
import { deepEqual, equal, ok } from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createMapSession } from '../src/index.ts';

const seed = Number(process.env.FUZZ_SEED ?? 1);
const steps = Number(process.env.FUZZ_STEPS ?? 2000);
ok(Number.isSafeInteger(seed) && Number.isSafeInteger(steps) && steps > 0, 'FUZZ_SEED and FUZZ_STEPS must be integers.');

let state = seed | 0;
/** A random integer below `n` (splitmix32). */
function int(n: number): number {
  state = (state + 0x9e3779b9) | 0;
  let x = Math.imul(state ^ (state >>> 16), 0x21f0aaad);
  x = Math.imul(x ^ (x >>> 15), 0x735a2d97);
  return ((x ^ (x >>> 15)) >>> 0) % n;
}
const chance = (n: number) => int(n) === 0;
const pick = <T>(values: readonly T[]): T => values[int(values.length)]!;
const some = <T>(values: readonly T[], n: number): T[] => values.filter(() => !chance(n));

const wasm = await WebAssembly.compile(await readFile(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
// Every reading moves the clock past the TTL now and then, so sources are refreshed in place.
let now = 0;
const open = () => createMapSession({ wasm, loadResource: async () => null, cache: { ttlMs: 10, clock: () => (now += 7) }, progressive: false });

type Json = any;
const baseLayers = ['l1', 'l2', '@l3', 'l4'];
const baseSources = ['a', '@b'];
const fillColors = ['red', '#0f0', 'blue', ['global-state', 'c'], ['case', ['boolean', ['feature-state', 's'], false], 'yellow', 'purple'],
  ['match', ['get', 'k'], 0, 'orange', 'teal'], ['step', ['zoom'], 'pink', 2, 'brown']];
// Invalid values must be rejected by both sessions.
const backgroundColors = ['red', '#0f0', 'blue', ['global-state', 'c'], ['step', ['zoom'], 'pink', 2, 'brown'], 'nope', ['nope']];

function feature(id: number): Json {
  const x = -60 + id * 25;
  const ring = [[x, -40], [x + 30, -40], [x + 30, 40], [x, 40], [x, -40]];
  return { type: 'Feature', id, properties: { k: int(2) }, geometry: { type: 'Polygon', coordinates: [ring] } };
}

function source(): Json {
  return {
    type: 'geojson',
    data: { type: 'FeatureCollection', features: some([0, 1, 2, 3], 4).map(feature) },
    ...(chance(6) && { promoteId: 'k' }),
    ...(chance(6) && { filter: ['==', ['get', 'k'], 1] }),
  };
}

function layer(id: string, sources: string[]): Json {
  if (chance(5)) return { id, type: 'background', paint: { 'background-color': pick(backgroundColors), 'background-opacity': pick([1, 0.5, 0.5, -1]) } };
  return {
    id,
    type: 'fill',
    source: pick(sources),
    paint: { 'fill-color': pick(fillColors), 'fill-opacity': pick([1, 0.5, ['global-state', 'o']]) },
    ...(chance(4) && { filter: pick([['==', ['get', 'k'], 1], ['==', 'k', 0], ['global-state', 'show']]) }),
    ...(chance(5) && { layout: { visibility: pick(['none', 'visible', ['global-state', 'v']]) } }),
    ...(chance(5) && { minzoom: pick([1, 2, 3]) }),
  };
}

function fragment(layerIds: string[], sourceIds: string[]): Json {
  const layers = some(layerIds, 4).map(id => layer(id, sourceIds));
  if (chance(3)) layers.reverse();
  return {
    sources: Object.fromEntries(some(sourceIds, 5).map(id => [id, source()])),
    layers,
    ...(!chance(4) && {
      state: {
        c: { default: pick(['lime', 'navy']) },
        o: { default: pick([1, 0.3]) },
        show: { default: chance(2) },
        v: { default: pick(['none', 'visible']) },
      },
    }),
  };
}

function states(): Json {
  return {
    ...(chance(2) && { globalState: { ...(chance(2) && { c: pick(['white', 'gray']) }), ...(chance(2) && { show: chance(2) }) } }),
    ...(chance(2) && { featureState: some([0, 1, 2], 2).map(id => ({ source: 'a', id, state: { s: chance(2) } })) }),
  };
}

const overlay = (scope: string): Json =>
  ({ scope, style: fragment(['l1', 'x'], ['a']), ...(chance(2) && { beforeId: pick(['l2', '@l3', 'gone']) }), ...states() });
const overlays = () => some(['p', 'q'], 3).map(overlay);

function declaration(): Json {
  return {
    style: { version: 8, transition: { duration: 0, delay: 0 }, ...fragment(baseLayers, baseSources) },
    view: { center: [0, 0], width: 48, height: 32, zoom: pick([1, 2, 3]) },
    ...states(),
    ...(chance(2) && { overlays: overlays() }),
  };
}

function change(previous: Json): Json {
  const next = structuredClone(previous);
  const { style } = next;
  const edits: (() => void)[] = [
    () => Object.assign(next, { globalState: undefined, featureState: undefined }, states()),
    () => { next.overlays = chance(3) ? undefined : overlays(); },
    () => next.overlays?.reverse(),
    () => style.layers.reverse(),
    () => { if (style.layers.length) style.layers[int(style.layers.length)] = layer(pick(baseLayers), baseSources); },
    () => { style.sources[pick(baseSources)] = source(); },
    () => { delete style.sources[pick(baseSources)]; },
    () => { style.state = { ...style.state, c: { default: pick(['lime', 'navy', 'gold']) } }; },
    () => { next.view.zoom = pick([1, 2, 3]); },
  ];
  for (let i = 1 + int(2); i > 0; i--) pick(edits)();
  return next;
}

const accepted = (status: string) => status === 'applied' || status === 'unchanged';
let drawn = 0;
for (let step = 0; step < steps;) {
  const live = open();
  let current: Json;
  let next = declaration();
  for (let i = 0; i < 12 && step < steps; i++, step++) {
    const fresh = open();
    try {
      const [actual, expected] = [await live.submit(next), await fresh.submit(next)];
      equal(accepted(actual.status), accepted(expected.status), `status: ${actual.status}, new session: ${expected.status}`);
      if (accepted(actual.status)) {
        deepEqual((await live.render()).image.data, (await fresh.render()).image.data, 'pixels differ from a new session');
        drawn++;
        current = next;
      }
    } catch (error) {
      console.error(`FUZZ_SEED=${seed}, step ${step}\ncurrent: ${JSON.stringify(current)}\nnext: ${JSON.stringify(next)}`);
      throw error;
    } finally {
      fresh.dispose();
    }
    // A rejected declaration leaves the session as it was, so continue from the last accepted one.
    next = current ? change(current) : declaration();
  }
  live.dispose();
}
// A generator that is always rejected would pass without checking anything.
ok(drawn > steps / 10, `only ${drawn} of ${steps} declarations were drawn`);
console.log(`ok: ${steps} declarations (${drawn} drawn), seed ${seed}`);
