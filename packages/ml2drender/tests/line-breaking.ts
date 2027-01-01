// `lineBreaking`, shared by the Wasm and Node packages. Run from `checkSession`.
import assert from 'node:assert/strict';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import type { InitOptions, MapSession } from '../src/index.ts';

const varint = (n: number): number[] => n < 128 ? [n] : [(n & 127) | 128, ...varint(n >>> 7)];
const field = (tag: number, bytes: number[]) => [...varint(tag), ...varint(bytes.length), ...bytes];
/** A font stack whose digits, slash and Thai letters are solid 12 px boxes. */
const pbf = Uint8Array.from(field(10, [
  ...field(10, [84]), ...field(18, [48]),
  ...[...'0123456789/', ...Array.from({ length: 91 }, (_, i) => String.fromCharCode(0xe01 + i))].flatMap(c => field(26, [
    8, ...varint(c.charCodeAt(0)), ...field(18, Array(18 * 18).fill(255)), 24, 12, 32, 12, 40, 0, 48, 0, 56, 14,
  ])),
]));

export async function checkLineBreaking(create: (options?: InitOptions) => MapSession) {
  const style = (color: string, text = '1111/2222', width = 3): StyleSpecification => ({
    version: 8, glyphs: '{fontstack}/{range}.pbf',
    sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
    layers: [{
      id: 'l', type: 'symbol', source: 'p', paint: { 'text-color': color },
      layout: { 'text-field': text, 'text-font': ['T'], 'text-max-width': width },
    }],
  });
  const view = { center: [0, 0] as [number, number], zoom: 0, width: 160, height: 80 };
  /** Rows with ink after a style change. */
  const rows = async (options: InitOptions, text?: string, width?: number) => {
    const session = create({ loadResource: async () => pbf, ...options });
    let ink = 0;
    for (const color of ['#000000', '#ff0000']) {
      const outcome = await session.submit({ style: style(color, text, width), view });
      assert.equal(outcome.status, 'applied', JSON.stringify(outcome));
      const frame = await session.render();
      assert.ok(frame);
      ink = 0;
      for (let y = 0; y < 80; y++) {
        if (frame.image.data.subarray(y * 640, (y + 1) * 640).some(v => v !== 0)) ink++;
      }
    }
    await session.dispose();
    return ink;
  };
  // GL JS breaks after a slash. UAX #14 does not before a digit, so one line remains.
  for (const cache of [undefined, { ttlMs: 0 }]) {
    const [normal, glJs, unicode] = [await rows({ cache }), await rows({ cache, lineBreaking: 'gl-js' }), await rows({ cache, lineBreaking: 'unicode' })];
    assert.equal(normal, unicode);
    assert.ok(unicode > 0 && glJs > unicode + 10, `${glJs} rows with GL JS, ${unicode} with Unicode`);
  }
  // Thai puts no spaces between words. Wasm asks `Intl.Segmenter`, and the addon has a dictionary.
  for (const lineBreaking of ['unicode', 'gl-js'] as const) {
    const [word, two] = [await rows({ lineBreaking }, 'โรงพยาบาล', 6), await rows({ lineBreaking }, 'โรงพยาบาลรามาธิบดี', 6)];
    assert.ok(word > 0 && two > word + 10, `${two} rows for two words, ${word} for one`);
  }
  const invalid = create({ lineBreaking: 'icu' as 'unicode' });
  const outcome = await invalid.submit({ style: style('#000000'), view });
  assert.equal(outcome.status, 'rejected');
  assert.match(JSON.stringify(outcome), /lineBreaking/);
  await invalid.dispose();
}
