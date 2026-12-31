import assert from 'node:assert/strict';
import type { InitOptions, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification, View } from '../src/index.ts';

const view: View = { center: [0, 0], width: 16, height: 16, zoom: 2 };
const at = (lng: number): View => ({ ...view, center: [lng, 0] });
const style = (color: string): StyleSpecification => ({
  version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': color } }],
});
const overlay = (color: string) => ({
  scope: 'top', style: { sources: {}, layers: [{ id: 'bg', type: 'background' as const, paint: { 'background-color': color } }] },
});

async function shown(session: MapSession) {
  const frame = (await session.render())!;
  return { color: [...frame.image.data.subarray(0, 3)], lng: frame.view.center[0] };
}

/** `submitView` keeps the latest valid declaration without reading it again. */
export async function checkSubmitView(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const session = create();
  const early = await session.submitView(view);
  assert.equal(early.status, 'rejected');

  // Neither the pending nor the applied declaration is read again.
  let reads = 0;
  const watched = style('#ff0000');
  const sources = watched.sources;
  Object.defineProperty(watched, 'sources', { enumerable: true, get() { reads++; return sources; } });
  const first = session.submit({ style: watched, view });
  const before = reads;
  assert.ok(before > 0);
  const moved = session.submitView(at(1));
  assert.equal((await first).status, 'superseded');
  assert.equal((await moved).status, 'applied');
  assert.deepEqual(await shown(session), { color: [255, 0, 0], lng: 1 });
  assert.equal((await session.submitView(at(2))).status, 'applied');
  assert.equal((await session.submitView(at(2))).status, 'unchanged');
  assert.equal(reads, before);

  // A rejected view leaves the last one, and the usual checks and diagnostics apply.
  const bad = await session.submitView({ ...view, zoom: NaN });
  assert.ok(bad.status === 'rejected' && bad.diagnostics[0]!.path === 'view');
  const pitched = await session.submitView({ ...at(2), pitch: 30 } as View);
  assert.ok(pitched.status === 'applied' && pitched.diagnostics[0]!.code === 'unsupported');
  assert.deepEqual(await shown(session), { color: [255, 0, 0], lng: 2 });

  // Returning to the applied view while a move is pending cancels the move.
  await session.submitView(at(2));
  const results = await Promise.all([session.submitView(at(3)), session.submitView(at(2))]);
  assert.deepEqual(results.map(r => r.status), ['superseded', 'unchanged']);

  // A declaration rejected at once is skipped, so the camera keeps moving over the valid one.
  const broken = { style: { version: 8 } as unknown as StyleSpecification, view } satisfies MapSnapshot;
  assert.equal((await session.submit(broken)).status, 'rejected');
  assert.equal((await session.submitView(at(4))).status, 'applied');
  assert.deepEqual(await shown(session), { color: [255, 0, 0], lng: 4 });
  session.dispose();
  assert.equal((await session.submitView(view)).status, 'disposed');

  // An overlay kept from an earlier submission stays, and its error is reported as if submitted again.
  const retaining = create({ overlayErrorPolicy: 'retain-last-valid' });
  await retaining.submit({ style: style('#ff0000'), view, overlays: [overlay('#00ff00')] });
  const invalid = { style: style('#ff0000'), overlays: [overlay('not a color')] };
  const failed = await retaining.submit({ ...invalid, view: at(1) });
  const again = await retaining.submitView(at(2));
  const same = await retaining.submit({ ...invalid, view: at(3) });
  for (const outcome of [failed, again, same]) {
    assert.equal(outcome.status, 'applied');
    assert.ok('diagnostics' in outcome);
    assert.deepEqual(outcome.diagnostics.map(d => d.recovery), ['retained']);
  }
  assert.deepEqual(await shown(retaining), { color: [0, 255, 0], lng: 3 });
  // The move did not turn the retained overlay into the declared one.
  await retaining.submitView(at(4));
  assert.equal((await retaining.submit({ style: style('#ff0000'), view: at(4), overlays: [overlay('#00ff00')] })).status, 'unchanged');
  retaining.dispose();

  // Runtime images belong to the declaration too.
  const iconic = create();
  const data = new Uint8Array(8 * 8 * 4).fill(255);
  const pattern: StyleSpecification = { version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-pattern': 'white' } }] };
  await iconic.submit({ style: pattern, view, images: { white: { width: 8, height: 8, data } } });
  assert.deepEqual((await shown(iconic)).color, [255, 255, 255]);
  await iconic.submitView(at(1));
  assert.deepEqual(await shown(iconic), { color: [255, 255, 255], lng: 1 });
  iconic.dispose();
  console.log('ok: a view alone moves the latest declaration');
}
