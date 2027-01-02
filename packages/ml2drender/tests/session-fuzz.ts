// Differential fuzzing: a long-lived session, and one behind a message port, must match a new session given the same
// declaration. The long-lived ones also get source versions, bursts of submissions and a display to patch. Drags pass the same start to all of them.
// Run: FUZZ_SEED=1 FUZZ_STEPS=2000 node tests/session-fuzz.ts (after `pnpm build:wasm`).
import { deepEqual, equal, ok } from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { setImmediate } from 'node:timers/promises';
import {
  createMapSession, getFrameUpdate, type MapSession, type RenderedImage, type SubmitOutcome, transformMercatorView,
} from '../src/index.ts';
import { createWorkerSession, serveWorkerSession } from '../src/browser-entry.ts';
import { randomInt } from './fuzz-random.ts';

const seed = Number(process.env.FUZZ_SEED ?? 1);
const steps = Number(process.env.FUZZ_STEPS ?? 2000);
ok(Number.isSafeInteger(seed) && Number.isSafeInteger(steps) && steps > 0, 'FUZZ_SEED and FUZZ_STEPS must be integers.');

const int = randomInt(seed);
const chance = (n: number) => int(n) === 0;
const pick = <T>(values: readonly T[]): T => values[int(values.length)]!;
const some = <T>(values: readonly T[], n: number): T[] => values.filter(() => !chance(n));

const wasm = await WebAssembly.compile(await readFile(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
/** A glyph range with solid 6 x 8 boxes for "A" and "B". */
const glyphs = (() => {
  const field = (number: number, bytes: Iterable<number>) => { const data = [...bytes]; return [number << 3 | 2, data.length % 128 | 128, data.length >> 7, ...data]; };
  const text = (value: string) => new TextEncoder().encode(value);
  const glyph = (id: number) => [8, id, ...field(2, Array(12 * 14).fill(255)), 24, 6, 32, 8, 40, 0, 48, 15, 56, 8];
  return new Uint8Array(field(1, [...field(1, text('f')), ...field(2, text('0-255')), ...field(3, glyph(65)), ...field(3, glyph(66))]));
})();
const loadResource = async (url: string) => url.startsWith('/glyphs/') ? glyphs : null;
// Every reading moves the clock past the TTL now and then, so sources are refreshed in place.
let now = 0;
const open = (options: { queryable: boolean; reusePixelBuffer?: boolean }) => createMapSession({
  wasm, loadResource, cache: { ttlMs: 10, clock: () => (now += 7) }, progressive: false, ...options,
});

/** A session behind a message port, as in a worker. */
function openWorker(queryable: boolean) {
  const { port1, port2 } = new MessageChannel();
  // A reused buffer must stay with the worker, so frames are copied then.
  const reusePixelBuffer = chance(2);
  const stop = serveWorkerSession(port2, () => open({ queryable, reusePixelBuffer }), { transfer: !reusePixelBuffer });
  const session = createWorkerSession(port1, { immutable: chance(2), onError: error => { throw error; } });
  return { session, close() { session.dispose(); stop(); port1.close(); port2.close(); } };
}

type Json = any;
const baseLayers = ['l1', 'l2', '@l3', 'l4'];
const baseSources = ['a', '@b'];
const fillColors = ['red', '#0f0', 'blue', ['global-state', 'c'], ['case', ['boolean', ['feature-state', 's'], false], 'yellow', 'purple'],
  ['match', ['get', 'k'], 0, 'orange', 'teal'], ['step', ['zoom'], 'pink', 2, 'brown']];
// Invalid values must be rejected by both sessions.
const backgroundColors = ['red', '#0f0', 'blue', ['global-state', 'c'], ['step', ['zoom'], 'pink', 2, 'brown'], 'nope', ['nope']];

function feature(id: number): Json {
  // Points stay near the tile corner at the center of the view.
  if (chance(2)) return { type: 'Feature', id, properties: { k: int(2) }, geometry: { type: 'Point', coordinates: [int(25) - 12, int(17) - 8] } };
  const x = -60 + id * 25;
  const ring = [[x, -40], [x + 30, -40], [x + 30, 40], [x, 40], [x, -40]];
  return { type: 'Feature', id, properties: { k: int(2) }, geometry: { type: 'Polygon', coordinates: [ring] } };
}

const recent: Json[] = [];
/** Often repeats earlier data, so that a base and an overlay, or two revisions, can share a version token. */
function source(): Json {
  if (recent.length && chance(3)) return structuredClone(pick(recent));
  const next = {
    type: 'geojson',
    data: { type: 'FeatureCollection', features: some([0, 1, 2, 3], 4).map(feature) },
    ...(chance(6) && { promoteId: 'k' }),
    ...(chance(6) && { filter: ['==', ['get', 'k'], 1] }),
  };
  recent.push(next);
  if (recent.length > 4) recent.shift();
  return next;
}

function layer(id: string, sources: string[]): Json {
  if (chance(5)) return { id, type: 'background', paint: { 'background-color': pick(backgroundColors), 'background-opacity': pick([1, 0.5, 0.5, -1]) } };
  const type = pick(['fill', 'fill', 'circle', 'symbol']);
  const visibility = chance(5) && { visibility: pick(['none', 'visible', ['global-state', 'v']]) };
  return {
    id,
    type,
    source: pick(sources),
    ...(type === 'symbol' ? {
      layout: { 'text-field': pick(['AB', ['case', ['==', ['get', 'k'], 1], 'A', 'BBA']]), 'text-font': ['f'], 'text-size': 12, ...visibility },
      paint: { 'text-color': pick(fillColors.slice(0, 4)) },
    } : {
      paint: {
        [`${type}-color`]: pick(fillColors), [`${type}-opacity`]: pick([1, 0.5, ['global-state', 'o']]),
        ...(type === 'circle' && { 'circle-radius': pick([3, 6.5]) }),
      },
      ...(visibility && { layout: visibility }),
    }),
    ...(chance(4) && { filter: pick([['==', ['get', 'k'], 1], ['==', 'k', 0], ['global-state', 'show']]) }),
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
  const zoom = pick([1, 2, 3]);
  // Start with four tiles in view, or with a side of the view (24 px from its center) near a tile border.
  const lng = pick([0, 1, -1]) * 24.5 * 360 / (512 * 2 ** zoom);
  return {
    style: { version: 8, glyphs: '/glyphs/{fontstack}/{range}', transition: { duration: 0, delay: 0 }, ...fragment(baseLayers, baseSources) },
    view: { center: [lng, 0], width: 48, height: 32, zoom, pixelRatio: pick([1, 1, 1.5, 2]) },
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
  // A drag moves the camera on most frames, often without any other change.
  const drag = chance(2);
  if (drag) next.view = transformMercatorView(next.view, { from: [0, 0], to: [(int(81) - 40) / 8, (int(81) - 40) / 8] });
  for (let i = drag ? int(2) : 1 + int(2); i > 0; i--) pick(edits)();
  return next;
}

const tokens = new Map<string, string | number | symbol>();
let nextToken = 0;
/** Equal tokens promise equal content. A new token for unchanged content, or none at all, is fine too. */
function versions(sources: Json): Json {
  const entries = Object.entries(sources).filter(() => !chance(5)).map(([id, value]) => {
    const key = JSON.stringify([id, value]);
    let token = tokens.get(key);
    if (token === undefined || chance(8)) {
      const n = ++nextToken;
      tokens.set(key, token = pick([n, `${n}`, Symbol(n)]));
    }
    return [id, token];
  });
  return entries.length ? { sourceVersions: Object.fromEntries(entries) } : {};
}
const versioned = (next: Json): Json => ({
  ...next,
  ...versions(next.style.sources),
  ...(next.overlays && { overlays: next.overlays.map((o: Json) => ({ ...o, ...versions(o.style.sources) })) }),
});

/** What a canvas shows if it copies only the reported changes whenever it can. */
class Display {
  pixels = new Uint8ClampedArray();
  width = 0;
  token?: symbol;
  patches = 0;

  draw = (image: RenderedImage): void => {
    const { data, width } = image;
    const update = getFrameUpdate(image);
    if (update?.previous && update.previous === this.token && this.width === width && this.pixels.length === data.length) {
      this.patches++;
      const old = this.pixels;
      if (update.dx || update.dy) {
        shifts++;
        this.pixels = new Uint8ClampedArray(data.length);
        for (let p = 0; p < data.length / 4; p++) {
          const x = p % width - update.dx, y = Math.floor(p / width) - update.dy;
          if (x >= 0 && x < width && y >= 0 && y < image.height) this.pixels.set(old.subarray((y * width + x) * 4, (y * width + x) * 4 + 4), p * 4);
        }
      }
      for (let i = 0; i < update.rects.length; i += 4) {
        const [x0, y0, x1, y1] = update.rects.subarray(i, i + 4);
        for (let y = y0!; y < y1!; y++) this.pixels.set(data.subarray((y * width + x0!) * 4, (y * width + x1!) * 4), (y * width + x0!) * 4);
      }
    } else {
      this.pixels = data.slice();
    }
    this.width = width;
    this.token = update?.token;
  };
}

/** Wait for `gaps[i]` turns of the event loop before submission `i`, so some outcomes arrive in between. */
const sameButView = (a: Json, b: Json) => JSON.stringify({ ...a, view: 0 }) === JSON.stringify({ ...b, view: 0 });
/** Which declarations of a burst can be sent as a view alone. The one before must be valid to be kept. */
async function movesOf(burst: Json[], current: Json): Promise<boolean[]> {
  const moves: boolean[] = [];
  for (const [i, next] of burst.entries()) {
    const previous = i ? burst[i - 1] : current;
    let move = !!previous && sameButView(previous, next) && !chance(3);
    if (move && previous !== current) {
      const probe = open();
      move = accepted((await probe.submit(previous)).status);
      probe.dispose();
    }
    if (move) moved++;
    moves.push(move);
  }
  return moves;
}

async function submitAll(
  session: Pick<MapSession, 'submit' | 'submitView'>, declarations: Json[], gaps: number[], moves: boolean[],
): Promise<SubmitOutcome[]> {
  const outcomes: Promise<SubmitOutcome>[] = [];
  for (const [i, declaration] of declarations.entries()) {
    for (let n = i && gaps[i]!; n > 0; n--) await setImmediate();
    outcomes.push(moves[i] ? session.submitView(declaration.view) : session.submit(declaration));
  }
  return Promise.all(outcomes);
}

const accepted = (status: string) => status === 'applied' || status === 'unchanged';
let drawn = 0, bursts = 0, patches = 0, shifts = 0, moved = 0;
for (let step = 0; step < steps;) {
  const queryable = chance(2);
  const live = open({ queryable });
  const { session: worker, close } = openWorker(queryable);
  const displays = [new Display(), new Display()];
  // Hosts with animations pass a clock.
  let time = chance(2) ? 0 : undefined;
  let panOrigin: Json;
  let current: Json;
  let next = declaration();
  for (let i = 0; i < 12 && step < steps; i++, step++) {
    const fresh = open({ queryable });
    // The last submission of a burst decides, unless it is rejected.
    const burst = [next];
    while (chance(5)) burst.push(change(burst.at(-1)));
    try {
      const sent = burst.map(versioned);
      const gaps = burst.map(() => int(3));
      const moves = await movesOf(burst, current);
      const [lives, workers, expected] = await Promise.all([
        submitAll(live, sent, gaps, moves), submitAll(worker, sent, gaps, moves), fresh.submit(burst.at(-1)),
      ]);
      for (const [name, outcomes] of [['live', lives], ['worker', workers]] as const) {
        const { status } = outcomes.at(-1)!;
        equal(accepted(status), accepted(expected.status), `${name} status: ${status}, new session: ${expected.status}`);
      }
      // How many declarations of a burst are applied depends on timing, and so do later revision numbers.
      const outcome = ({ revision, ...rest }: Json) => rest;
      if (burst.length === 1) deepEqual(workers.map(outcome), lives.map(outcome), 'outcomes differ behind a port');
      else bursts++;
      if (accepted(expected.status)) {
        current = burst.at(-1);
        if (time !== undefined) time += int(3) * 16;
        const hints = { panOrigin, maxPixelRatio: chance(6) ? 0.75 : undefined };
        const frames = await Promise.all([live, worker, fresh].map(s => s.render(time, hints)));
        const image = frames[2]!.image;
        for (const [n, name] of ['live', 'worker'].entries()) {
          deepEqual(frames[n]!.image.data, image.data, `${name} pixels differ from a new session`);
        }
        drawn++;
        // A host can skip a frame. The next one must not patch over the gap.
        if (!chance(5)) {
          ok(fresh.present(frames[2]!, () => {}) && live.present(frames[0]!, displays[0]!.draw) && worker.present(frames[1]!, displays[1]!.draw));
          for (const display of displays) deepEqual(display.pixels, image.data, 'a patched display differs from the frame');
          const [a, b, c] = [live, worker, fresh].map(s => s.presented.getSnapshot()!) as [Json, Json, Json];
          const point = [int(48), int(32)];
          const position = c.unproject(point);
          deepEqual(a.unproject(point), position, 'positions differ');
          // The host of a worker converts coordinates in TypeScript.
          const remote = b.unproject(point);
          ok(position ? remote && position.every((v: number, i: number) => Math.abs(v - remote[i]) < 1e-6) : !remote, 'worker positions differ');
          if (queryable) {
            const hits = c.queryRenderedFeatures().features;
            deepEqual(a.queryRenderedFeatures().features, hits, 'live hits differ from a new session');
            deepEqual((await b.queryRenderedFeatures()).features, hits, 'worker hits differ from a new session');
          }
        }
      } else if (burst.length > 1) {
        // An earlier submission of the burst may have been applied instead.
        const last = lives.findLastIndex(o => accepted(o.status));
        equal(workers.findLastIndex(o => accepted(o.status)), last, 'sessions fell back to different submissions');
        if (last >= 0) current = burst[last];
      }
    } catch (error) {
      console.error(`FUZZ_SEED=${seed}, step ${step}, time ${time}, panOrigin ${JSON.stringify(panOrigin)}\ncurrent: ${JSON.stringify(current)}\nnext: ${burst.map(d => JSON.stringify(d)).join('\nthen: ')}`);
      throw error;
    } finally {
      fresh.dispose();
    }
    // A rejected declaration leaves the session as it was, so continue from the last accepted one.
    next = current ? change(current) : declaration();
    if (chance(panOrigin ? 8 : 2)) panOrigin = panOrigin ? undefined : current?.view;
  }
  for (const display of displays) patches += display.patches;
  live.dispose();
  close();
}
// A generator that is always rejected would pass without checking anything.
ok(drawn > steps / 10, `only ${drawn} of ${steps} declarations were drawn`);
ok(steps < 1000 || (bursts && patches && shifts && moved), 'no burst, patched display, shifted frame or camera-only submission');
console.log(`ok: ${steps} declarations (${drawn} drawn, ${bursts} bursts, ${patches} patched displays, ${shifts} shifted, ${moved} camera-only), seed ${seed}`);
