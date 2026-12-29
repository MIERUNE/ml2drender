import { fitMercatorBounds, type Tile, type View } from '@ml2drender/wasm';

export class HttpError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

function check(valid: boolean): asserts valid {
  if (!valid) throw new HttpError(400, 'Invalid render parameters');
}

function numeric(text: string, min: number, max: number, integer = false) {
  const n = Number(text);
  check(/^-?\d+(?:\.\d+)?$/.test(text) && n >= min && n <= max && (!integer || Number.isInteger(n)));
  return n;
}

export function parse(url: URL, controls: boolean, canBatch: boolean) {
  const p = url.searchParams;
  const tile = /^\/tiles\/([\w-]+)\/(\d+)\/(\d+)\/(\d+)(@2x)?\.(png|webp)$/.exec(url.pathname);
  if (!tile && url.pathname !== '/static') throw new HttpError(404, 'Unknown route');
  const allowed = new Set(['ratio']);
  if (!tile) for (const k of ['center','zoom','bbox','width','height','bearing','style']) allowed.add(k);
  if (controls) for (const k of ['cache','overlap','glyphs','trace']) allowed.add(k);
  for (const key of p.keys()) check(allowed.delete(key));
  const style = tile?.[1] ?? p.get('style') ?? 'liberty';
  if (!['liberty', 'bright'].includes(style)) throw new HttpError(404, 'Unknown style');
  const option = (key: string, values: string[]) => {
    const value = p.get(key) ?? values[0];
    check(values.includes(value));
    return value;
  };
  const cache = option('cache', ['on','off']) === 'on';
  const overlap = option('overlap', ['1','0']) === '1';
  const batch = option('glyphs', ['range','batch']) === 'batch';
  check(!batch || canBatch);
  const trace = option('trace', ['0','1']) === '1';
  const pixelRatio = tile?.[5] ? 2 : Number(option('ratio', ['1','2']));
  check(!tile?.[5] || !p.has('ratio'));
  const options = { style, cache, overlap, batch, trace };
  if (tile) {
    const z = numeric(tile[2], 0, 22, true);
    const index = (s: string) => numeric(s, 0, 2 ** z - 1, true);
    const view: Tile = { z, x: index(tile[3]), y: index(tile[4]), tileSize: 512, pixelRatio };
    return { ...options, view, webp: tile[6] === 'webp' };
  }

  const width = numeric(p.get('width') ?? '512', 1, 2048, true);
  const height = numeric(p.get('height') ?? '512', 1, 2048, true);
  check(Math.max(width, height) * pixelRatio <= 2048);
  const bearing = numeric(p.get('bearing') ?? '0', -360, 360);
  const camera = { width, height, bearing, pixelRatio };
  const coords = (value: string) => value.split(',').map((s, i) => {
    const max = i % 2 ? 85.05112877 : 180;
    return numeric(s, -max, max);
  });
  let view: View;
  if (p.has('bbox')) {
    check(!p.has('center') && !p.has('zoom'));
    const box = coords(p.get('bbox')!);
    const [w,s,e,n] = box;
    check(box.length === 4 && w < e && s < n);
    view = fitMercatorBounds([w,s,e,n], camera);
  } else {
    const center = coords(p.get('center') ?? '0,0');
    check(center.length === 2);
    view = { ...camera, center: [center[0], center[1]], zoom: numeric(p.get('zoom') ?? '1', 0, 22) };
  }
  return { ...options, view, webp: false };
}
