import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { MapRenderer, type StyleSpecification } from '@ml2drender/wasm';
import { ContinuousRenderer } from '../../../packages/ml2drender/internal/continuous.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const style: StyleSpecification = {
  version: 8, sources: { r: { type: 'raster', tileSize: 512, tiles: ['local://{z}/{x}/{y}'] } },
  layers: [{ id: 'r', type: 'raster', source: 'r', paint: { 'raster-fade-duration': 0 } }],
};
const view = { width: 128, height: 128, center: [-90, 60] as [number, number], zoom: 1 };

test('pending views reuse cached parents and children, then converge without extra requests', async () => {
  const solid = await MapRenderer.init({ version: 8, sources: {}, layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': 'red' } },
  ] }, { wasm });
  const png = await (await solid.renderView(view)).toPng();
  for (const zoom of [0, 1]) {
    let requests = 0;
    let ready = Promise.withResolvers<void>();
    let resource = Promise.withResolvers<Uint8Array<ArrayBuffer> | null>();
    const r = await ContinuousRenderer.init(style, {
      wasm, onInvalidate: () => ready.resolve(),
      loadResource: () => { requests++; return resource.promise; },
    });
    const frame = async (z: number) => (await r.renderView({ ...view, zoom: z })).data;
    assert.ok((await frame(zoom)).every(b => !b));
    assert.equal(r.isLoading, true);
    resource.resolve(png);
    await ready.promise;
    const red = await frame(zoom);
    assert.equal(red[0], 255);
    assert.equal(r.isLoading, false);
    ready = Promise.withResolvers<void>();
    resource = Promise.withResolvers<Uint8Array<ArrayBuffer> | null>();
    assert.deepEqual(await frame(1 - zoom), red);
    assert.deepEqual(await frame(1 - zoom), red);
    assert.equal(r.isLoading, true);
    assert.equal(requests, 2);
    resource.resolve(null);
    await ready.promise;
    const final = await frame(1 - zoom);
    assert.equal(r.isLoading, false);
    // A failed raster child keeps its ancestor. A missing root has no ancestor.
    assert.equal(final[0], zoom === 0 ? 255 : 0);
  }
});

for (const handled of [true, false]) {
  test(`failed background loads are retried with growing delays ${handled ? 'after onError' : 'after rejecting a view'}`, async t => {
    t.mock.timers.enable({ apis: ['setTimeout'] });
    const turn = () => new Promise(resolve => setImmediate(resolve));
    let time = 0, requests = 0, dirty = false, online = false;
    const errors: unknown[] = [];
    const r = await ContinuousRenderer.init(style, {
      wasm, cache: { clock: () => time }, onInvalidate: () => { dirty = true; },
      onError: handled ? error => errors.push(error) : undefined,
      loadResource: async () => { requests++; if (!online) throw new Error('offline'); return null; },
    });
    // A host that draws whenever it is told to, as a map does.
    const settle = async () => {
      for (let i = 0; i < 20; i++) {
        await turn();
        if (!dirty) continue;
        dirty = false;
        await r.renderView(view).catch(error => { assert.ok(!handled); errors.push(error); });
      }
      assert.equal(dirty, false, 'redraws must stop until the next retry');
    };
    const advance = async (ms: number) => { time += ms; t.mock.timers.tick(ms); await settle(); };
    try {
      await r.renderView(view);
      await settle();
      assert.equal(requests, 1);
      // Nothing but the renderer asks for these redraws.
      for (const [wait, total] of [[999, 1], [1, 2], [1999, 2], [1, 3], [3999, 3]]) {
        await advance(wait);
        assert.equal(requests, total, `at ${time}`);
      }
      assert.equal(errors.length, 3);
      assert.match(String(errors[0]), /offline/);
      assert.equal(r.isLoading, true);
      online = true;
      await advance(1);
      // The tile is missing, so its parent is requested too.
      assert.equal(requests, 5);
      assert.equal(r.isLoading, false);
      await advance(60_000);
      assert.equal(requests, 5);
    } finally {
      r.dispose();
    }
  });
}

test('child raster tiles crossfade over cached parents independently of symbolFadeDuration', async t => {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const solidPng = async (color: string) => {
    const r = await MapRenderer.init({ version: 8, sources: {}, layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': color } },
    ] }, { wasm });
    return (await r.renderView({ ...view, width: 16, height: 16 })).toPng();
  };
  const red = await solidPng('red');
  const blue = await solidPng('blue');

  for (const [duration, symbolFadeDuration] of [[300, 0], [300, 180], [0, 180]] as const) {
    let gate = Promise.withResolvers<void>();
    let wake = Promise.withResolvers<void>();
    const fadeStyle: StyleSpecification = {
      version: 8,
      sources: { r: { type: 'raster', tileSize: 512, maxzoom: 1, tiles: ['local://{z}/{x}/{y}'] } },
      layers: [{ id: 'r', type: 'raster', source: 'r', paint: { 'raster-fade-duration': duration } }],
    };
    const r = await ContinuousRenderer.init(fadeStyle, {
      wasm,
      symbolFadeDuration,
      onInvalidate: () => wake.resolve(),
      loadResource: async (url) => {
        if (url.endsWith('/0/0/0')) return red;
        await gate.promise;
        return blue;
      },
    });
    const pixel = async (zoom: number) => {
      const { data } = await r.renderView({ ...view, zoom });
      const i = (64 * 128 + 64) * 4;
      return [data[i], data[i + 1], data[i + 2], data[i + 3]];
    };

    now = 0;
    await pixel(0);
    await wake.promise;
    wake = Promise.withResolvers<void>();
    assert.deepEqual(await pixel(0), [255, 0, 0, 255]);
    assert.equal(r.isFading, false);

    now = 500;
    assert.deepEqual(await pixel(1), [255, 0, 0, 255]);
    assert.equal(r.isLoading, true);
    assert.equal(r.isFading, false);

    gate.resolve();
    await wake.promise;
    const expected: [number, number[], boolean][] = duration === 0
      ? [[0, [0, 0, 255, 255], false]]
      : [
          [0, [255, 0, 0, 255], true],
          [75, [191, 0, 64, 255], true],
          [150, [128, 0, 128, 255], true],
          [225, [64, 0, 191, 255], true],
          [301, [0, 0, 255, 255], false],
        ];
    for (const [dt, want, wantFading] of expected) {
      now = 500 + dt;
      const got = await pixel(1);
      assert.equal(r.isFading, wantFading, `duration=${duration} symbolFade=${symbolFadeDuration} dt=${dt}`);
      for (let ch = 0; ch < 4; ch++) {
        assert.ok(Math.abs(got[ch] - want[ch]) <= 1, `duration=${duration} symbolFade=${symbolFadeDuration} dt=${dt}: got=${got} want=${want}`);
      }
    }
  }
});
