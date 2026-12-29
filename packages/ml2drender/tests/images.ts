import assert from 'node:assert/strict';
import type { InitOptions, MapImage, MapSession, MapSnapshot, SnapshotOptions, StyleSpecification, View } from '../src/index.ts';
import { symbolResources } from './symbol-resources.ts';

const view: View = { center: [0, 0], width: 32, height: 32, zoom: 3 };
const style: StyleSpecification = {
  version: 8,
  sources: { p: { type: 'geojson', data: {
    type: 'Feature', id: 1, properties: { icon: 'square' }, geometry: { type: 'Point', coordinates: [0, 0] },
  } } },
  layers: [{ type: 'symbol', source: 'p', id: 'label',
    layout: { 'icon-image': ['coalesce', ['image', ['get', 'icon']], ['image', 'fallback']] },
    paint: { 'icon-color': 'lime' },
  }],
};
const red = [255, 0, 0, 255], blue = [0, 0, 255, 255], green = [0, 255, 0, 255], empty = [0, 0, 0, 0];
const square = (color: number[]) => ({ width: 8, height: 8, data: Uint8ClampedArray.from(Array(64).fill(color).flat()) });

async function check(session: MapSession, color: number[], edge = color) {
  const frame = await session.render();
  assert.ok(frame && session.present(frame, () => {}));
  const pixel = (x: number) => [...frame.image.data.subarray((16 * 32 + x) * 4, (16 * 32 + x + 1) * 4)];
  assert.deepEqual(pixel(16), color);
  assert.deepEqual(pixel(13), edge);
  const hits = session.presented.getSnapshot()!.queryRenderedFeatures([16, 16]).features;
  assert.equal(hits.length, color === empty ? 0 : 1);
}

export async function checkImages(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const load = await symbolResources(create());
  const fallback = { data: await load('sheet.png') };
  const bad = { data: new Uint8Array([1, 2, 3]) };
  for (const ttlMs of [Infinity, 0]) {
    const session = create({ queryable: true, cache: { ttlMs }, loadResource: load });
    const apply = async (images?: MapSnapshot['images'], base = style) => {
      assert.equal((await session.submit({ style: base, view, images })).status, 'applied');
    };
    await apply();
    await check(session, empty);
    await apply({ fallback });
    await check(session, red);

    // Capture before publication, including Buffer views that alias a larger allocation.
    const buffer = Buffer.alloc(258).subarray(1, 257);
    buffer.set(square(blue).data);
    const input = { style, view, images: { fallback, square: { width: 8, height: 8, data: buffer } } };
    const first = session.submit(input);
    assert.equal(session.submit(structuredClone(input)), first);
    buffer.fill(0);
    assert.equal((await first).status, 'applied');
    await check(session, blue);
    const pin = square(blue);
    assert.equal((await session.submit({ style, view, images: { square: pin, fallback } })).status, 'unchanged');
    pin.data.set(square(green).data);
    await apply({ fallback, square: pin });
    await check(session, green);
    await apply({ fallback, square: { ...pin, pixelRatio: 2 } });
    await check(session, green, empty);
    await apply({ fallback, square: { ...square(blue), sdf: true } });
    await check(session, green);

    const shown = session.presented.getSnapshot();
    for (const images of [
      { square: square(red), invalid: bad }, { square: { ...pin, width: 9 } }, { square: { ...pin, pixelRatio: 0 } },
      { '': pin },
    ] as Record<string, MapImage>[]) {
      const result = await session.submit({ style, view, images });
      assert.equal(result.status, 'rejected');
      assert.equal(result.diagnostics[0].path, 'images');
    }
    // Reject a combined style and image update without touching the current renderer.
    const blank: StyleSpecification = { ...style, layers: [] };
    assert.equal((await session.submit({ style: blank, view, images: { square: bad } })).status, 'rejected');
    assert.equal(session.presented.getSnapshot(), shown);
    await check(session, green);
    await apply({ fallback });
    await check(session, red);
    await apply();
    await check(session, empty);

    // Stage a membership change together with image decoding. Rejecting
    // either part must leave the displayed scoped symbol and its hit intact.
    const base: StyleSpecification = { version: 8, layers: [], sources: {} };
    const overlay = { scope: 'pins', style };
    const mounted = { style: base, view, overlays: [overlay], images: { square: square(blue) } };
    await apply(undefined, base);
    assert.equal((await session.submit(mounted)).status, 'applied');
    await check(session, blue);
    const prior = session.presented.getSnapshot();
    const invalid = await session.submit({ style: base, view, images: { square: bad } });
    assert.equal(invalid.status, 'rejected');
    assert.equal(invalid.diagnostics[0].path, 'images');
    assert.equal(session.presented.getSnapshot(), prior);
    await check(session, blue);
    await apply(mounted.images, base);
    await check(session, empty);
    assert.equal((await session.submit(mounted)).status, 'applied');
    await check(session, blue);

    const sheet = { ...style, sprite: 'sheet' };
    await apply(undefined, sheet);
    await check(session, red);
    await apply({ square: square(blue) }, sheet);
    await check(session, blue);
    const other = { ...sheet, sprite: 'other' };
    await apply({ square: square(blue) }, other);
    await check(session, blue);
    await apply({}, other);
    await check(session, red);
    session.dispose();
  }

  // A request started by style A can finish after style B and its new override are visible.
  let begin!: () => void, release!: () => void;
  const started = new Promise<void>(resolve => { begin = resolve; });
  const delayed = new Promise<void>(resolve => { release = resolve; });
  const map = create({ queryable: true, loadResource: async url => {
    if (url === 'old.png') { begin(); await delayed; }
    return load(url);
  } });
  await map.submit({ view, style: { ...style, sprite: 'old' }, images: { square: square(red) } });
  const stale = map.render();
  await started;
  const next = { view, style: { ...style, sprite: 'new' }, images: { square: square(blue) } };
  assert.equal((await map.submit(next)).status, 'applied');
  await check(map, blue);
  release();
  assert.equal(await stale, undefined);
  await check(map, blue);
  map.dispose();
  console.log('ok: runtime images, computed fallbacks, rollback, TTL replay and late sprite responses');
}
