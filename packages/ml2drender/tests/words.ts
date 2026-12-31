// Labels in scripts without spaces wrap between the words that `Intl.Segmenter` finds.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import { MapRenderer } from '../src/index.ts';
import { markWordStarts } from '../src/words.ts';

const marks = (text: string) => {
  const units = Uint16Array.from({ length: text.length }, (_, i) => text.charCodeAt(i));
  return { status: markWordStarts(units), starts: [...units.keys()].filter(i => units[i] === 1) };
};
assert.deepEqual(marks('โรงพยาบาลรามาธิบดี'), { status: 1, starts: [0, 3, 9] });
// Indices are UTF-16 code units.
assert.deepEqual(marks('😀โรงเรียน'), { status: 1, starts: [0, 2] });
assert.deepEqual(marks(''), { status: 1, starts: [] });

const varint = (n: number): number[] => n < 128 ? [n] : [(n & 127) | 128, ...varint(n >>> 7)];
const field = (tag: number, bytes: number[]) => [...varint(tag), ...varint(bytes.length), ...bytes];
/** A font stack whose Thai letters are solid 12 px boxes. */
const pbf = Uint8Array.from(field(10, [
  ...field(10, [84]), ...field(18, [48]),
  ...Array.from({ length: 128 }, (_, i) => 0xe00 + i).flatMap(c => field(26, [
    8, ...varint(c), ...field(18, Array(18 * 18).fill(255)), 24, 12, 32, 12, 40, 0, 48, 0, 56, 14,
  ])),
]));
const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
/** Rows with ink. */
const rows = async (text: string, lineBreaking: 'unicode' | 'gl-js') => {
  const style: StyleSpecification = {
    version: 8, glyphs: '{fontstack}/{range}.pbf',
    sources: { p: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
    layers: [{ id: 'l', type: 'symbol', source: 'p', layout: { 'text-field': text, 'text-font': ['T'], 'text-max-width': 6 } }],
  };
  const renderer = await MapRenderer.init(style, { wasm, loadResource: async () => pbf, lineBreaking });
  const { data } = await renderer.renderView({ center: [0, 0], zoom: 0, width: 320, height: 80 });
  return Array.from({ length: 80 }, (_, y) => data.subarray(y * 1280, (y + 1) * 1280)).filter(row => row.some(v => v !== 0)).length;
};
for (const mode of ['unicode', 'gl-js'] as const) {
  const [one, two] = [await rows('โรงพยาบาล', mode), await rows('โรงพยาบาลรามาธิบดี', mode)];
  assert.ok(one > 0 && two > one + 10, `${mode}: ${one} rows for a word, ${two} for two words`);
}
console.log('words: ok');
