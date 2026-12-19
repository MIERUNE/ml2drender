import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification, type View } from '@ml2drender/wasm';

test('animated views fade individual icons and labels, reverse smoothly, then match static rendering', async t => {
  let time = 0;
  t.mock.method(performance, 'now', () => time);
  const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
  const view: View = { center: [1, 1], width: 128, height: 128, zoom: 4 };
  const sprite = await MapRenderer.init({ version: 8, sources: {}, layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': 'red' } },
  ] }, { wasm });
  const png = await (await sprite.renderView({ ...view, width: 12, height: 12 })).toPng();
  const glyph = [8, 65, 18, 100, ...Array(100).fill(255), 24, 4, 32, 4, 48, 16, 56, 8];
  const loadResource = async (url: string) => {
    if (url.endsWith('.png')) return png;
    if (url.endsWith('.json')) return new TextEncoder().encode(JSON.stringify({ dot: { x: 0, y: 0, width: 12, height: 12, pixelRatio: 1 } }));
    return new Uint8Array([10, glyph.length + 2, 26, glyph.length, ...glyph]);
  };
  for (const icon of [false, true]) {
    const style: StyleSpecification = {
      version: 8, sprite: 'local://sprite', glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
      sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: view.center } } },
      layers: [{ id: 'label', type: 'symbol', source: 'p', minzoom: 4,
        layout: icon ? { 'icon-image': 'dot' } : { 'text-field': 'A', 'text-font': ['Test'], 'text-size': 24 } }],
    };
    const r = await MapRenderer.init(style, { wasm, loadResource, symbolFadeDuration: 200 });
    const still = await MapRenderer.init(style, { wasm, loadResource });
    const frame = async (zoom: number, at: number) => {
      time = at;
      const { data } = await r.renderView({ ...view, zoom });
      return data;
    };
    const peak = (data: Uint8ClampedArray) => Math.max(...data.filter((_, i) => i % 4 === 3));
    const full = (await still.renderView(view)).data;
    assert.equal(peak(full), 255);
    // A bucket built before sprite/glyph delivery must not hide later labels.
    let wake = Promise.withResolvers<void>();
    const live = await MapRenderer.init(style, { wasm, loadResource, onInvalidate: () => wake.resolve() });
    const partial = await live.renderView(view);
    assert.equal(peak(partial.data), 0);
    assert.equal(live.isLoading, true);
    for (let round = 0; round < 4 && live.isLoading; round++) {
      await wake.promise;
      wake = Promise.withResolvers<void>();
      const image = await live.renderView(view);
      if (!live.isLoading) assert.deepEqual(image.data, full);
    }
    assert.equal(live.isLoading, false);
    assert.deepEqual(await frame(4, 0), full);
    assert.equal(r.isFading, false);
    assert.equal(peak(await frame(3.9, 20)), 255);
    assert.equal(r.isFading, true);
    const half = peak(await frame(3.9, 120));
    assert.ok(Math.abs(half - 128) <= 1);
    assert.equal(peak(await frame(4, 120)), half);
    assert.deepEqual(await frame(4, 240), full);
    assert.equal(r.isFading, false);
    await frame(3.9, 300);
    assert.equal(peak(await frame(3.9, 520)), 0);
    assert.equal(r.isFading, false);
    assert.equal(peak(await frame(4, 600)), 0);
    assert.equal(r.isFading, true);
    // Keep the same visible instance across frames while fading in.
    for (const elapsed of [50, 100, 150]) {
      assert.ok(Math.abs(peak(await frame(4, 600 + elapsed)) - 255 * elapsed / 200) <= 1);
      assert.equal(r.isFading, true);
    }
    assert.deepEqual(await frame(4, 820), full);
    assert.equal(r.isFading, false);
  }
});
