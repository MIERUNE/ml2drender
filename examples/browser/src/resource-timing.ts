import type { GlyphLoader, InitOptions } from '@ml2drender/wasm';

type Resource = NonNullable<InitOptions['loadResource']>;
type Kind = 'mvt' | 'dem' | 'glyph' | 'resource' | 'tile';
export type Timing = { kind: Kind; start: number; end: number; bytes: number; status: 'ok' | 'error' | 'aborted' };

// No DOM or filesystem dependencies. The host chooses the clock's consumer and
// resource classification. Never emit URLs, code points or error messages.
export function resourceTiming(record: (event: Timing) => void) {
  async function measure<T>(kind: Kind, signal: AbortSignal | undefined, run: () => Promise<T>, size: (v: T) => number) {
    const start = performance.now();
    let status: Timing['status'] = 'error';
    let bytes = 0;
    try {
      const value = await run();
      bytes = size(value);
      status = 'ok';
      return value;
    } finally {
      const event: Timing = { kind, start, end: performance.now(), bytes, status: signal?.aborted ? 'aborted' : status };
      try {
        record(event);
      } catch {
        // A telemetry sink must not fail the render or replace a loader error.
      }
    }
  }
  return {
    resource(load: Resource, classify: (url: string) => Kind): Resource {
      return (url, signal) => measure(classify(url), signal, () => load(url, signal), data => data?.byteLength ?? 0);
    },
    glyphs(load: GlyphLoader): GlyphLoader {
      return (requests, signal) => measure('glyph', signal, () => load(requests, signal),
        results => results.reduce((n, data) => n + (data?.byteLength ?? 0), 0));
    },
  };
}

/** Emit only timing and size metadata when the demo opens with ?trace=1. */
export function traceResources(style: {
  glyphs?: string;
  sources: Record<string, { type: string; tiles?: string[] }>;
}, load: Resource): Resource {
  const prefixes = Object.values(style.sources ?? {}).flatMap(source =>
    source?.type === 'raster-dem' && Array.isArray(source.tiles) ? source.tiles
      .filter(url => typeof url === 'string').map(url => url.split('{')[0]).filter(Boolean) : []);
  const font = typeof style.glyphs === 'string' ? style.glyphs.split('{')[0] : undefined;
  return resourceTiming(({ kind, start, end, bytes, status }) => {
    const name = 'ml2drender.' + kind;
    performance.measure(name, { start, end, detail: { bytes, status } });
    performance.clearMeasures(name);
  }).resource(load, url => {
    if (font && url.startsWith(font)) return 'glyph';
    if (prefixes.some(prefix => url.startsWith(prefix))) return 'dem';
    return /\.(mvt|pbf)(?:[?#]|$)/i.test(url) ? 'mvt' : 'resource';
  });
}
