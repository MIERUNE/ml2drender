// What 43 tiles download with each way to load and keep glyphs, drawn one after another. See short-lived-caches.md.
//   node tile-glyph-traffic.ts <directory>
// The directory is the one filled by overlap-default.ts.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { gzipSync } from 'node:zlib';
import { createCache, type GlyphRequest, MapRenderer } from '../../packages/ml2drender/src/index.ts';

const directory = process.argv[2];
assert(directory, 'usage: node tile-glyph-traffic.ts <directory>');
const wasm = new WebAssembly.Module(readFileSync(new URL('../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)));
const files = new Map<string, { data: Uint8Array<ArrayBuffer>; gzip: number }>();
function file(url: string) {
  let found = files.get(url);
  if (!found) {
    const path = join(directory!, url.replace(/[^A-Za-z0-9]/g, '_'));
    assert(existsSync(path), 'missing ' + url);
    const data = new Uint8Array(readFileSync(path));
    files.set(url, found = { data, gzip: /\.png$/.test(url) ? data.length : gzipSync(data).length });
  }
  return found;
}
function* fields(b: Uint8Array): Generator<[number, number, Uint8Array]> {
  let i = 0;
  const varint = () => { let n = 0, scale = 1, byte: number; do { byte = b[i++]!; n += (byte & 127) * scale; scale *= 128; } while (byte > 127); return n; };
  while (i < b.length) {
    const tag = varint(), value = varint();
    if ((tag & 7) === 2) { yield [tag >> 3, value, b.subarray(i, i + value)]; i += value; } else yield [tag >> 3, value, b.subarray(0, 0)];
  }
}
const ranges = new Map<string, Map<number, Uint8Array>>();
function glyphs(url: string) {
  let found = ranges.get(url);
  if (!found) {
    ranges.set(url, found = new Map());
    for (const [, , stack] of fields(file(url).data)) for (const [field, , glyph] of fields(stack)) {
      if (field === 3) for (const [f, id] of fields(glyph)) if (f === 1) { found.set(id, glyph); break; }
    }
  }
  return found;
}
const varint = (n: number): number[] => (n < 128 ? [n] : [(n & 127) | 128, ...varint(n >>> 7)]);
/** Only the characters asked for, as a server that cuts them out of the ranges would answer. */
function subset(template: string, { font, codepoints }: GlyphRequest) {
  const parts: Uint8Array[] = [];
  for (const c of codepoints) {
    const lo = c & ~255;
    const glyph = glyphs(template.replace('{fontstack}', font).replace('{range}', `${lo}-${lo + 255}`)).get(c);
    if (glyph) parts.push(Uint8Array.from([26, ...varint(glyph.length)]), glyph);
  }
  const body = Buffer.concat(parts);
  return new Uint8Array(Buffer.concat([Uint8Array.from([10, ...varint(body.length)]), body]));
}

const rows: Record<number, [number, number]> = { 14552: [6444, 6452], 14553: [6444, 6452], 14554: [6444, 6451], 14555: [6445, 6450], 14556: [6445, 6449], 14557: [6445, 6448], 14558: [6446, 6447] };
const order = (x: number, y: number) => (x * 7919 + y * 104729) % 1009;
const tiles = Object.entries(rows).flatMap(([x, [from, to]]) => Array.from({ length: to - from + 1 }, (_, i) => [Number(x), from + i] as const))
  .sort((a, b) => order(...a) - order(...b));
const style = JSON.parse(Buffer.from(file('https://tiles.openfreemap.org/styles/liberty').data).toString());

const MiB = 2 ** 20;
const expected: string[] = [];
console.log('loading | keeping | requests | glyph requests | glyphs MB, gzip MB | all MB, gzip MB | first tile glyphs MB | last ten tiles glyphs MB');
for (const loading of ['ranges', 'characters'] as const) for (const keeping of ['nothing', 'shared 8 MiB', 'shared 32 MiB', 'everything'] as const) {
  const all = { requests: 0, bytes: 0, gzip: 0 }, glyph = { requests: 0, bytes: 0, gzip: 0 }, perTile: number[] = [];
  const count = (isGlyph: boolean, bytes: number, gzip: number) => {
    for (const c of isGlyph ? [all, glyph] : [all]) { c.requests++; c.bytes += bytes; c.gzip += gzip; }
  };
  const shared = keeping.startsWith('shared') ? createCache({ styleBytes: 32 * MiB, glyphBytes: parseInt(keeping.slice(7)) * MiB, spriteBytes: 8 * MiB, maxAgeMs: 3_600_000 }) : undefined;
  const renderer = await MapRenderer.init(style, {
    wasm, imageDecoder: 'wasm',
    cache: shared ? { ttlMs: 0, shared } : keeping === 'nothing' ? { ttlMs: 0, reuseStyle: true } : { ttlMs: Infinity },
    async loadResource(url) { const f = file(url); count(url.includes('/fonts/'), f.data.length, f.gzip); return f.data; },
    ...loading === 'characters' && { async loadGlyphs(wanted: readonly GlyphRequest[]) {
      const data = wanted.map(r => subset(style.glyphs, r)), body = Buffer.concat(data);
      count(true, body.length, gzipSync(body).length);
      return data;
    } },
  });
  for (const [i, [x, y]] of tiles.entries()) {
    const before = glyph.bytes;
    const image = await renderer.renderTile({ z: 14, x, y, tileSize: 512, pixelRatio: 2 });
    perTile.push(glyph.bytes - before);
    const hash = createHash('sha1').update(image.data).digest('hex');
    assert.equal(hash, expected[i] ??= hash, `${loading}, ${keeping}: tile ${x}/${y} differs`);
  }
  const mb = (n: number) => (n / 1e6).toFixed(2), sum = (v: number[]) => v.reduce((a, b) => a + b, 0);
  console.log([loading, keeping, all.requests, glyph.requests, `${mb(glyph.bytes)}, ${mb(glyph.gzip)}`, `${mb(all.bytes)}, ${mb(all.gzip)}`,
    mb(perTile[0]!), mb(sum(perTile.slice(-10)))].join(' | '));
  renderer.dispose();
}
