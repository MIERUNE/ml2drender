import type { GlyphLoader } from '../../../packages/ml2drender/src/index.ts';

function varint(n: number): number[] {
  const out: number[] = [];
  let v = n >>> 0;
  while (v >= 0x80) {
    out.push((v & 0x7f) | 0x80);
    v >>>= 7;
  }
  out.push(v);
  return out;
}

function field(tag: number, bytes: number[]): number[] {
  return [tag, ...varint(bytes.length), ...bytes];
}

/**
 * Deterministic offline SDF glyph PBF generator for parcel lot-number labels
 * (e.g. `101-1`, `102-1`, `103-1`). Keeps tests and CPU print exports completely
 * self-contained without network or system-font variance.
 */
function buildGlyphPbf(codepoints: readonly number[]): Uint8Array<ArrayBuffer> {
  const glyphs = codepoints.flatMap(cp => {
    const w = cp === 0x2d /* '-' */ ? 8 : 10;
    const h = 16;
    const pad = 3;
    const bw = w + pad * 2;
    const bh = h + pad * 2;
    const bitmap = new Array<number>(bw * bh);
    for (let y = 0; y < bh; y++) {
      for (let x = 0; x < bw; x++) {
        const inside = x >= pad && x < pad + w && y >= pad && y < pad + h;
        bitmap[y * bw + x] = inside ? 235 : 80;
      }
    }
    return field(26, [
      8, ...varint(cp),
      ...field(18, bitmap),
      24, w,
      32, h,
      40, 0,
      48, 0,
      56, w + 2,
    ]);
  });
  return new Uint8Array(field(10, glyphs));
}

export const loadParcelGlyphs: GlyphLoader = async requests =>
  requests.map(({ codepoints }) => buildGlyphPbf(codepoints));
