import { mkdirSync, writeFileSync } from 'node:fs';
import { performance } from 'node:perf_hooks';
import { cases } from './cases.ts';

const coordinates = [[14552,6452], [8802,5374], [4824,6157], [13970,6344]];
const round = (n: number) => Math.round(n * 100) / 100;
const sum = (xs: number[]) => xs.reduce((a,b) => a + b, 0);
function stats(xs: number[]) {
  if (!xs.length) return null;
  const sorted = xs.toSorted((a,b) => a - b);
  const p = (q: number) => round(sorted[Math.ceil(q * xs.length) - 1]);
  return { n: xs.length, p50: p(.5), p95: p(.95), mean: round(sum(xs) / xs.length) };
}

export function authHeaders(env: Record<string, string | undefined> = process.env): Record<string, string> {
  const headers: Record<string, string> = {};
  if (env.BENCH_AUTH_TOKEN) headers['Authorization'] = `Bearer ${env.BENCH_AUTH_TOKEN}`;
  if (env.CF_ACCESS_CLIENT_ID && env.CF_ACCESS_CLIENT_SECRET) {
    headers['CF-Access-Client-Id'] = env.CF_ACCESS_CLIENT_ID;
    headers['CF-Access-Client-Secret'] = env.CF_ACCESS_CLIENT_SECRET;
  }
  return headers;
}

export async function bench(base: string) {
  const url = new URL(base);
  const local = ['127.0.0.1','localhost','[::1]'].includes(url.hostname);
  if (!local && url.protocol !== 'https:') throw Error('Use HTTPS for a remote benchmark');
  const headers = local ? undefined : authHeaders();
  const rounds = Number(process.env.ROUNDS ?? 5);
  if (!Number.isInteger(rounds) || rounds < 1 || rounds > 1000) throw Error('ROUNDS must be 1–1000');
  const variants = local || process.env.BATCH === '1' ? cases : cases.filter(q => q.endsWith('range'));
  const report = [];
  const events: object[] = [];
  const zero = performance.now();
  let request = 0;
  for (const params of variants) {
    for (const count of [1,4,8]) {
      const memory: number[] = [], first: number[] = [], last: number[] = [];
      const timings: Record<string, number[]> = {};
      const samples = [];
      const errors: Record<string, number> = {};
      async function one(i: number, trace: boolean) {
        const [x,y] = coordinates[i % coordinates.length];
        const ratio = i % 2 ? 2 : 1;
        const path = '/tiles/liberty/14/' + x + '/' + y + '.png?ratio=' + ratio + '&' + params;
        const id = request++;
        const start = performance.now();
        try {
          const res = await fetch(new URL(path + (trace ? '&trace=1' : ''), url), {
            headers, signal: AbortSignal.timeout(30_000), redirect: 'error',
          });
          const data = await res.arrayBuffer();
          const end = performance.now();
          if (!res.ok) {
            const failure = new TextDecoder().decode(data.slice(0,4096)).match(/\b1102\b/) ? '1102' : String(res.status);
            errors[failure] = (errors[failure] ?? 0) + 1;
            return;
          }
          const h = res.headers;
          if (h.get('content-type') !== 'image/png' || !h.has('X-Upstream-Requests')) throw Error('Not the example Worker');
          const read = (k: string) => Number(h.get('X-' + k));
          const isolateDraw = read('Isolate-Draws');
          for (const match of (h.get('Server-Timing') ?? '').matchAll(/(\w+);dur=([\d.]+)/g)) {
            (timings[match[1]] ??= []).push(Number(match[2]));
          }
          if (h.has('X-Wasm-Memory-MiB')) memory.push(read('Wasm-Memory-MiB'));
          if (trace && h.has('X-Trace')) {
            // Sibling fetches can overlap. Give each overlapping interval its own track.
            const ends: number[] = [];
            const spans: [string,number,number][] = JSON.parse(h.get('X-Trace')!);
            events.push({ ph: 'M', name: 'process_name', pid: id, tid: 0, args: { name: params + ' @' + ratio + 'x / ' + count } });
            for (const [name,at,duration] of spans.sort((a,b) => a[1]-b[1])) {
              let tid = ends.findIndex(t => t <= at);
              if (tid < 0) tid = ends.length;
              ends[tid] = at + duration;
              events.push({ name, ph: 'X', pid: id, tid, ts: Math.round((start-zero+at)*1000), dur: duration*1000 });
            }
          }
          return { end, ms: end-start, isolateDraw, conditionDraw: read('Condition-Draws'),
            documentHits: read('Document-Hits'), calls: read('Upstream-Requests'), bytes: read('Upstream-Bytes'), glyphs: read('Glyph-Calls'),
            wait: read('Glyph-Wait'), cacheKiB: read('Cache-Size-KiB') };
        } catch (e) {
          const name = e instanceof Error ? e.name : 'failure';
          errors[name] = (errors[name] ?? 0) + 1;
        }
      }
      for (let r = 0; r < rounds; r++) {
        const start = performance.now();
        const results = await Promise.all(Array.from({ length: count }, (_, j) =>
          one(r * count + j, local && r === 0)));
        const ok = results.filter(x => x !== undefined);
        samples.push(...ok);
        if (ok.length) first.push(Math.min(...ok.map(x => x.end)) - start);
        if (ok.length === count) last.push(Math.max(...ok.map(x => x.end)) - start);
      }
      const summary = {
        params, concurrency: count, requests: rounds * count, errors,
        errorPercent: round(100 * (1-samples.length/(rounds*count))),
        latencyMs: stats(samples.map(s => s.ms)),
        coldIsolateMs: stats(samples.filter(s => s.isolateDraw === 1).map(s => s.ms)),
        firstConditionMs: stats(samples.filter(s => s.conditionDraw === 1).map(s => s.ms)),
        warmMs: stats(samples.filter(s => s.isolateDraw > 1 && s.conditionDraw > 1).map(s => s.ms)),
        firstImageMs: stats(first), allImagesMs: stats(last),
        serverMs: Object.fromEntries(Object.entries(timings).map(([k,v]) => [k,stats(v)])),
        upstreamRequests: sum(samples.map(s => s.calls)), upstreamBytes: sum(samples.map(s => s.bytes)),
        documentHits: sum(samples.map(s => s.documentHits)), glyphCalls: sum(samples.map(s => s.glyphs)),
        glyphWaitPercent: samples.length ? round(100 * sum(samples.map(s => s.wait))/samples.length) : null,
        maxIsolateDraw: Math.max(0,...samples.map(s => s.isolateDraw)),
        maxCacheKiB: Math.max(0,...samples.map(s => s.cacheKiB)),
        wasmMiB: memory.length ? { peak: Math.max(...memory), history: memory } : null,
      };
      report.push(summary);
      console.log(params, count, summary.latencyMs, 'glyph %', summary.glyphWaitPercent, 'errors', errors);
      if (summary.errorPercent) process.exitCode = 1;
    }
  }
  mkdirSync('dist', { recursive: true });
  writeFileSync('dist/bench.json', JSON.stringify(report, null, 2));
  if (events.length) writeFileSync('dist/trace.json', JSON.stringify({ traceEvents: events }));
  else if (local) throw Error('No local trace events');
}
