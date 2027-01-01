import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification, type View } from '@ml2drender/wasm';
import { ContinuousRenderer } from '../../../packages/ml2drender/internal/continuous.ts';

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
    const r = await ContinuousRenderer.init(style, { wasm, loadResource, symbolFadeDuration: 200 });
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
    const live = await ContinuousRenderer.init(style, { wasm, loadResource, onInvalidate: () => wake.resolve() });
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

test('crossfading identical SDF artwork preserves the fill and halo', async t => {
  let time = 0;
  t.mock.method(performance, 'now', () => time);
  const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
  const view: View = { center: [1, 1], width: 128, height: 128, zoom: 4 };
  const sprite = await MapRenderer.init({version: 8, sources: {}, layers: [
    {id: 'bg', type: 'background', paint: {'background-color': 'white'}},
  ]}, {wasm});
  const png = await (await sprite.renderView({...view, width: 16, height: 16})).toPng();
  const rect = {x: 0, y: 0, width: 16, height: 16, pixelRatio: 1, sdf: true};
  const metadata = new TextEncoder().encode(JSON.stringify({a: rect, b: rect}));
  // Give A and B the same distance field with both edge and interior samples.
  const row = [128, 180, 210, 255, 255, 255, 255, 210, 180, 128];
  const glyph = (id: number) => [8, id, 18, 100, ...Array(10).fill(row).flat(), 24, 4, 32, 4, 48, 16, 56, 8];
  const stack = [65, 66].map(glyph).flatMap(bytes => [26, bytes.length, ...bytes]);
  const font = new Uint8Array([10, (stack.length & 127) | 128, stack.length >> 7, ...stack]);
  const loadResource = async (url: string) => url.endsWith('.png') ? png : url.endsWith('.json') ? metadata : font;

  const upright = new Map<number, Uint8ClampedArray>();
  for (const [text, angle] of [[false, 0], [true, 0], [true, 37]] as const) {
    for (const halo of [0, 1, 2]) {
      const style: StyleSpecification = {
        version: 8, sprite: 'local://sprite', glyphs: 'local://glyphs/{fontstack}/{range}.pbf',
        sources: {p: {type: 'geojson', data: {type: 'Point', coordinates: view.center}}},
        layers: [{id: 'switch', source: 'p', type: 'symbol',
          layout: text ? {'text-field': ['step', ['zoom'], 'AA', 4, 'BB'], 'text-font': ['Test'], 'text-size': 24, 'text-rotate': angle}
            : {'icon-image': ['step', ['zoom'], 'a', 4, 'b']},
          paint: text ? {'text-halo-width': halo, 'text-halo-color': 'red'}
            : {'icon-halo-width': halo, 'icon-halo-color': 'red'},
        }],
      };
      const r = await ContinuousRenderer.init(style, {wasm, loadResource, symbolFadeDuration: 200});
      await r.renderView({...view, zoom: 3.9999});
      const start = (await r.renderView(view)).data;
      assert.ok(r.isFading);
      assert.ok(start.some((v, i) => i % 4 === 3 && v === 255));
      if (text && !angle) upright.set(halo, start);
      if (angle) assert.notDeepEqual(start, upright.get(halo), 'rotation must change the rendered glyphs');
      if (text && halo > 0) assert.ok(start.some((v, i) => i % 4 === 0 && v > 0), 'red halo visible');
      const began = time;
      for (const elapsed of [16, 50, 100, 150, 184, 200]) {
        time = began + elapsed;
        const pixels = (await r.renderView(view)).data;
        assert.equal(r.isFading, elapsed < 200);
        const delta = pixels.reduce((d, v, i) => Math.max(d, Math.abs(v - start[i])), 0);
        assert.ok(delta <= 1, `text=${text} angle=${angle} halo=${halo} after ${elapsed} ms: largest channel change ${delta}`);
      }
      assert.equal(r.isFading, false);
    }
  }
});
