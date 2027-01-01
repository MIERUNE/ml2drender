// Edits one of three overlapping translucent parcels in Chrome with WebGPU and compares every
// presented state with a fresh CPU render. Set CHROME to use another executable.
import assert from 'node:assert/strict';
import { after, before, test } from 'node:test';
import { chromium, type Browser, type Page } from 'playwright-core';
import { createServer, type ViteDevServer } from 'vite';
import type { Tests } from './harness.ts';

let server: ViteDevServer, browser: Browser, page: Page;
const errors: string[] = [];

before(async () => {
  server = await createServer({ root: new URL('..', import.meta.url).pathname, logLevel: 'error', server: { port: 0 } });
  await server.listen();
  const { CHROME } = process.env;
  browser = await chromium.launch({
    ...(CHROME ? { executablePath: CHROME } : { channel: 'chrome' }), args: ['--enable-unsafe-webgpu'],
  });
  page = await browser.newPage();
  page.on('pageerror', error => errors.push(String(error)));
  page.on('console', message => { if (message.type() === 'error') errors.push(message.text()); });
  await page.goto(new URL('tests/harness.html', server.resolvedUrls!.local[0]).href);
  await page.waitForFunction(() => window.tests);
});
after(async () => {
  await browser?.close();
  await server?.close();
});

function run<K extends keyof Tests>(name: K, ...args: Parameters<Tests[K]>): Promise<Awaited<ReturnType<Tests[K]>>> {
  return page.evaluate(([name, args]) => (window.tests[name as K] as (...a: unknown[]) => Promise<never>)(...args as unknown[]),
    [name, args] as const);
}
/** Triangle edges can round differently on a GPU. Interiors may differ by one step of a channel. */
function same(d: { pixels: number; max: number; hits: boolean }, edge = 40) {
  assert.ok(d.hits, 'ordered hits differ');
  assert.ok(d.pixels <= edge, `${d.pixels} pixels differ, by up to ${d.max}`);
}

// Enough parcels for tiles to be patched, in source order. Sorted ones are always built again.
for (const [count, sorted, layers] of [
  [8000, false, 'fill'], [8000, false, 'outlined'], [8000, true, 'fill'], [500, false, 'fill'],
  [8000, false, 'line'], [8000, false, 'dash'], [8000, true, 'line'], [8000, false, 'both'], [500, false, 'both'],
] as const) test(`a drag among ${count}${sorted ? ' sorted' : ''} features (${layers}) uploads one and matches the CPU`, async t => {
  const [first, ...edits] = await run('drag', count, sorted, layers);
  t.diagnostic(await run('adapter'));
  t.diagnostic(JSON.stringify([first, ...edits]));
  same(first!);
  if (layers === 'line' || layers === 'dash') assert.ok([first!, ...edits].every(e => e.corner.includes(2)), 'the corner is hit where it is');
  else assert.deepEqual([first!, ...edits].map(e => e.top.filter(id => id <= 3)), [[3, 2], [3, 2], [3], [3], [3, 2]]);
  for (const edit of edits) {
    same(edit);
    assert.ok(edit.stale.pixels > 500, 'the edit shows');
    assert.ok(edit.uploaded > 0 && edit.uploaded < (layers === 'fill' || layers === 'outlined' ? 1000 : 4000), `${edit.uploaded} of ${first!.uploaded} bytes`);
  }
});

for (const layers of ['line', 'both'] as const) test(`styles of lines match the CPU (${layers})`, async t => {
  for (const state of await run('restyle', 1000, layers)) {
    t.diagnostic(JSON.stringify(state));
    same(state);
  }
});

for (const name of ['raster', 'image', 'image in perspective', 'hillshade', 'color relief', 'heatmap', 'heatmap geometry', 'fill', 'line', 'fill pattern', 'line pattern', 'dashes by feature', 'gradient', 'background pattern', 'end of the world',
  'fill as a whole', 'line as a whole', 'raster as a whole', 'see through'] as const) test(`a layer matches the CPU through changes and turns (${name})`, async t => {
  const states = await run('layer', name);
  states.forEach(state => t.diagnostic(JSON.stringify(state)));
  for (const state of states) {
    // Rounding shifts soft ends of dashes and edges of patterns by a few steps.
    const { far, max } = state;
    // Overlapping segments and strips accumulate in R16Float. The default
    // color ramp amplifies rounding differences where several lines cross.
    const overlap = name === 'heatmap geometry' && !['one line', 'one outline', 'vertices'].includes(state.name);
    // A blend can double an error of one step in what is below, and burning divides it by the color of the layer.
    if (overlap) {
      assert.equal(far, 0, `geometry heatmap differs by up to ${max}`);
      assert.ok(state.hits, 'ordered hits differ');
    } else if (/layer-blend/.test(state.name) && (/burn/.test(state.name) ? far < 700 : max <= 3)) assert.ok(state.hits, 'ordered hits differ');
    else same(state, far <= 2 ? 300 : 40);
    assert.equal(state.skipped, '[]');
    assert.ok(state.shown > 500, 'the layer shows');
    if (state.changed !== undefined) assert.ok(state.changed > 500, `${state.name} changed only ${state.changed} pixels`);
    if (state.name === 'again') assert.equal(state.uploaded, 0);
  }
});

test('heatmaps reuse density only while the inputs match', async t => {
  const states = await run('heatCache');
  for (const state of states) {
    t.diagnostic(JSON.stringify(state));
    assert.ok(state.max <= 1, state.name);
    const unchanged = ['color', 'still'].includes(state.name);
    const oneLayer = ['skipped span write', 'skipped point write', 'uniform'].includes(state.name);
    assert.equal(state.passes, unchanged ? 0 : oneLayer ? 1 : 2, state.name);
    if (state.name === 'pan 2') assert.equal(state.uploaded, 0);
  }
});

const TRANSITION = ['interpolate', ['linear'], ['zoom'], 1, 'vertical-perspective', 9, 'mercator'];
/** Almost a globe where the whole world shows. */
const SMALL = ['interpolate', ['linear'], ['zoom'], 0, 'vertical-perspective', 5, 'mercator'];
const CAMERAS = [['background', 'globe'], ['fill', 'globe'], ['line', 'globe'], ['raster', 'globe'], ['hillshade', 'globe'], ['relief', 'globe'],
  ['circle', 'globe'], ['sortedCircle', 'globe'], ['heatmap', 'globe'], ['heatmapLines', 'globe'], ['heatmapAreas', 'globe'], ['label', 'globe'], ['groundLabel', 'globe'], ['lineLabel', 'globe'], ['image', 'globe'], ['worldImage', 'globe'],
  ['fill', TRANSITION], ['line', TRANSITION], ['raster', TRANSITION], ['circle', TRANSITION], ['heatmap', TRANSITION], ['heatmapLines', TRANSITION], ['label', TRANSITION], ['groundLabel', TRANSITION], ['lineLabel', TRANSITION], ['image', TRANSITION],
  ['atmosphere', 'globe'], ['atmosphere', SMALL], ['background', SMALL], ['end', SMALL], ['endRaster', SMALL], ['endCircle', SMALL]] as const;
/** What a tilt changes. The small transitions of the CPU are not reliable then. */
const TILTED = CAMERAS.filter(([, projection]) => projection !== SMALL);
for (const [name, projection, pitch] of [...CAMERAS.map(c => [...c, 0] as const), ...TILTED.map(c => [...c, 50] as const)]) test(`a globe matches the CPU (${name}${projection === 'globe' ? '' : projection === SMALL ? ' in transition, small' : ' in transition'}${pitch ? ', tilted' : ''})`, async t => {
  const states = await run('globe', name, false, projection, pitch);
  states.forEach(({ images, ...state }) => t.diagnostic(JSON.stringify(state)));
  for (const { name: step, lost, missed, shown, wrong, skipped, uploaded } of states) {
    assert.equal(skipped, '[]');
    // The CPU draws a translated fill by another path. Near a pole some of its fills reach too far:
    // crates/core/src/tests/globe.rs compares the hits with the ground.
    assert.ok(wrong <= (projection === 'globe' && !pitch && name !== 'fill' ? 0 : name === 'end' ? 80 : 2), `ordered hits differ at ${wrong} places`);
    // The camera moves without geometry, unless it needs other tiles.
    if (step === 'again' || !pitch && step === 'a turn' && /^(fill|line|background|circle|heatmap)$/.test(name)) assert.equal(uploaded, 0);
    // A tilted view that turns shows some other tiles.
    if (step === 'a turn' && /^(fill|line|heatmap)$/.test(name)) assert.ok(uploaded < states[0]!.uploaded, `${uploaded} of ${states[0]!.uploaded} bytes`);
    // Fine shading near a pole is noise that no two samplings share.
    if (name === 'hillshade' && !/"zoom":(3|5|8)/.test(step)) continue;
    assert.ok(Math.max(lost, missed) <= shown * 0.08, `${step}: ${lost} and ${missed} of ${shown} pixels are elsewhere`);
  }
});

for (const kind of ['fill', 'line', 'circle'] as const) test(`an edit on a globe uploads one feature (${kind})`, async t => {
  const [first, ...states] = await run('globeEdit', 2000, kind);
  t.diagnostic(JSON.stringify([first, ...states]));
  for (const { name, uploaded, lost, missed, wrong } of [first!, ...states]) {
    assert.equal(wrong, 0, 'ordered hits differ');
    assert.ok(Math.max(lost, missed) < 1500, `${name}: ${lost} and ${missed} pixels are elsewhere`);
    if (name.startsWith('edit')) assert.ok(uploaded > 0 && uploaded < 2000, `${uploaded} of ${first!.uploaded} bytes`);
    if (name === 'a turn' || name === 'a zoom') assert.equal(uploaded, 0);
  }
});

test('outlines of fills match the CPU', async t => {
  for (const state of await run('outline', 1000)) {
    t.diagnostic(JSON.stringify(state));
    same(state);
    if (state.name !== 'fill-antialias false') assert.ok(state.outline > 200, 'the outline shows');
  }
});

for (const cap of ['butt', 'round', 'square'] as const) test(`dashes match the CPU (${cap})`, async t => {
  for (const state of await run('dashes', 1000, cap)) {
    t.diagnostic(JSON.stringify(state));
    same(state);
    if (!/null|2,0/.test(state.name)) assert.ok(state.dashes > 200, 'the dashes show');
  }
});

for (const name of ['labels', 'raster', 'fill', 'line', 'circle', 'heatmap', 'background'] as const) test(`changes in time match the CPU (${name})`, async t => {
  const states = await run('animation', name);
  states.forEach(state => t.diagnostic(JSON.stringify(state)));
  for (const state of states) {
    assert.equal(state.skipped, '[]');
    same(state, state.far <= 2 ? 300 : 40);
  }
  assert.ok(states.filter(s => s.pending && s.moved > 500).length > 2, 'the changes take time');
});

for (const [name, layout, paint] of [
  ['text and icons', {}, {}],
  ['rotated text and icons', { 'text-rotate': ['*', ['get', 'kind'], -26], 'icon-rotate': 32 }, {}],
  ['icons with a distance', { 'icon-image': 'mark', 'icon-size': 1.3 }, { 'icon-color': '#070', 'icon-halo-color': '#ff0', 'icon-halo-width': 2 }],
  ['overlapping labels', { 'text-allow-overlap': true, 'icon-allow-overlap': true, 'text-letter-spacing': -0.1 }, {}],
  ['labels sorted across tiles', { 'text-allow-overlap': true, 'icon-allow-overlap': true, 'symbol-sort-key': ['%', ['id'], 7] }, {}],
  ['sorted labels with overlapping halos', { 'text-allow-overlap': true, 'icon-allow-overlap': true, 'text-letter-spacing': -0.1, 'icon-size': 1.3, 'symbol-sort-key': ['-', 0, ['id']] }, {}],
  ['images in text', { 'text-field': ['format', ['get', 'name'], { 'text-color': '#f0f' }, ['image', 'dot'], {}, 'x', { 'font-scale': 1.5 }] }, {}],
] as const) test(`labels match the CPU (${name})`, async t => {
  for (const state of await run('labels', 1500, layout, paint)) {
    t.diagnostic(JSON.stringify(state));
    same(state);
    assert.ok(state.labels > 2000, 'the labels show');
    if (state.changed !== undefined) assert.ok(state.changed > 100, `${state.name} changed only ${state.changed} pixels`);
  }
});

test('terrain block culling preserves coverage at ridges and partial edge blocks', async t => {
  for (const state of await run('terrainBlocks')) {
    t.diagnostic(JSON.stringify(state));
    assert.equal(state.alpha, 0);
    // The resolved color can round differently across MSAA draws.
    assert.ok(state.max <= (state.samples === 4 ? 2 : 0));
    assert.ok(state.drawn < state.total);
    assert.equal(state.drawn === 0, state.pan === 2000);
  }
});

test('terrain reuses both buffers during camera motion and indices during elevation edits', async t => {
  const states = await run('residentGrid');
  t.diagnostic(JSON.stringify(states));
  const vertices = 5 * 3 * 16, mesh = vertices + 4 * 2 * 6 * 2;
  const peakEdit = 5 * 16; // The center height and four adjacent slopes.
  assert.deepEqual(states.map(s => s.uploaded), [mesh, 0, 0, 0, 0, peakEdit, mesh, 0, mesh]);
  assert.equal(states.at(-1)!.hash, states[0]!.hash);
  assert.equal(new Set(states.map(s => s.hash)).size, states.length - 1);
});

test('ground lighting is opt-in and smooth with and without a map texture', async t => {
  for (const draped of [false, true]) {
    const { states, invalid } = await run('groundLighting', draped);
    t.diagnostic(JSON.stringify(states));
    assert.ok(invalid);
    const [off, on, half, reset] = states;
    assert.deepEqual(reset, off);
    assert.deepEqual(off!.ground, [202, 202, 202, 202, 202]);
    assert.equal(off!.center, draped ? 128 : 202);
    assert.equal(off!.east, off!.center);
    assert.ok(on!.east < half!.east && half!.east < off!.east);
    for (const state of states) {
      assert.deepEqual(state.hits, draped ? [7] : []);
      assert.equal(state.passes, draped ? 1 : 0);
    }
    const lit = on!.ground;
    assert.ok(lit[0]! > 202 && lit[4]! < 202);
    assert.ok(lit.slice(1).every((value, i) => value < lit[i]!));
    assert.ok(half!.ground.every((value, i) => Math.abs(value - (202 + lit[i]!) / 2) <= 1));
  }
});

test('labels, icons and circles face the viewer on a tilted map, with and without terrain', async t => {
  const states = await run('tiltedMarks');
  for (const state of states) {
    t.diagnostic(JSON.stringify(state));
    const { stage, pin, ring, tower, text } = state;
    assert.deepEqual(state.skipped, []);
    if (stage === 'ridge') {
      for (const place of [pin, ring, tower, text]) assert.deepEqual(place.hits, [], 'the ridge hides all');
      continue;
    }
    // Marks show in the order of the style. Only the ground hides them, not the tower.
    assert.deepEqual(tower.hits, [12, 12, 13]);
    assert.deepEqual(pin.hits, [11, 11]);
    assert.equal(pin.color[0], 200);
    assert.deepEqual(ring.color, ['paint', 'reset'].includes(stage) ? [0, 255, 0, 255] : [255, 0, 0, 255]);
    assert.ok(ring.hits.includes(11));
    assert.ok(text.hits.includes(11));
  }
  const [plane, turn] = states.map(({ stage, ...state }) => state);
  assert.deepEqual(turn, plane, 'level terrain looks like none');
});

test('draped roads and fills follow the nearest visible ground through edits and resize', async t => {
  const states = await run('drape');
  // Other heights show other parts of the ground, which is then drawn again.
  assert.deepEqual(states.map(s => s.passes), [0, 0, 1, 1, 2, 3, 4, 5, 5]);
  for (const state of states) t.diagnostic(JSON.stringify(state));
  for (const { stage, road, north, park, seam, tower, uploaded } of states) {
    const moved = ['flat', 'slope', 'still', 'reset'].includes(stage);
    const colored = ['paint', 'retina', 'reset'].includes(stage);
    const street = moved ? north : road;
    if (stage === 'ridge') {
      assert.deepEqual(road.hits, []);
      assert.ok(road.color[1]! > road.color[0]!);
      assert.deepEqual(tower.hits, []);
      continue;
    }
    assert.deepEqual(street.hits, [2, 1]);
    assert.deepEqual(street.color, [255, 0, colored ? 255 : 0, 255]);
    assert.deepEqual(park.hits, [1]);
    assert.deepEqual(park.color, [0, 255, 0, 255]);
    if (!moved) {
      assert.deepEqual(seam, street);
      // A surface hides what is behind the tower. A map without one has it below the tower, as without a pitch.
      assert.deepEqual(tower.hits, stage === 'tilt' ? [3, 2, 1] : [3]);
      assert.ok(tower.color[2]! > tower.color[0]!);
    }
    if (stage === 'still') assert.equal(uploaded, 0);
  }
});

test('layer opacity survives a move between flat, draped and multisampled ground', async () => {
  for (const { stage, road, north, tower } of await run('drape', true)) {
    if (stage === 'ridge') {
      assert.deepEqual(tower.hits, []);
      continue;
    }
    const street = ['flat', 'slope', 'still', 'reset'].includes(stage) ? north : road;
    assert.deepEqual(street.hits, [2, 1]);
    const blue = ['paint', 'retina', 'reset'].includes(stage) ? 128 : 0;
    [128, 128, blue, 255].forEach((channel, i) => assert.ok(Math.abs(street.color[i]! - channel) <= 1,
      JSON.stringify({ stage, street })));
  }
});

for (const ao of [false, true]) test(`panning flat buildings ${ao ? 'with wall AO ' : ''}changes the picture and hits without uploading the mesh`, async () => {
  const frames = await run('buildingPan', ao);
  for (const [i, frame] of frames.entries()) {
    if (i === 0) assert.ok(frame.uploaded > 0);
    else assert.equal(frame.uploaded, 0);
    assert.ok(frame.equal, JSON.stringify({ i, ...frame }));
    assert.ok(frame.probes > 0);
    assert.equal(frame.mismatches, 0);
    const centered = i % 4 === 0 || i % 4 === 3;
    assert.deepEqual(frame.center, centered ? [2] : []);
    assert.equal(!!frame.red, centered);
  }
});

test('pitch, shared depth and a foreground ridge agree with visible building hits', async t => {
  const states = await run('ridge');
  for (const state of states) t.diagnostic(JSON.stringify(state));
  for (const { stage, overlap, uploaded } of states) {
    if (stage === 'ridge' || stage === 'repeat') {
      assert.deepEqual(overlap.hits, []);
      assert.ok(overlap.color[1]! > overlap.color[0]!);
      if (stage === 'repeat') assert.equal(uploaded, 0);
    } else {
      assert.deepEqual(overlap.hits, [stage === 'swap' ? 2 : 1]);
      if (stage === 'lower') assert.ok(overlap.color[0]! > overlap.color[1]!);
      else {
        const expected = stage === 'swap' ? [133,133,255,255] : [255,132,132,255];
        expected.forEach((v,i) => assert.ok(Math.abs(overlap.color[i]! - v) <= 1));
      }
    }
  }
  assert.notDeepEqual(states[0]!.south.color, states[1]!.south.color);
});

test('scattered wall colors survive a skipped frame', async () => {
  assert.deepEqual(await run('skippedWallColors', false), { changed: true, equal: true, uploaded: true, scattered: true });
});

test('wall AO survives a skipped frame without a mesh upload', async () => {
  assert.deepEqual(await run('skippedWallColors', true), { changed: true, equal: true, uploaded: false, scattered: false });
});

test('height edits restore unchanged ground AO and skipped uploads invalidate it', async () => {
  const states = await run('effectEdits');
  for (const s of states) {
    assert.ok(s.equal && s.hits, s.stage);
  }
  assert.equal(states[2]!.restores, 1);
  // Another tilt shows another part of the ground, so only the frame after it needs no mask.
  assert.equal(states[4]!.passes, states[3]!.passes);
  assert.ok(states[5]!.passes > states[4]!.passes);
});

test('two layers share one ground mask with independent AO strengths and radii', async () => {
  const [both, short, long] = await run('sharedGroundMask');
  assert.ok(short![0]! < long![0]! && short![1] === 255 && long![1]! < 255);
  assert.deepEqual(both, [short![0], long![1]]);
});

test('a taller building shadows a lower roof without shadowing itself or changing hits', async t => {
  const frames = await run('roofShadows');
  t.diagnostic(JSON.stringify(frames));
  assert.deepEqual(frames[0], frames[5]);
  assert.deepEqual(frames[1], frames[2]);
  // Lowering the caster to the same height clears the shadow, even though
  // the ground mask still contains a shadow and the receiver did not move.
  assert.deepEqual(frames[0], frames[3]);
  assert.deepEqual(frames[1], frames[4]);
  for (const frame of frames) {
    assert.deepEqual(frame.hits, [2]);
    frame.gpu.forEach((v, i) => assert.ok(Math.abs(v - frame.cpu[i]!) <= 1));
  }
  for (const key of ['cpu', 'gpu'] as const) {
    const before = frames[0]![key], after = frames[1]![key];
    assert.equal(after[0], before[0]);
    assert.ok(after[1]! < before[1]! - 50);
    assert.equal(after[2], before[2]);
  }
});

test('a tower shadows a lower roof on a tilted map, also in the distance and after a resize', async t => {
  const [light, ...dark] = await run('tiltedRoofShadows');
  t.diagnostic(JSON.stringify({ light, dark }));
  for (const frame of dark) light!.forEach((row, i) => {
    const [shaded, lit] = frame[i]!;
    for (const point of [...row, shaded!, lit!]) assert.deepEqual(point.hits, [10 * i + 2]);
    assert.ok(shaded!.color < row[0]!.color - 50, 'the shadow shows');
    assert.equal(lit!.color, row[1]!.color);
  });
});

test('roof styles, rounding, wall AO and ground shadows survive edits', async t => {
  const frames = await run('roofStyles');
  for (const f of frames) t.diagnostic(JSON.stringify(f));
  const at = (name: string) => frames.find(f => f.stage === name)!;
  assert.equal(at('flat').hash, at('clear').hash);
  assert.equal(at('flat').hash, at('noRise').hash);
  assert.deepEqual(at('flat').corner, [42]);
  assert.deepEqual(at('corners').corner, []);
  assert.equal(at('shadow').west, 255);
  assert.ok(at('eastLight').west < 200);
  assert.equal(at('eastLight').far, 255);
  assert.equal(at('ambient').far, 255);
  assert.deepEqual(at('ambient').rise, [223, 223]);
  assert.deepEqual(at('tinted').rise, [0, 0]);
  assert.ok(at('shadow').far < 200);
  assert.deepEqual(at('shadow').east, []);
  assert.equal(at('shadow').hash, at('repeat').hash);
  assert.equal(at('repeat').bytes, 0);
  assert.ok(at('contact').near < 255);
  assert.equal(at('contact').far, 255);
  // Four wall instances, with no copies from neighboring tiles.
  assert.equal(at('contact').bytes, 4 * 32);
  assert.equal(at('weaker').bytes, 0);
  assert.ok(at('weaker').near > at('contact').near && at('weaker').near < 255);
  assert.equal(at('wider').bytes, 0);
  assert.ok(at('wider').far < 255);
  const roofs = frames.slice(frames.indexOf(at('skillion')), frames.indexOf(at('gableAgain')));
  assert.equal(new Set(roofs.map(f => f.hash)).size, 10);
  for (const roof of roofs) assert.deepEqual(roof.center, [42]);
  // A barrel has twelve bands of geometry. The color ramp should be
  // smoother than that, while a gable must retain its sharp ridge.
  assert.ok(at('round').shades > 12);
  assert.ok(at('dome').shades > 12);
  assert.equal(at('rotated').shades, 2);
  assert.equal(at('gableAgain').hash, at('gabled').hash);
  assert.notEqual(at('rotated').hash, at('gabled').hash);
  assert.notEqual(at('pitch').hash, at('wall').hash);
  for (const name of ['wall', 'wallHalf', 'wallAgain', 'wallOff', 'wallOn', 'wallNarrow', 'wallZeroRadius', 'wallRestored']) {
    assert.equal(at(name).bytes, 0, name);
    assert.deepEqual(at(name).center, at('pitch').center, name);
  }
  for (const name of ['wall', 'pitch'] as const) assert.notEqual(at('wallHalf').hash, at(name).hash);
  for (const name of ['wallAgain', 'wallOn', 'wallRestored'] as const) assert.equal(at(name).hash, at('wall').hash);
  assert.equal(at('wallOff').hash, at('pitch').hash);
  assert.equal(at('wallZeroRadius').hash, at('pitch').hash);
  assert.notEqual(at('wallNarrow').hash, at('wall').hash);
  assert.notEqual(at('wallNarrow').hash, at('pitch').hash);
  assert.notEqual(at('wall').hash, at('draped').hash);
  assert.equal(at('wall').hash, at('noShadow').hash);
  assert.deepEqual(at('hidden').center, []);
  assert.equal(at('shown').hash, at('noShadow').hash);
  assert.deepEqual(at('shown').center, at('wall').center);
});

test('4x MSAA smooths the silhouette without double blending or changing hits', async t => {
  const rows = await run('sceneSamples');
  // One pass, two passes sharing depth, then one pass again, at the same size.
  assert.deepEqual(rows[1]!.states[0], rows[0]!.states[0]);
  assert.deepEqual(rows[2]!.states, rows[0]!.states);
  for (const row of rows) {
    t.diagnostic(JSON.stringify(row));
    const [off, on, restored] = row.states;
    assert.deepEqual(restored, off);
    assert.deepEqual(on!.hits, off!.hits);
    assert.equal(on!.hits[0], 1);
    assert.equal(on!.ground, off!.ground);
    assert.ok(on!.partial > off!.partial + 100);
    assert.deepEqual(on!.color, off!.color);
    // White ambient light adds 0.03 to red's two empty channels before blending.
    assert.ok(on!.color[0]! >= 254 && Math.abs(on!.color[1]! - 131) <= 1 && Math.abs(on!.color[2]! - 131) <= 1);
  }
});

for (const names of [['background', 'fill', 'line', 'circle', 'sortedCircle'], ['image', 'worldImage', 'hillshade', 'heatmap', 'raster'], ['label', 'groundLabel', 'town']] as const) {
  test(`a flat map does not change when it starts to tilt: ${names.join(', ')}`, async t => {
    for (const name of names) {
      for (const { images, ...state } of await run('barelyTilted', name)) {
        t.diagnostic(JSON.stringify({ layer: name, ...state }));
        assert.equal(state.skipped, '[]');
        // Images take the level of detail of their tile, and the CPU cuts wide lines in other places.
        const some = ['raster', 'hillshade'].includes(name) ? 3000 : 200;
        assert.ok(state.lost < some && state.missed < some, `${state.lost} and ${state.missed} pixels differ`);
        assert.ok(state.wrong <= 40, `${state.wrong} hits differ`);
      }
    }
  });
}

test('a tilted flat map agrees with the CPU up to its far edge', async t => {
  for (const name of ['fill', 'circle', 'label', 'heatmap', 'heatmapLines', 'heatmapAreas', 'worldImage'] as const) {
    for (const { images, ...state } of await run('globe', name, false, 'mercator', 50)) {
      t.diagnostic(JSON.stringify({ layer: name, ...state }));
      if (state.name === 'again') assert.equal(state.uploaded, 0);
      assert.equal(state.skipped, '[]');
      assert.equal(state.wrong, 0);
      // On the CPU, heatmaps of lines and areas keep their radius in pixels at any distance.
      if (['heatmapLines', 'heatmapAreas'].includes(name)) continue;
      assert.ok(state.lost < 1500 && state.missed < 1500, `${state.lost} and ${state.missed} pixels differ`);
    }
  }
});

test('a globe that turns into a flat map shows every layer at any turn of the longitude', async t => {
  for (const name of ['turnedFill', 'turnedRaster', 'turnedHills'] as const) for (const pitch of [0, 45]) {
    for (const { images, ...state } of await run('globe', name, false, 'globe', pitch)) {
      if (!state.name.includes('center')) continue;
      t.diagnostic(JSON.stringify({ layer: name, pitch, ...state }));
      assert.equal(state.skipped, '[]');
      assert.equal(state.wrong, 0);
      assert.ok(state.shown > 10000, 'the layer shows');
      assert.ok(state.lost < 1500 && state.missed < 1500, `${state.lost} and ${state.missed} pixels differ`);
    }
  }
});

test('a tilted flat map shows the worlds near and far', async t => {
  for (const name of ['worlds', 'worldsRaster', 'worldsHeatmap'] as const) {
    for (const { images, ...state } of await run('globe', name, false, 'mercator', 60)) {
      if (!state.name.includes('bearing')) continue;
      t.diagnostic(JSON.stringify({ layer: name, ...state }));
      assert.equal(state.skipped, '[]');
      assert.equal(state.wrong, 0);
      assert.ok(state.lost < 1500 && state.missed < 1500, `${state.lost} and ${state.missed} pixels differ`);
    }
  }
});

test('heatmaps of lines and areas lie on a tilted flat map as on level terrain, and small pans keep them', async t => {
  for (const { images, ...state } of await run('tiltedHeat')) {
    t.diagnostic(JSON.stringify(state));
    assert.equal(state.skipped, '[]');
    // The two sample thin bands in the distance differently, unless there are enough pixels.
    const most = state.ratio > 1 ? 0.03 : 0.25;
    assert.ok(state.rows.every((part, row) => part < (row === 0 ? most : 0.01)), `${state.rows} of each quarter differ`);
    assert.deepEqual(state.again, [0, 0, 0, 0], 'a pan shows what a new map does');
    if (!state.world && state.nth === 2) assert.ok(state.uploaded < state.whole / 10, `${state.uploaded} bytes for a small pan`);
  }
});

test('level terrain shows every kind of background as a map without terrain does', async t => {
  for (const { images, ...state } of await run('terrainBackgrounds')) {
    t.diagnostic(JSON.stringify(state));
    const { projection, name, nth, far, shown, skipped } = state;
    if (projection === 'mercator' || nth) assert.equal(skipped, '[]');
    assert.ok(shown > 0.15, 'the map shows');
    // A picture of the ground has softer edges, and a pattern is full of them.
    assert.ok(far < (name === 'pattern' ? 0.4 * shown : 0.005), `${far} of all pixels differ`);
  }
});

test('the terrain of a style agrees with a grid of the same hills', async t => {
  const { states, others, parents, nothing, zero } = await run('styleTerrain');
  for (const { images, ...state } of states) {
    t.diagnostic(JSON.stringify(state));
    // A silhouette or an edge can take another pixel: elevations come in steps of a tenth of a meter, exaggerated, and the grid of the distance is coarser.
    assert.ok(state.far < 400 && state.wrong <= 24, `${state.far} pixels and ${state.wrong} hits differ`);
    assert.ok(state.relief > 20000 && state.buildings > 10, 'hills and buildings show');
    assert.equal(state.unasked, 0, 'without terrain, nobody asks for elevations');
    assert.equal(state.skipped, '[]');
    if (state.name === 'again') assert.equal(state.uploaded, 0);
    // Without the grid of the distance, the edge of the other one has its own heights again.
    if (state.name === 'from above') assert.ok(state.uploaded < 20000, `${state.uploaded} bytes for the edge`);
  }
  const uploads = Object.fromEntries(states.map(s => [s.name, s.uploaded]));
  assert.ok(uploads['another']! < 100000 && uploads['a pan back']! < 20000, `${uploads['another']} and ${uploads['a pan back']} bytes for small pans`);
  others.forEach(({ image, ...state }) => t.diagnostic(JSON.stringify(state)));
  assert.equal(others.find(o => o.name === 'a globe')!.skipped, '[]');
  assert.ok(parents.far < 1000 && parents.wrong < 20, 'a parent tile fills in');
  assert.deepEqual([nothing, zero], [{ far: 0, wrong: 0 }, { far: 0, wrong: 0 }], 'without elevations the ground is level');
});

test('a globe shows the terrain of a style, with hits of what shows', async t => {
  for (const { images, ...state } of await run('globeTerrain')) {
    t.diagnostic(JSON.stringify(state));
    const { name, camera, far, covered, wrong, unlike: [unlike, right] } = state;
    assert.equal(state.again, 0, 'a frame at rest sends nothing');
    assert.equal(state.skipped === '[]', name !== 'far away');
    // At the edge of a shape or of the globe, the color can be that of a neighbor.
    assert.ok(unlike! <= Math.max(12, right!), `${unlike} hits are not what shows`);
    // Close up, a globe is as good as flat.
    if (name.startsWith('close')) assert.ok(far < 1200 && covered === 0 && wrong <= 40, `${far} pixels and ${wrong} hits differ from a flat map`);
    // Level ground is a picture, whose edges are softer.
    else if (name.includes('level')) assert.ok(far < 8000 && covered < 250, `${far} and ${covered} pixels differ from a globe without terrain`);
    else if (name === 'high') assert.ok(far > 10000, 'mountains show');
    if (/139.703|141,35/.test(camera)) assert.ok(state.uploaded < 300000, `${state.uploaded} bytes for a small pan`);
  }
});

test('terrain shows up to the far edge of a tilted view, with hits of what shows', async t => {
  for (const { images, ...state } of await run('farTerrain')) {
    t.diagnostic(JSON.stringify(state));
    assert.deepEqual(state.unlike[0], 0, 'the color of a point is that of its first hit');
    // The CPU draws distant heat of lines as wide as the near one.
    if (state.kind !== 'heat of lines') assert.ok(state.cpu.rows.every(n => n < 65536 * 0.15), `${state.cpu.rows} pixels of each quarter differ on the CPU`);
    assert.equal(state.cpu.bare, 0, 'the picture of the ground on the CPU ends within the view');
    if (state.exaggeration === 3 && state.camera.includes('"pitch":0')) assert.ok(state.cpu.wrong < 50, `${state.cpu.wrong} hits differ on the CPU`);
    else assert.ok(state.cpu.wrong <= 1, `${state.cpu.wrong} hits differ on the CPU`);
    if (state.exaggeration > 1) continue;
    // Pictures of the ground have softer edges than shapes that are drawn tilted.
    // Without terrain, the density has a quarter of the resolution of the output, too coarse for the thin bands of distant lines.
    const most = (row: number) => row === 0 && state.kind === 'heat of lines' ? 0.25 : 0.15;
    assert.ok(state.rows.every((n, row) => n < 65536 * most(row)), `${state.rows} pixels of each quarter differ`);
    // For the same reason, the soft edges of those bands are wider there.
    if (state.kind !== 'heat of lines') assert.ok(state.bare < 20, `${state.bare} pixels have no ground`);
    assert.ok(state.wrong <= 1, `${state.wrong} hits differ`);
  }
});

test('labels and circles stand on terrain, and hills hide those behind them', async t => {
  for (const { images, ...state } of await run('standing')) {
    t.diagnostic(JSON.stringify(state));
    assert.equal(state.wrong, 0, 'hits differ');
    assert.deepEqual(state.skipped, []);
    const level = state.camera.includes('"pitch":0');
    // Without heights, marks are as on a tilted map without terrain. Those that lie on it are read from a picture.
    if (state.name === 'level' || state.name === 'hills with a road') assert.equal(state.far, 0);
    else if (state.name.includes('hills')) assert.ok(state.far < 200 && state.marks[0]! > 1000, `${state.far} pixels differ`);
    else assert.ok(state.far < (level ? 1 : 10000), `${state.far} pixels differ`);
    if (/level|hills$/.test(state.name)) assert.equal(state.passes, 0, 'there is no picture of the ground');
    // Seen from above, hills show ground beyond the picture of the CPU. The edges of a road differ, as the GPU reads a level picture.
    const beyond = level && state.name.includes('hills');
    assert.ok(state.cpu.wrong <= (beyond ? 20 : 0), `${state.cpu.wrong} hits differ on the CPU`);
    assert.ok(state.cpu.far <= state.far + (beyond ? 8000 : state.name === 'hills with a road' ? 4000 : 20), `${state.cpu.far} pixels differ on the CPU`);
  }
});

test('shadows and occlusion on tilted ground are the same on the CPU and the GPU', async t => {
  for (const { images, ...state } of await run('groundShadows')) {
    t.diagnostic(JSON.stringify(state));
    assert.ok(state.shaded > 30000, `${state.shaded} pixels are dark`);
    // Only the edges differ, which the GPU reads from a level picture.
    assert.ok(state.far <= (state.pitch ? 2000 : 0), `${state.far} pixels differ`);
  }
});

test('buildings hide the labels and circles behind them if asked, and hits agree', async t => {
  for (const { images, ...state } of await run('hiddenMarks')) {
    t.diagnostic(JSON.stringify(state));
    const [before, after] = state.seen as [number, number];
    assert.equal(state.wrong, 0, 'marks differ from the rays to the camera');
    assert.ok(state.restored, 'the option leaves something behind');
    // The letters of labels that overlap can blend to the color of another one.
    if (state.kind === 'labels') assert.ok(state.unlike[1]! <= state.unlike[0]! && !state.unlike[2], `${state.unlike} hits differ`);
    else assert.deepEqual(state.unlike, [0, 0, 0], 'hits differ');
    // Buildings paint over what lies on terrain in any case.
    if (/terrain|hills/.test(state.name) && /flat|lying/.test(state.kind)) assert.equal(after, before);
    else assert.ok(before > 150 && after < before - 10, `${after} of ${before} marks show`);
  }
});

test('distant images and elevations come from coarser tiles and look the same', async t => {
  for (const state of await run('distantTiles')) {
    t.diagnostic(JSON.stringify(state));
    assert.ok(state.far < 100, `${state.far} pixels differ`);
    if (state.camera.includes('60')) assert.ok(state.coarser > 0 && state.asked[0]! < state.asked[1]!, `${state.asked} tiles`);
  }
});

test('buildings on a globe match the flat map close to the ground, and end at the horizon', async t => {
  const { states, low, edit } = await run('globeBuildings');
  for (const { images, ...state } of states) {
    t.diagnostic(JSON.stringify(state));
    assert.equal(state.skipped, '[]');
    assert.equal(state.wrong, 0, 'ordered hits differ');
    assert.equal(state.again, 0);
    // A few pixels at edges can differ.
    assert.ok(state.shown > 50000 && state.far < state.shown * 0.0005, `${state.far} of ${state.shown} pixels differ`);
    assert.equal(state.cpuWrong, 0, 'CPU and WebGPU hits differ');
    assert.ok(state.cpuFar < state.shown * 0.0005, `${state.cpuFar} pixels differ on the CPU`);
  }
  low.forEach(({ image, ...state }, i) => {
    t.diagnostic(JSON.stringify(state));
    assert.equal(state.wrong, 0, 'what shows is what is hit');
    assert.equal(state.shown > 0, i < 4, 'the far side of the globe is hidden');
    assert.equal(state.cpuWrong, 0, 'CPU and WebGPU disagree at the horizon');
    if (i) assert.equal(state.uploaded, 0, 'a camera moves without geometry');
  });
  t.diagnostic(JSON.stringify(edit));
  assert.ok(edit.changed > 1000 && edit.differ === 0 && edit.wrong === 0);
  assert.ok(edit.uploaded > 0 && edit.uploaded < edit.whole / 2, `${edit.uploaded} of ${edit.whole} bytes`);
});

test('extrusions use depth for drawing and picking and blend a translucent layer once', async t => {
  const white = { color: [255, 255, 255, 255], hits: [] };
  for (const f of await run('buildings')) {
    t.diagnostic(JSON.stringify(f));
    assert.deepEqual(f.cpuHits, [f.overlap.hits, f.roof.hits, f.wall.hits, f.hole.hits]);
    if (f.stage === 'hid') {
      assert.deepEqual(f.cpuRoof, [255, 255, 255]);
      for (const p of [f.overlap, f.roof, f.wall, f.hole, f.seam, f.outer]) assert.deepEqual(p, white);
      continue;
    }
    const front = ['shorter', 'restore'].includes(f.stage) ? 2 : 1;
    const tint = (rgb: number[], expected: number[]) => expected.forEach((v,i) => assert.ok(Math.abs(rgb[i]! - v) <= 1));
    assert.deepEqual(f.overlap.hits, [front]);
    assert.ok(front === 1 ? f.cpuRoof[0]! > f.cpuRoof[2]! : f.cpuRoof[2]! > f.cpuRoof[0]!);
    tint(f.overlap.color, [...f.cpuRoof, 255]);
    assert.deepEqual(f.roof.hits, [3]);
    tint(f.roof.color, [131,255,131,255]);
    assert.deepEqual(f.seam, f.roof);
    assert.deepEqual(f.outer, f.roof);
    assert.deepEqual(f.hole, white);
    if (f.stage === 'start' || f.stage === 'still') {
      assert.deepEqual(f.wall.hits, [3]);
      assert.ok(f.wall.color[1]! > 128 && f.wall.color[1]! < 255);
    } else assert.deepEqual(f.wall, white);
    if (f.stage === 'still') assert.equal(f.uploaded, 0);
  }
});

for (const sorted of [true, false]) test(`${sorted ? 'sorted ' : ''}circles with stroke and blur below a translucent background`, async t => {
  for (const result of await run('circles', sorted)) {
    t.diagnostic(JSON.stringify(result));
    assert.equal(result.hits, true);
    assert.ok(result.max <= 3);
    const { action, uploaded } = result;
    if (action === 'still') assert.equal(uploaded, 0);
    if (action === 'move') assert.equal(uploaded, sorted ? 32 : 12);
    if (!sorted && ['pan', 'zoom'].includes(action)) assert.equal(uploaded, 0);
  }
});

test('labels along a road match the CPU', async t => {
  for (const result of await run('roadLabels')) {
    t.diagnostic(JSON.stringify(result));
    same(result);
    assert.ok(result.quads > 20);
  }
});

test('a prepared frame changes nothing until it is presented', async t => {
  const { held, shown } = await run('delayed');
  t.diagnostic(JSON.stringify({ held, shown }));
  same(held);
  same(shown);
});

test('cancelling keeps an unrelated edit, and a rejected batch leaks nothing', async t => {
  const result = await run('cancelAndReject');
  t.diagnostic(JSON.stringify(result));
  same(result.cancelled);
  assert.match(result.message, /missing/);
  assert.equal(result.uploaded, 0);
  same(result.rejected);
});

for (const layers of ['line', 'both'] as const) test(`changes that are shown at once need no old hits (${layers})`, async t => {
  const { steps, rejected, uploaded, invalidPitch, asked } = await run('atOnce', layers);
  t.diagnostic(JSON.stringify(steps));
  for (const step of Object.values(steps)) same(step);
  assert.equal(Object.keys(steps).length, 4);
  assert.match(rejected, /missing/);
  assert.equal(uploaded, 0);
  assert.match(invalidPitch, /pitch/);
  assert.match(asked, /given up/);
});

test('a failed upload releases the rejected and queued hit indexes', async () => {
  const result = await run('failedUpload');
  assert.equal(result.failed, true);
  assert.deepEqual(result.released, [true, true]);
  assert.ok(Array.isArray(result.hits));
});

test('a pan and a turn upload no geometry', async t => {
  const result = await run('panAndTurn');
  t.diagnostic(JSON.stringify(result));
  for (const step of [result.panned, result.turned, result.returned]) {
    assert.equal(step.uploaded, 0);
    same(step);
  }
});

test('buildings that a pan or a zoom keeps look like new ones', async t => {
  for (const f of await run('heldBuildings')) {
    t.diagnostic(JSON.stringify(f));
    assert.ok(f.found > 100);
    assert.ok(f.hits <= 2, `${f.hits} of 400 hits differ`);
    assert.ok(f.pixels <= 600, `${f.pixels} pixels differ`);
    if (f.step !== 'start') assert.ok(f.uploaded < f.whole / 100, `${f.uploaded} of ${f.whole} bytes`);
  }
});

test('patterned buildings match the CPU and level terrain, and edits send only what changed', async t => {
  const states = await run('patternedBuildings');
  for (const { images, ...state } of states) {
    t.diagnostic(JSON.stringify(state));
    const { name } = state;
    assert.equal(state.skipped, '[]');
    assert.equal(state.anew, 0, 'a new renderer shows something else');
    assert.equal(state.wrong, 0, 'hits differ');
    assert.ok(state.hit > 50);
    assert.ok(state.onGround < 50, `${state.onGround} pixels differ on level terrain`);
    if (name !== 'no pattern') {
      assert.ok(state.textured > 50000, 'the pattern shows');
      assert.ok(state.compared > 150000);
      assert.ok(Math.max(state.level, state.slope) < 50, `${state.level} and ${state.slope} pixels differ from the CPU on terrain`);
    }
    assert.ok(state.wrongOnTerrain < 10, `${state.wrongOnTerrain} hits differ from the CPU on terrain`);
    // At higher zooms, a building that reaches beyond the buffer of its tiles has the seams of other tiles than on the CPU.
    // The gradient is that of plain buildings.
    if (!['a whole zoom', 'dense pixels', 'a gradient'].includes(name)) assert.ok(state.cpu < 900, `${state.cpu} pixels differ from the CPU`);
    if (['again', 'a pan', 'a translation', 'wall shade', 'walls in the dark', 'a gradient'].includes(name)) assert.equal(state.uploaded, 0);
    if (['an image', 'a height'].includes(name)) assert.ok(state.uploaded < state.whole / 5, `${state.uploaded} of ${state.whole} bytes`);
    if (['an image', 'a height', 'a missing image', 'an image again', 'a translation', 'an opacity', 'a pattern', 'walls in the dark', 'a gradient'].includes(name)) assert.ok(state.changed > 1000);
  }
});

test('the building demo changes height and opacity', async () => {
  const demo = await browser.newPage();
  demo.on('pageerror', error => errors.push(String(error)));
  demo.on('console', m => { if (m.type() === 'error') errors.push(m.text()); });
  await demo.goto(new URL('../buildings.html', page.url()).href);
  await demo.waitForFunction(() => document.querySelector('#heightValue')!.textContent === '105 m', null, { timeout: 10000 });
  const box = (await demo.locator('canvas').boundingBox())!;
  await demo.mouse.move(box.x + box.width * 323 / 512, box.y + box.height * 96 / 512);
  if (process.env.BUILDING_SCREENSHOT) await demo.locator('main').screenshot({ path: process.env.BUILDING_SCREENSHOT });
  assert.equal(await demo.textContent('#hit'), 'Building 9 · 105 m');
  await demo.locator('#lighting').press('Home');
  assert.equal(await demo.textContent('#lightingValue'), '0%');
  assert.equal(await demo.textContent('#hit'), 'Building 9 · 105 m');
  await demo.locator('#samples').selectOption('4');
  await demo.locator('#bearing').press('End');
  assert.equal(await demo.textContent('#bearingValue'), '180°');
  await demo.locator('#bearing').press('Home');
  assert.equal(await demo.textContent('#bearingValue'), '-180°');
  await demo.locator('#bearing').press('End');
  await demo.locator('#ratio').selectOption('1');
  assert.equal(await demo.locator('canvas').getAttribute('width'), '512');
  await demo.locator('#shape').selectOption('mansard');
  await demo.locator('#shadow').press('Home');
  assert.equal(await demo.textContent('#shadowValue'), '0%');
  await demo.locator('#direction').press('End');
  assert.equal(await demo.textContent('#directionValue'), '360°');
  await demo.locator('#wall').press('Home');
  assert.equal(await demo.textContent('#wallValue'), '0%');
  await demo.locator('#pitch').press('End');
  assert.equal(await demo.textContent('#pitchValue'), '60°');
  await demo.locator('#hill').press('Home');
  assert.equal(await demo.textContent('#hillValue'), '0 m');
  await demo.locator('#road').press('End');
  assert.equal(await demo.textContent('#roadValue'), '12 px');
  await demo.locator('#height').press('End');
  assert.equal(await demo.textContent('#heightValue'), '160 m');
  await demo.locator('#bearing').evaluate(e => {
    (e as HTMLInputElement).value = '0';
    e.dispatchEvent(new Event('input'));
  });
  await demo.locator('#opacity').press('Home');
  assert.equal(await demo.textContent('#hit'), 'Ground');
  await demo.close();
});

test('the demo drags a corner with the pointer', async () => {
  const demo = await browser.newPage();
  demo.on('pageerror', error => errors.push(String(error)));
  await demo.goto(new URL('.', page.url().replace('tests/', '')).href);
  await demo.waitForFunction(() => document.querySelector('output')!.value);
  const box = (await demo.locator('canvas').boundingBox())!;
  await demo.mouse.move(box.x + 327, box.y + 297);
  await demo.mouse.down();
  await demo.mouse.move(box.x + 355, box.y + 235, { steps: 5 });
  await demo.mouse.up();
  await demo.waitForFunction(() => document.querySelector('output')!.value.includes(' 336 bytes'));
  if (process.env.SCREENSHOT) await demo.screenshot({ path: process.env.SCREENSHOT });
  await demo.close();
});

test('stages of a change', async t => {
  for (const count of [1_000, 10_000, 100_000]) {
    for (const kind of ['move', 'vertex', 'pan', 'look', 'grab', 'recolor', 'palette', 'ramp', 'plain', 'hover'] as const) {
      for (const queries of kind === 'look' ? [true] : [true, false]) {
        const stages = await run('stages', count, kind, ['recolor', 'palette', 'ramp', 'plain', 'hover'].includes(kind) ? 21 : 101, queries, 'fill');
        t.diagnostic(`${count} ${kind}${queries ? '' : ' without hits'}: ${JSON.stringify(stages)}`);
      }
    }
  }
});

test('stages of a change of fills with an outline', async t => {
  for (const kind of ['move', 'vertex', 'pan', 'palette', 'ramp', 'hover'] as const) {
    for (const layers of ['fill', 'outlined'] as const) {
      const stages = await run('stages', 100_000, kind, ['move', 'vertex', 'pan'].includes(kind) ? 101 : 21, true, layers, true);
      t.diagnostic(`100000 ${layers} ${kind} at once: ${JSON.stringify(stages)}`);
    }
  }
});

test('stages of a change of dashed lines', async t => {
  for (const kind of ['move', 'vertex', 'pan', 'palette', 'ramp', 'hover', 'width', 'widths'] as const) {
    for (const layers of ['line', 'dash'] as const) {
      const stages = await run('stages', 100_000, kind, ['move', 'vertex', 'pan'].includes(kind) ? 101 : 21, true, layers, true);
      t.diagnostic(`100000 ${layers} ${kind} at once: ${JSON.stringify(stages)}`);
    }
  }
});

test('stages of a change of labels', async t => {
  for (const count of [2_000, 100_000]) {
    for (const kind of ['still', 'pan', 'drag', 'zoom', 'color', 'opacity', 'move', 'rename'] as const) {
      const stages = await run('labelStages', count, kind, count > 10_000 ? 21 : 51);
      t.diagnostic(`${count} ${kind}: ${JSON.stringify(stages)}`);
    }
  }
  for (const kind of ['still', 'drag', 'zoom', 'move'] as const) {
    t.diagnostic(`100000 ${kind} in 1440 × 900: ${JSON.stringify(await run('labelStages', 100_000, kind, 21, true))}`);
  }
});

test('stages of a change of circles', async t => {
  for (const count of [2_000, 100_000]) {
    for (const kind of ['still', 'pan', 'drag', 'zoom', 'move', 'color', 'size', 'hover'] as const) {
      const stages = await run('circleStages', count, kind, count > 10_000 ? 21 : 51);
      t.diagnostic(`${count} ${kind}: ${JSON.stringify(stages)}`);
    }
  }
});

const LINE_CHANGES = ['move', 'vertex', 'pan', 'look', 'grab', 'hover', 'recolor', 'palette', 'ramp', 'width', 'widths', 'apart'] as const;
for (const layers of ['line', 'both'] as const) test(`stages of a change of lines (${layers})`, async t => {
  for (const kind of LINE_CHANGES) {
    const repeats = ['move', 'vertex', 'pan'].includes(kind) ? 101 : 21;
    const stages = await run('stages', 100_000, kind, repeats, true, layers);
    t.diagnostic(`100000 ${kind}: ${JSON.stringify(stages)}`);
  }
  for (const kind of ['move', 'grab', 'width', 'widths'] as const) {
    t.diagnostic(`100000 ${kind} at once: ${JSON.stringify(await run('stages', 100_000, kind, 21, true, layers, true))}`);
  }
  for (const kind of ['width', 'widths'] as const) {
    t.diagnostic(`100000 ${kind} without hits: ${JSON.stringify(await run('stages', 100_000, kind, 21, false, layers))}`);
  }
});

test('no errors were reported', () => assert.deepEqual(errors, []));

for (const kind of ['building', 'circle', 'bridge'] as const) test(`pitched globe terrain moves ${kind}s and hits together on CPU and WebGPU`, async t => {
  const states = await run('globeGrid', kind);
  for (const state of states) t.diagnostic(JSON.stringify(state));
  for (const { y, gpu, left, right, skipped } of states) {
    assert.deepEqual(skipped, []);
    assert.ok(y > 0 && Math.abs(y - gpu) <= 2);
    assert.deepEqual(left, [7]);
    assert.deepEqual(right, left);
  }
  for (const zoom of [11, 11.4]) {
    const [level, peak, restored] = states.filter(s => s.zoom === zoom);
    assert.ok(peak!.y + 8 < level!.y);
    assert.deepEqual(restored, level);
  }
});

for (const kind of ['label', 'icon', 'circle'] as const) test(`upright terrain ${kind}s move with the ground on CPU and WebGPU`, async t => {
  const states = await run('uprightTerrain', kind);
  for (const state of states) {
    t.diagnostic(JSON.stringify(state));
    const { left, right, skipped, cpu, gpu } = state;
    assert.deepEqual(skipped, []);
    assert.ok(left.height > 12 && Math.abs(left.height - right.height) <= 2);
    if (kind === 'circle') assert.ok(Math.abs(left.height - 20) <= 1);
    assert.ok(Math.abs(left.y - right.y) <= 2);
    assert.deepEqual(cpu, [7]);
    assert.deepEqual(gpu, cpu);
  }
  for (const name of ['mercator', 'globe', 'geographic', 'equalEarth']) {
    const [level, peak, restored] = states.filter(s => s.projection === name);
    assert.ok(peak!.left.y + 8 < level!.left.y);
    assert.deepEqual(restored, level);
  }
});

test('projected layers without terrain keep heights in both CPU frame methods', async () => {
  for (const state of await run('projectedWithoutTerrain')) {
    assert.deepEqual(state.gpuHits, [42], JSON.stringify(state));
    assert.deepEqual(state.hits, state.gpuHits, JSON.stringify(state));
    assert.equal(state.alpha, 255, JSON.stringify(state));
  }
});

test('projected layers respect absolute and ground heights on an Equal Earth style DEM', async () => {
  for (const { lift, absolute, relative, underground, skipped } of await run('projectedHeights')) {
    assert.deepEqual(skipped, []);
    for (const p of relative) assert.deepEqual(p, { red: true, hits: [2] });
    for (const p of underground) assert.deepEqual(p, { red: false, hits: [] });
    for (const p of absolute) assert.deepEqual(p, lift === 1 ? { red: true, hits: [1] } : { red: false, hits: [] });
  }
});

test('projected layers share depth and hits across elevated lines, buildings and terrain', async t => {
  const states = await run('drape', false, true);
  for (const state of states) t.diagnostic(JSON.stringify(state));
  for (const { stage, skipped, road, north, seam, tower, bridge, wall } of states) {
    assert.deepEqual(skipped, []);
    if (stage === 'flat' || stage === 'reset') continue;
    if (stage === 'ridge') {
      for (const p of [tower, road, bridge]) {
        assert.deepEqual(p.hits, []);
        assert.deepEqual(p.color, [202, 219, 184, 255]);
      }
      continue;
    }
    const street = stage === 'slope' || stage === 'still' ? north : road;
    assert.deepEqual(street.hits, [2, 1]);
    assert.deepEqual(street.color, [255, 0, ['paint', 'retina'].includes(stage) ? 255 : 0, 255]);
    if (street === road) assert.deepEqual(seam, street);
    assert.deepEqual(bridge.color, [0, 255, 255, 255]);
    assert.equal(bridge.hits[0], 4);
    for (const p of [tower, wall]) {
      assert.equal(p.hits[0], 3);
      assert.ok(p.color[2]! > p.color[0]!);
    }
  }
});

test('projected layers sample imagery and elevation across the globe transition and back to Mercator', async t => {
  const frames = await run('projectedPictures');
  for (const f of frames) t.diagnostic(JSON.stringify(f));
  for (const f of frames) {
    assert.deepEqual(f.skipped, []);
    assert.ok(f.hits);
    assert.ok(f.shown > 5000);
    assert.ok(f.far < 40);
  }
});

test('projected layers keep their widths, label placement and hits across camera changes', async t => {
  const results = await run('projectedLayers');
  for (const frame of results) t.diagnostic(JSON.stringify(frame));
  for (const f of results) {
    assert.deepEqual(f.skipped, []);
    const scale = f.stage === 'rotated' || f.stage === 'rotatedPitch' ? 4 : 1;
    assert.equal(f.length, 384 * 192 * 4 * scale);
    // Globe cells approximate curved edges. Require the same accuracy again
    // after leaving the explicit CRS, and keep the tighter planar budget.
    if (f.stage === 'globe' || f.stage === 'return') {
      assert.ok(f.far < 40 && f.changed < 0.005 * f.length / 4);
    } else assert.ok(f.changed < 40 * scale);
    assert.ok(f.circle > 240 * scale && f.circle < 330 * scale);
    assert.ok(f.road > 400 && f.fill > 1000 && f.text > 10);
    for (const [cpu, gpu] of f.hits) assert.deepEqual(gpu, cpu);
    // The road at latitude 54 moves from y=115 to y=106 at 60 degrees.
    if (f.stage === 'pitched') {
      assert.deepEqual(f.hits[1]![1], [3, 2]);
      assert.deepEqual(f.hits[4]![1], []);
    }
    if (f.stage === 'geographic' || f.stage === 'level') assert.deepEqual(f.hits[4]![1], [2]);
  }
});
