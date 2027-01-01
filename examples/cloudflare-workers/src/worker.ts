import { createCache, MapRenderer, type SharedCache, type StyleSpecification } from '@ml2drender/wasm';
import wasm from '@ml2drender/wasm/renderer.wasm';
import { type Documents, expiry, remember } from './documents.ts';
import { HttpError, parse } from './request.ts';

type Span = [name: string, offset: number, duration: number];
export interface Metrics {
  record(name: string, start: number, end?: number): void;
  encodeStart?: number;
}
interface Local {
  origin: string;
  observe(renderer: MapRenderer): WebAssembly.Memory;
  current: { run<T>(metrics: Metrics, run: () => T): T };
}

const caches = new Map<string, { shared: SharedCache; documents: Documents }>();
let draws = 0;
const byCondition = new Map<string, number>();
function cacheFor(key: string) {
  let value = caches.get(key);
  if (!value) {
    // At most four enabled combinations per isolate. Budgets are estimates.
    value = {
      shared: createCache({ styleBytes: 4 << 20, glyphBytes: 2 << 20, spriteBytes: 3 << 20 }),
      documents: new Map(),
    };
    caches.set(key, value);
  }
  return value;
}

export async function serve(request: Request, controls: boolean, local?: Local, batchUrl?: string) {
  const url = new URL(request.url);
  if (request.method !== 'GET') return new Response(null, { status: 405, headers: { Allow: 'GET' } });
  if (url.pathname === '/health') {
    return Response.json({ wasm: wasm instanceof WebAssembly.Module });
  }
  const start = performance.now();
  let renderer: MapRenderer | undefined;
  try {
    const batchEndpoint = local ? local.origin + '/batch' : batchUrl;
    const opts = parse(url, controls, !!batchEndpoint);
    const origin = local?.origin ?? 'https://tiles.openfreemap.org';
    const isTile = 'z' in opts.view;
    const key = [opts.cache, opts.overlap, opts.batch].join('/');
    const scope = opts.cache ? cacheFor(key) : undefined;
    const shared = scope?.shared;
    const documents = isTile ? scope?.documents : undefined;
    const pending: Documents = new Map();
    let hits = 0;
    const trace: Span[] = [];
    const timing: string[] = [];
    const metrics: Metrics = {
      record(name, since, end = performance.now()) {
        const ms = end - since;
        if (opts.trace && trace.length < 96) trace.push([name, +(since - start).toFixed(3), +ms.toFixed(3)]);
        if (local && ['init','render','encode'].includes(name)) timing.push(name + ';dur=' + ms.toFixed(2));
      },
    };
    let calls = 0, bytes = 0, glyphs = 0, sprites = 0, io = 0;
    async function upstream(raw: string, kind: string, signal?: AbortSignal, body?: string) {
      const u = new URL(raw);
      // Only the operator-configured batch endpoint may use a different host.
      const allowed = body && !local ? raw === batchEndpoint && u.protocol === 'https:' : u.origin === origin;
      if (!allowed || u.username || u.password) throw new HttpError(502, 'Blocked upstream');
      const metadata = documents && (kind === 'style' || kind === 'TileJSON');
      if (metadata) {
        (signal ?? request.signal).throwIfAborted();
        const entry = documents.get(raw);
        if (entry && entry.expires > Date.now()) {
          hits++;
          return entry.bytes;
        }
        if (entry) documents.delete(raw);
      }
      if (++calls > 512) throw new HttpError(502, 'Too many resources');
      if (kind === 'glyphs') glyphs++;
      if (kind === 'sprite') sprites++;
      const since = performance.now();
      try {
        const response = await fetch(u, {
          method: body ? 'POST' : 'GET', body, redirect: 'manual',
          headers: body ? { 'content-type': 'application/json' } : undefined,
          signal: signal ?? request.signal,
        });
        if (!response.ok) {
          await response.body?.cancel();
          if (response.status === 404 && kind !== 'style' && !body) return null;
          throw new HttpError(502, 'Upstream error');
        }
        const data = await response.arrayBuffer();
        bytes += data.byteLength;
        const payload = new Uint8Array(data);
        if (metadata && response.status === 200 && data.byteLength <= 128 * 1024 && pending.size < 4) {
          const now = Date.now();
          const expires = expiry(response.headers, now);
          if (expires > now) pending.set(raw, { bytes: payload, expires });
        }
        return payload;
      } catch (error) {
        if (error instanceof HttpError) throw error;
        throw new HttpError(502, 'Upstream unavailable');
      } finally {
        io += performance.now() - since;
        metrics.record(kind, since);
      }
    }

    const id = ++draws;
    const conditionDraw = (byCondition.get(key) ?? 0) + 1;
    byCondition.set(key, conditionDraw);
    const styleBytes = await upstream(origin + '/styles/' + opts.style, 'style');
    let style: StyleSpecification;
    try {
      style = JSON.parse(new TextDecoder().decode(styleBytes!));
      if (!style?.sources || typeof style.sources !== 'object') throw new Error();
    } catch {
      throw new HttpError(502, 'Invalid upstream style');
    }
    const tileJSON = new Set<string>();
    for (const source of Object.values(style.sources)) {
      if (source && ['vector', 'raster', 'raster-dem'].includes(source.type) && 'url' in source && typeof source.url === 'string') {
        tileJSON.add(source.url);
      }
    }
    const init = performance.now();
    renderer = await MapRenderer.init(style, {
      wasm, imageDecoder: 'wasm', overlapGlyphs: opts.overlap,
      // Shared styles are keyed by the JSON we just fetched. A static
      // request can still supply different sprite pixels at the same URL.
      cache: { ttlMs: 0, shared, reuseSprites: isTile },
      loadResource(raw, signal) {
        const path = new URL(raw).pathname;
        const kind = tileJSON.has(raw) ? 'TileJSON' : path.includes('/fonts/') ? 'glyphs' : path.includes('/sprites/') ? 'sprite'
          : path.includes('/dem/') ? 'DEM tiles' : /\.(mvt|pbf)$/.test(path) ? 'vector tiles' : 'resource';
        return upstream(raw, kind, signal);
      },
      loadGlyphs: opts.batch ? async (requests, signal) => {
        // One response per batch. Each font PBF is prefixed by a uint32 little-endian size.
        const data = await upstream(batchEndpoint!, 'glyphs', signal, JSON.stringify(requests));
        if (!data) throw new HttpError(502, 'Missing batch');
        const sizes = new DataView(data.buffer);
        let offset = 0;
        const result = requests.map(() => {
          if (offset + 4 > data.length) throw new HttpError(502, 'Short batch');
          const size = sizes.getUint32(offset, true);
          offset += 4;
          if (offset + size > data.length) throw new HttpError(502, 'Short PBF');
          const glyph = data.subarray(offset, offset + size);
          offset += size;
          return glyph;
        });
        if (offset !== data.length) throw new HttpError(502, 'Trailing PBF data');
        return result;
      } : undefined,
    });
    metrics.record('init', init);
    const memory = local?.observe(renderer);
    // Only the finished file needs to cross the Wasm boundary.
    const draw = () => renderer!.renderEncoded(opts.view, opts.webp ? 'webp' : 'png', { signal: request.signal });
    const render = performance.now();
    const output = await (local ? local.current.run(metrics, draw) : draw());
    request.signal.throwIfAborted();
    if (metrics.encodeStart !== undefined) {
      metrics.record('render', render, metrics.encodeStart);
      metrics.record('encode', metrics.encodeStart);
    } else {
      metrics.record('render_encoded', render);
    }
    if (documents) for (const [raw, entry] of pending) remember(documents, raw, entry);
    timing.push('upstream_sum;dur=' + io.toFixed(2), 'total;dur=' + (performance.now() - start).toFixed(2));
    const headers = new Headers({
      'Content-Type': opts.webp ? 'image/webp' : 'image/png', 'Cache-Control': 'no-store',
      'Server-Timing': timing.join(', '), 'X-Isolate-Draws': String(id),
      'X-Document-Hits': String(hits),
      'X-Condition-Draws': String(conditionDraw),
      'X-Cache-Size-KiB': String(Math.ceil((shared?.size ?? 0) / 1024)),
      'X-Upstream-Requests': String(calls), 'X-Upstream-Bytes': String(bytes),
      'X-Glyph-Calls': String(glyphs), 'X-Glyph-Wait': glyphs ? '1' : '0', 'X-Sprite-Calls': String(sprites),
    });
    if (memory) headers.set('X-Wasm-Memory-MiB', String(memory.buffer.byteLength / 2 ** 20));
    if (opts.trace) headers.set('X-Trace', JSON.stringify(trace));
    return new Response(output, { headers });
  } catch (error) {
    if (request.signal.aborted) return new Response(null, { status: 499 });
    if (error instanceof HttpError) return new Response(error.message, { status: error.status });
    return new Response('Rendering failed', { status: 500 });
  } finally {
    renderer?.dispose();
  }
}
