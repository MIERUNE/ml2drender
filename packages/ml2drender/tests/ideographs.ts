// Ideographs drawn by the host. Node has no canvas, so a stand-in fills boxes.
// Run: node tests/ideographs.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { createCache, createMapSession, type InitOptions, MapRenderer, type SessionOptions, type StyleSpecification } from '../src/index.ts';
import { ContinuousRenderer } from '../internal/continuous.ts';
import { cssFont, Ideographs } from '../src/ideographs.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));

let drawn: string[] = [];
class Canvas {
  getContext() {
    return {
      font: '',
      clearRect() {},
      measureText: () => ({
        width: 48, actualBoundingBoxAscent: 40, actualBoundingBoxDescent: 2, actualBoundingBoxLeft: 0, actualBoundingBoxRight: 44,
      }),
      fillText(text: string) { drawn.push(text); },
      getImageData: (_x: number, _y: number, w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4).fill(255) }),
    };
  }
}
const withCanvas = async (canvas: unknown, run: () => Promise<void>) => {
  const before = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
  Object.defineProperty(globalThis, 'OffscreenCanvas', { value: canvas, configurable: true });
  drawn = [];
  try {
    await run();
  } finally {
    if (before) Object.defineProperty(globalThis, 'OffscreenCanvas', before);
    else Reflect.deleteProperty(globalThis, 'OffscreenCanvas');
  }
};

const style = (text: string, font: string): StyleSpecification => ({
  version: 8,
  glyphs: '{fontstack}/{range}.pbf',
  sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
  layers: [{ id: 'l', type: 'symbol', source: 'p', layout: { 'text-field': text, 'text-font': [font] } }],
});
const render = async (text: string, font: string, options: InitOptions = {}) => {
  const urls: string[] = [];
  const renderer = await MapRenderer.init(style(text, font), {
    wasm, localIdeographFontFamily: 'sans-serif', loadResource: async url => { urls.push(url); return null; }, ...options,
  });
  try {
    const { data } = await renderer.renderTile({ z: 0, x: 0, y: 0 });
    return { urls, ink: data.some(v => v !== 0) };
  } finally {
    renderer.dispose();
  }
};

test('ideographs are drawn once and other characters are downloaded', () => withCanvas(Canvas, async () => {
  for (const options of [{}, { cache: { ttlMs: 0 } }, { overlapGlyphs: true }, { cache: { ttlMs: 0, shared: createCache() } }]) {
    assert.deepEqual(await render('A漢字', 'Once', options), { urls: ['Once/0-255.pbf'], ink: true });
  }
  assert.deepEqual(drawn.sort(), ['字', '漢'].sort());
}));

test('a custom loader only receives the remaining characters', () => withCanvas(Canvas, async () => {
  const asked: unknown[] = [];
  await render('Aかな', 'Loader', { loadGlyphs: async requests => { asked.push(...requests); return requests.map(() => null); } });
  assert.deepEqual(asked, [{ font: 'Loader', codepoints: [65] }]);
}));

test('without the option or a canvas, ideographs are downloaded', async () => {
  const all = ['Off/0-255.pbf', 'Off/12288-12543.pbf'];
  await withCanvas(Canvas, async () => {
    for (const family of [undefined, false] as const) {
      assert.deepEqual((await render('Aか', 'Off', { localIdeographFontFamily: family })).urls.sort(), all);
    }
    assert.equal(drawn.length, 0);
    await assert.rejects(render('か', 'Off', { localIdeographFontFamily: ' ' }), TypeError);
  });
  await withCanvas(undefined, async () => assert.deepEqual((await render('Aか', 'Off')).urls.sort(), all));
  await withCanvas(class { getContext() { return null; } }, async () => assert.deepEqual((await render('Aか', 'Off')).urls.sort(), all));
});

test('progressive views draw ideographs before downloads finish', () => withCanvas(Canvas, async () => {
  const renderer = await ContinuousRenderer.init(style('か', 'Live'), {
    wasm, localIdeographFontFamily: 'sans-serif', onInvalidate() {}, loadResource: async () => assert.fail('no download expected'),
  });
  const { data } = await renderer.renderView({ center: [0, 0], zoom: 0, width: 64, height: 64 });
  assert.ok(data.some(v => v !== 0));
  assert.equal(renderer.isLoading, false);
  renderer.dispose();
}));

test('sessions draw ideographs by default unless the host supplies glyphs', () => withCanvas(Canvas, async () => {
  const download = async (font: string, options: SessionOptions = {}) => {
    const asked: unknown[] = [];
    const session = createMapSession({
      wasm, progressive: false, loadResource: async url => { asked.push(url); return null; }, ...options,
      ...(options.loadGlyphs && { loadGlyphs: async requests => { asked.push(...requests.flatMap(r => r.codepoints)); return requests.map(() => null); } }),
    });
    try {
      await session.submit({ style: style('か', font), view: { center: [0, 0], zoom: 0, width: 64, height: 64 } });
      await session.render();
      return asked;
    } finally {
      session.dispose();
    }
  };
  const loadGlyphs: SessionOptions['loadGlyphs'] = async () => [];
  assert.deepEqual(await download('Session'), []);
  assert.deepEqual(await download('Session', { localIdeographFontFamily: undefined }), []);
  assert.deepEqual(await download('Session', { localIdeographFontFamily: false }), ['Session/12288-12543.pbf']);
  assert.deepEqual(await download('Session', { loadGlyphs }), ['か'.codePointAt(0)]);
  assert.deepEqual(await download('Session', { loadGlyphs, localIdeographFontFamily: 'serif' }), []);
}));

test('fonts follow the names in the stack as in GL JS', () => {
  assert.deepEqual(cssFont('Noto Sans Bold Italic,Other', 'serif'),
    { fontFamily: '"Noto Sans Bold Italic","Other",serif', fontWeight: '700', fontStyle: 'italic' });
  assert.deepEqual(cssFont('Extra Light "x"', 'sans-serif'),
    { fontFamily: '"Extra Light \\"x\\"",sans-serif', fontWeight: '300', fontStyle: 'normal' });
  assert.equal(cssFont('Noto Sans Extra Bold', 'serif').fontWeight, '800');
});

test('the glyphs kept are bounded and the least recently used go first', () => {
  let draws = 0;
  const glyphs = new Ideographs(() => ({
    draw: () => (draws++, { data: new Uint8ClampedArray(144), width: 12, height: 12, glyphWidth: 0, glyphHeight: 0, glyphTop: 0, glyphLeft: 0, glyphAdvance: 48 }),
  }));
  glyphs.draw('f', { family: 'x' }, [1]);
  glyphs.draw('f', { family: 'x' }, Array.from({ length: 4095 }, (_, i) => i + 2));
  glyphs.draw('f', { family: 'x' }, [1]);
  assert.equal(draws, 4096);
  glyphs.draw('f', { family: 'x' }, [5000]);
  glyphs.draw('f', { family: 'x' }, [1]);
  assert.equal(draws, 4097);
  glyphs.draw('f', { family: 'x' }, [2]);
  assert.equal(draws, 4098);
});

test('regional shapes are drawn apart', () => {
  const langs: unknown[] = [];
  const glyphs = new Ideographs(options => {
    langs.push(options?.lang);
    return { draw: () => ({ data: new Uint8ClampedArray(144), width: 12, height: 12, glyphWidth: 0, glyphHeight: 0, glyphTop: 0, glyphLeft: 0, glyphAdvance: 48 }) };
  });
  for (const lang of ['ja', 'zh-CN', 'ja', undefined]) glyphs.draw('f', { family: 'x', lang }, [0x95a2]);
  assert.deepEqual(langs, ['ja', 'zh-CN', undefined]);
});
