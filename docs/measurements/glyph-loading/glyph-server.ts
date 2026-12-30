// A glyph server that returns just the requested characters, cut from recorded range files.
import { gzipSync } from 'node:zlib';

type Field = { tag: number; value: Buffer | number; whole: Buffer };
function* fields(bytes: Buffer): Generator<Field> {
  let at = 0;
  const varint = () => {
    let value = 0, scale = 1, byte;
    do {
      byte = bytes[at++];
      value += (byte & 127) * scale;
      scale *= 128;
    } while (byte & 128);
    return value;
  };
  while (at < bytes.length) {
    const start = at, key = varint(), size = varint();
    if ((key & 7) === 2) at += size;
    yield { tag: key >> 3, value: (key & 7) === 2 ? bytes.subarray(at - size, at) : size, whole: bytes.subarray(start, at) };
  }
}
function message(tag: number, body: Buffer) {
  const head = [tag * 8 + 2];
  let size = body.length;
  for (; size > 127; size = Math.floor(size / 128)) head.push(size & 127 | 128);
  return Buffer.concat([Buffer.from([...head, size]), body]);
}
/** `file` returns the recorded body of a URL, or null if the font has no such range. */
export function glyphServer(file: (url: string) => Buffer | null) {
  const ranges = new Map<string, Map<number, Buffer>>();
  function glyphRange(font: string, range: number) {
    const url = `https://tiles.openfreemap.org/fonts/${font}/${range * 256}-${range * 256 + 255}.pbf`;
    let glyphs = ranges.get(url);
    if (glyphs) return glyphs;
    const body = file(url);
    ranges.set(url, glyphs = new Map());
    for (const stack of body ? fields(body) : []) for (const glyph of fields(stack.value as Buffer)) {
      if (glyph.tag !== 3) continue;
      for (const { tag, value } of fields(glyph.value as Buffer)) if (tag === 1) glyphs.set(value as number, glyph.whole);
    }
    return glyphs;
  }
  return (requests: readonly { font: string; codepoints: readonly number[] }[]) => {
    const pbfs = requests.map(({ font, codepoints }) => message(1, Buffer.concat([
      message(1, Buffer.from(font)), message(2, Buffer.from('subset')),
      ...codepoints.flatMap(cp => glyphRange(font, cp >> 8).get(cp) ?? []),
    ])));
    return { wire: gzipSync(Buffer.concat(pbfs)).length, pbfs };
  };
}
