// Small, deterministic resources. The same glyph records feed both delivery modes.
import { crc32, deflateSync } from 'node:zlib';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const varint = (n: number): number[] => n < 128 ? [n] : [(n & 127) | 128, ...varint(n >>> 7)];
const field = (tag: number, bytes: number[]) => [tag, ...varint(bytes.length), ...bytes];
const string = (tag: number, value: string) => field(tag, [...Buffer.from(value)]);
const text = 'Aあ';

// A point in the middle of a 4096-unit vector tile with a name attribute.
const feature = [...field(18, [0, 0]), 24, 1, ...field(34, [9, ...varint(4096), ...varint(4096)])];
const mvt = Buffer.from(field(26, [120, 2, ...string(10, 'places'), ...field(18, feature),
  ...string(26, 'name'), ...field(34, string(10, text)), 40, ...varint(4096)]));

const points = [...text].map(c => c.codePointAt(0)!);
export function glyphs(ids: number[]) {
  const records = ids.filter(cp => points.includes(cp)).flatMap(cp => {
    const width = 7 + cp % 6;
    return field(26, [8, ...varint(cp), ...field(18, Array((width + 6) * 22).fill(255)),
      24, width, 32, 16, 40, 0, 48, 24, 56, width + 2]);
  });
  return Buffer.from(field(10, records));
}

function png(size: number, pixel: (x: number, y: number) => number[]) {
  const u32 = (n: number) => { const b = Buffer.alloc(4); b.writeUInt32BE(n); return b; };
  function chunk(name: string, bytes: Buffer) {
    const body = Buffer.concat([Buffer.from(name), bytes]);
    return Buffer.concat([u32(bytes.length), body, u32(crc32(body))]);
  }
  const rows = Array.from({ length: size }, (_, y) =>
    Buffer.from([0, ...Array.from({ length: size }, (_, x) => pixel(x, y)).flat()]));
  return Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'),
    chunk('IHDR', Buffer.concat([u32(size), u32(size), Buffer.from([8, 6, 0, 0, 0])])),
    chunk('IDAT', deflateSync(Buffer.concat(rows))), chunk('IEND', Buffer.alloc(0))]);
}

const dem = png(32, (x, y) => [128, 10 + (x + y) % 16, 0, 255]);
const icons = [png(16, () => [255, 80, 0, 255]), png(16, () => [0, 200, 255, 255])];

export function style(origin: string, bright: boolean) {
  return {
    version: 8, glyphs: origin + '/fonts/{fontstack}/{range}.pbf', sprite: origin + '/sprites/test',
    sources: {
      place: { type: 'vector', tiles: [origin + '/tiles/{z}/{x}/{y}.mvt'], maxzoom: 16 },
      dem: { type: 'raster-dem', tiles: [origin + '/dem/{z}/{x}/{y}.png'], tileSize: 512, encoding: 'terrarium' },
    },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': bright ? '#fee8ba' : '#24608a' } },
      { id: 'shade', type: 'hillshade', source: 'dem' },
      { id: 'label', type: 'symbol', source: 'place', 'source-layer': 'places', layout: {
        'text-field': ['get','name'], 'text-font': ['Test'], 'text-size': 22, 'icon-image': 'marker',
        'icon-offset': [0, -28], 'icon-allow-overlap': true, 'text-allow-overlap': true,
      } },
    ],
  };
}

export function resource(path: string, alternate: boolean, snapshot?: string) {
  // Optional replacements use the same schema as the generated fixtures.
  const tile = /^\/(tiles|dem)\/(\d+)\/(\d+)\/(\d+)\.(mvt|png)$/.exec(path);
  if (tile) {
    if (snapshot) return readFileSync(join(snapshot, path));
    return tile[1] === 'tiles' ? mvt : dem;
  }
  const range = /^\/fonts\/Test\/(\d+)-\d+\.pbf$/.exec(path);
  if (range) return glyphs(points.filter(cp => (cp & ~255) === Number(range[1])));
  if (path.startsWith('/sprites/')) {
    if (path.endsWith('.png')) return icons[Number(alternate)];
    return Buffer.from(JSON.stringify({ marker: { x: 0, y: 0, width: 16, height: 16, pixelRatio: path.includes('@2x') ? 2 : 1 } }));
  }
}
