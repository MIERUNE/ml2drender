// After pnpm build:wasm, run node examples/browser/replay/parcels.mjs [new-output-directory].
// Replay a shared corner edit at 1:500 in Japan Plane Rectangular CS IX (east, north).
import assert from 'node:assert/strict';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { crc32 } from 'node:zlib';
import { MapRenderer, createMapSession } from '@ml2drender/wasm';

const wasm = await WebAssembly.compile(await readFile(new URL(import.meta.resolve('@ml2drender/wasm/renderer.wasm'))));
const crs = {
  projjson: JSON.parse(await readFile(new URL('../../../crates/epsg/data/6677.json', import.meta.url), 'utf8')),
  tileMatrixSet: { origin: [-2097152, 2097152], extentAtZoom0: 4194304 },
};
const metresPerPixel = 500 * 0.0254 / 96;
const zoom = Math.log2(crs.tileMatrixSet.extentAtZoom0 / (512 * metresPerPixel));
const point = (x, y) => [-6032.123456789 + x, -35230.987654321 + y];
const original = {
  A: point(-23, -14), B: point(0, -14), C: point(23, -14),
  D: point(23, 14), E: point(0, 14), F: point(-23, 14), M: point(0, 0),
};
const rings = [['A', 'B', 'M', 'E', 'F', 'A'], ['B', 'C', 'D', 'E', 'M', 'B']];
const surveyMark = point(4.125, 2.75);

function features(nodes, convert = p => p) {
  return rings.map((ring, i) => ({
    type: 'Feature', id: i + 1, properties: { color: ['#94d5bd', '#f3c38c'][i] },
    geometry: { type: 'Polygon', coordinates: [ring.map(key => convert(nodes[key]))] },
  }));
}

const style = (rows = []) => ({
  version: 8,
  sources: { lots: { type: 'geojson', tolerance: 0, data: { type: 'FeatureCollection', features: rows } } },
  layers: [
    { id: 'paper', type: 'background', paint: { 'background-color': '#faf8f1' } },
    { id: 'lots', source: 'lots', type: 'fill', paint: { 'fill-color': ['get', 'color'] } },
    { id: 'boundary', source: 'lots', type: 'line', paint: { 'line-width': 1.5, 'line-color': '#184256' } },
  ],
});
const session = () => createMapSession({ wasm, progressive: false, queryable: true });
const live = session();
const conversion = await MapRenderer.init(style(), { wasm });
const xy = conversion.projected(crs);
const viewAt = p => ({ center: xy.unproject(p), zoom, width: 512, height: 320, pixelRatio: 1 });
let view = viewAt(original.M);
let current = structuredClone(original);
let draft, shown, revision = 0;
const undo = [], redo = [];

// The editor knows the topology. Coincident vertices alone do not imply a link.
function start(pointer) {
  const hits = shown.map.nearestVertices(pointer, { radius: 6, sources: ['lots'] });
  assert.deepEqual(hits.map(h => [h.id, rings[h.id - 1][h.vertex], h.revision]), [[1, 'M', revision], [2, 'M', revision]]);
  draft = { base: revision, nodes: current };
}

function move(pointer) {
  const [x, y] = shown.map.crsToScreen(surveyMark);
  const snap = Math.hypot(x - pointer[0], y - pointer[1]) <= 8;
  draft.nodes = { ...current, M: snap ? surveyMark : shown.map.screenToCrs(pointer) };
  return snap;
}

function commit() {
  const [x, y] = draft.nodes.M;
  const valid = current.A[0] < x && x < current.C[0] && current.B[1] < y && y < current.E[1];
  if (valid) {
    undo.push(current);
    redo.length = 0;
    current = draft.nodes;
  }
  draft = undefined;
  return valid;
}

function submit(session, nodes, baseRevision, pixelRatio = 1) {
  const lots = { revision, baseRevision, features: features(nodes) };
  return session.submit({ style: style(), batches: { lots }, crs, view: { ...view, pixelRatio } });
}

async function draw(session, nodes, baseRevision, ratio) {
  assert.equal((await submit(session, nodes, baseRevision, ratio)).status, 'applied');
  const frame = await session.render();
  assert.ok(frame && !frame.isLoading && !frame.needsRedraw);
  assert.ok(session.presentFrame(frame, () => {}));
  return { map: session.presented.getSnapshot(), image: frame.image };
}

function hits(map, nodes) {
  const probes = [point(-10, 0), point(10, 0), nodes.M, point(2, 1), point(0, 18)];
  return [undefined, ...probes.map(p => map.crsToScreen(p))].map(p =>
    map.queryRenderedFeatures(p).features.map(f => [f.layer.id, f.id]));
}

async function check(step) {
  const nodes = draft?.nodes ?? current;
  for (const key of Object.keys(nodes)) if (key !== 'M') assert.deepEqual(nodes[key], original[key]);
  const fresh = session();
  try {
    const base = revision || undefined;
    revision++;
    shown = await draw(live, nodes, base);
    const reference = await draw(fresh, nodes);
    assert.deepEqual(shown.image.data, reference.image.data, step);
    const ordered = hits(shown.map, nodes);
    assert.deepEqual(ordered, hits(reference.map, nodes), step);
    const shared = shown.map.nearestVertices(shown.map.crsToScreen(nodes.M));
    assert.deepEqual(shared.map(h => [h.id, h.path, h.vertex, h.xy]), [[1, 0, 2, nodes.M], [2, 0, 4, nodes.M]]);
    console.log(step, 'OK');
    return ordered[4];
  } finally {
    fresh.dispose();
  }
}

// Set PNG physical pixel density after IHDR. The renderer knows only the pixel dimensions.
function withDensity(bytes, dpi) {
  const png = Buffer.from(bytes);
  assert.equal(png.toString('ascii', 12, 16), 'IHDR');
  const chunk = Buffer.alloc(21);
  chunk.writeUInt32BE(9);
  chunk.write('pHYs', 4);
  for (const i of [8, 12]) chunk.writeUInt32BE(Math.round(dpi / 0.0254), i);
  chunk[16] = 1;
  chunk.writeUInt32BE(crc32(chunk.subarray(4, 17)), 17);
  return Buffer.concat([png.subarray(0, 33), chunk, png.subarray(33)]);
}

async function print(directory) {
  const dpi = 600, pixelRatio = dpi / 96;
  const output = await MapRenderer.init(style(features(current, p => xy.unproject(p))), { wasm });
  const reference = session();
  try {
    const image = await output.projected(crs).renderView({ ...view, pixelRatio });
    assert.deepEqual([image.width, image.height], [3200, 2000]);
    assert.deepEqual(image.data, (await draw(reference, current, undefined, pixelRatio)).image.data);
    const png = withDensity(await image.toPng(), dpi);
    if (directory) {
      await mkdir(directory);
      await writeFile(join(directory, 'screen.png'), await shown.image.toPng());
      await writeFile(join(directory, 'print.png'), png);
    }
    console.log('600 dpi match', image.width, image.height);
  } finally {
    reference.dispose();
    output.dispose();
  }
}

const offset = ([x, y]) => [x + 3, y - 2];
const grab = () => start(offset(shown.map.crsToScreen(current.M)));
const snap = () => assert.ok(move(offset(shown.map.crsToScreen(surveyMark))));
try {
  const before = await check('initial');
  grab();
  assert.equal(move(shown.map.crsToScreen(point(1, -1))), false);
  await check('drag');
  view = viewAt(point(2, 1));
  await check('pan');
  snap();
  await check('snap');
  draft = undefined;
  assert.deepEqual(current, original);
  await check('cancel');
  grab();
  move(shown.map.crsToScreen(point(25, 2)));
  assert.equal(commit(), false);
  await check('rejected');
  grab();
  snap();
  const stale = draft.base;
  await check('snap again');
  assert.ok(commit());
  assert.deepEqual(current.M, surveyMark);
  await check('commit');
  // An older submission cannot replace the displayed edit.
  const old = await live.submit({ style: style(), crs, view, batches: {
    lots: { revision: revision + 1, baseRevision: stale, features: features(original) },
  } });
  assert.equal(old.status, 'rejected');
  assert.match(old.diagnostics[0].message, /Stale batch revision/);
  await check('stale');
  redo.push(current);
  current = undo.pop();
  assert.deepEqual(current, original);
  await check('undo');
  undo.push(current);
  current = redo.pop();
  assert.deepEqual(current.M, surveyMark);
  assert.notDeepEqual(await check('redo'), before);
  await print(process.argv[2]);
} finally {
  live.dispose();
  conversion.dispose();
}
