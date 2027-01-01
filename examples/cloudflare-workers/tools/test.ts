import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { authorized } from '../src/auth.ts';
import { expiry } from '../src/documents.ts';
import { parse } from '../src/request.ts';
import { authHeaders } from './bench.ts';
import { cases } from './cases.ts';
import { fetchWasm } from './fetch-wasm.ts';
import type { upstream } from './upstream.ts';

export async function test(url: string, mock: Awaited<ReturnType<typeof upstream>>['state']) {
  mock.metadata = false;
  const tile = '/tiles/liberty/14/14552/6452';
  async function get(path: string, status = 200) {
    const response = await fetch(url + path);
    const bytes = Buffer.from(await response.arrayBuffer());
    assert.equal(response.status, status, path + ' ' + bytes.toString('utf8', 0, 60));
    const read = (key: string) => {
      assert(response.headers.has('X-' + key), key);
      return Number(response.headers.get('X-' + key));
    };
    return { bytes, read, headers: response.headers };
  }
  function png(data: Buffer, w: number, h: number) {
    assert.equal(data.toString('hex', 0, 8), '89504e470d0a1a0a');
    assert.equal(data.readUInt32BE(16), w);
    assert.equal(data.readUInt32BE(20), h);
    assert.equal(data.toString('ascii', data.length - 8, data.length - 4), 'IEND');
  }
  function checkTiming(headers: Headers) {
    const trace = JSON.parse(headers.get('X-Trace')!) as [string, number, number][];
    const render = trace.find(([name]) => name === 'render');
    const encode = trace.find(([name]) => name === 'encode');
    assert(render && encode && Math.abs(render[1] + render[2] - encode[1]) < 0.003);
    assert.match(headers.get('Server-Timing')!, /render;dur=[\d.]+, encode;dur=[\d.]+/);
  }
  const base = tile + '.png?';
  for (const control of ['cache=off','overlap=0','glyphs=batch','trace=1']) {
    assert.throws(() => parse(new URL(url + base + control), false, false), /Invalid render/);
  }
  assert.throws(() => parse(new URL(url + base + 'glyphs=batch'), true, false), /Invalid render/);
  const reference = (await get(base + cases[0])).bytes;
  png(reference, 512, 512);
  for (const params of cases) {
    const cached = params.startsWith('cache=on');
    const batch = params.endsWith('batch');
    const first = await get(base + params + '&trace=1');
    const second = await get(base + params);
    assert(first.bytes.equals(reference) && second.bytes.equals(reference), params);
    assert.equal(first.read('Glyph-Calls'), batch ? 1 : 2, params);
    assert.equal(first.read('Sprite-Calls'), 2);
    assert.equal(second.read('Glyph-Calls'), cached ? 0 : first.read('Glyph-Calls'));
    assert.equal(second.read('Sprite-Calls'), cached ? 0 : 2);
    assert.equal(second.read('Glyph-Wait'), cached ? 0 : 1);
    assert.equal(second.read('Cache-Size-KiB') > 0, cached);
    assert(second.read('Isolate-Draws') > first.read('Isolate-Draws'));
    assert(first.read('Wasm-Memory-MiB') > 0);
    assert.match(first.headers.get('X-Trace')!, /final render/);
    checkTiming(first.headers);
    assert(!second.headers.has('X-Trace'));
    if (batch) assert.deepEqual(mock.requested.toSorted((a,b) => a-b), [65, 12354]);
  }
  console.log('All eight combinations matched the uncached PNG, with independent cache hits');
  const high = (await get(tile + '@2x.png')).bytes;
  png(high, 1024, 1024);
  assert(high.equals((await get(base + 'ratio=2')).bytes));
  for (const params of cases) assert(high.equals((await get(tile + '@2x.png?' + params)).bytes));
  for (const ratio of [1,2]) {
    const { bytes, headers } = await get(tile + '.webp?trace=1&ratio=' + ratio);
    checkTiming(headers);
    assert.equal(headers.get('content-type'), 'image/webp');
    assert.equal(bytes.toString('ascii', 8, 16), 'WEBPVP8L');
    assert.equal((bytes.readUInt32LE(21) & 16383) + 1, 512 * ratio);
    assert.equal(((bytes.readUInt32LE(21) >> 14) & 16383) + 1, 512 * ratio);
  }
  const box = await get('/static?bbox=139,35,140,36&width=300&height=150&bearing=15&ratio=2&trace=1');
  png(box.bytes, 600, 300);
  checkTiming(box.headers);
  const view = '/static?center=0,0&zoom=0&width=160&height=160';
  const initial = await get(view);
  const original = initial.bytes;
  png(original, 160, 160);
  // Change the style at the same URL. The static route must fetch it again
  // and cache a distinct compiled style, even with a warm tile cache.
  mock.alternateStyle = true;
  const changed = await get(view);
  assert(!changed.bytes.equals(original));
  assert(changed.bytes.equals((await get(view + '&cache=off')).bytes));
  assert(changed.read('Cache-Size-KiB') > initial.read('Cache-Size-KiB'));
  assert.equal((await get(view)).read('Cache-Size-KiB'), changed.read('Cache-Size-KiB'));
  mock.alternateStyle = false;
  assert(original.equals((await get(view)).bytes));
  mock.alternate = true;
  const custom = (await get(view)).bytes;
  assert(!custom.equals(original), 'request-specific sprite changed');
  assert(custom.equals((await get(view + '&cache=off')).bytes));
  mock.alternate = false;
  assert(original.equals((await get(view)).bytes));
  assert(reference.equals((await get(tile + '.png')).bytes));

  const paths = Array.from({length: 8}, (_, i) =>
    '/tiles/' + (i % 3 ? 'liberty' : 'bright') + '/14/' + (14552 + i) + '/6452' +
    (i % 2 ? '@2x' : '') + '.png?glyphs=batch');
  const single: Buffer[] = [];
  for (const p of paths) single.push((await get(p + '&cache=off')).bytes);
  assert(!single[0].equals(single[2]));
  for (const n of [4,8]) {
    const results = await Promise.all(paths.slice(0,n).map(p => get(p)));
    results.forEach(({ bytes }, i) => assert(bytes.equals(single[i]), paths[i]));
  }
  console.log('PNG/WebP, static, sprite isolation and mixed 4/8 concurrent draws passed');

  for (const path of ['/static?width=2048&height=2048&ratio=2', '/static?width=0', '/static?center=0,NaN',
    '/static?bbox=1,2,0,3', '/tiles/liberty/1/2/0.png', base + 'ratio=1&ratio=2', base + 'glyphs=bad',
    base + 'url=https://example.invalid', tile + '@2x.png?ratio=2']) await get(path, 400);
  await get('/tiles/unknown/1/0/0.png', 404);
  mock.fail = '/styles/';
  await get(tile + '.png', 502);
  mock.fail = '/tiles/';
  const missing = await get(base + 'cache=off');
  assert(!missing.bytes.equals(reference));
  mock.fail = '/fonts/';
  assert(!(await get(base + 'cache=off')).bytes.equals(reference), 'labels affect the output');
  mock.fail = '/tiles/';
  mock.code = 503;
  await get(base + 'cache=off', 502);
  mock.fail = '';
  mock.code = 404;

  const oldLag = mock.lag.glyphs;
  mock.lag.glyphs = 1000;
  const before = mock.batches;
  const ctrl = new AbortController();
  const pending = fetch(url + base + 'glyphs=batch&cache=off', {signal: ctrl.signal});
  for (let i = 0; mock.batches === before && i < 100; i++) await delay(3);
  assert(mock.batches > before);
  ctrl.abort();
  await assert.rejects(pending, { name: 'AbortError' });
  // The Wrangler proxy may finish the disconnected request. Inject a signal
  // inside workerd as well and verify that specific upstream socket closes.
  const next = mock.batches + 1;
  const cancelled = await fetch(url + base + 'glyphs=batch&cache=off', {headers: {'X-Test-Timeout':'1'}});
  assert.equal(cancelled.status, 499);
  mock.lag.glyphs = oldLag;
  for (let i = 0; !mock.cancelled.has(next) && i < 50; i++) await delay(10);
  assert(mock.cancelled.has(next), 'Worker signal should abort the in-flight batch');
  assert((await get(base + 'glyphs=batch&cache=off')).bytes.equals(reference));
  console.log('Validation, upstream errors and cancellation passed');

  const now = 100_000;
  const fresh = (control: string, extra = {}) => expiry(new Headers({ 'Cache-Control': control, ...extra }), now);
  const cc = 'public, max-age=300';
  assert.equal(fresh(cc), now + 60_000);
  assert.equal(fresh(cc, { Age: '298' }), now + 2000);
  assert(fresh(cc, { Age: '300' }) <= now);
  assert(fresh(cc, { Date: new Date(now - 301_000).toUTCString() }) <= now);
  for (const rule of ['private', 'no-store', 'no-cache', 's-maxage=0', 'max-age=1']) {
    assert.equal(fresh(cc + ', ' + rule), 0);
  }
  assert.equal(fresh('max-age=300'), 0);
  assert.equal(fresh(cc, { Vary: 'Cookie' }), 0);
  assert.equal(fresh(cc, { 'Set-Cookie': 'test=1' }), 0);
  mock.metadata = true;
  mock.fail = '/tiles/';
  mock.code = 503;
  await get(tile + '.png', 502);
  mock.fail = '';
  const cold = await get(tile + '.png');
  const warm = await get(tile + '.png');
  assert.equal(cold.read('Document-Hits'), 0, 'failed draw did not publish metadata');
  assert.equal(warm.read('Document-Hits'), 2);
  assert.equal(cold.read('Upstream-Requests') - warm.read('Upstream-Requests'), 2);
  assert(cold.bytes.equals(reference) && warm.bytes.equals(reference));
  assert.equal((await get(base + 'overlap=0')).read('Document-Hits'), 0);
  assert.equal((await get(base + 'cache=off')).read('Document-Hits'), 0);
  assert.equal((await get(view)).read('Document-Hits'), 0);
  mock.fail = '/styles/';
  assert((await get(tile + '.png')).bytes.equals(reference));
  await get(base + 'cache=off', 502);
  mock.fail = '/tiles/';
  await get(tile + '.png', 502);
  console.log('Public style and TileJSON reuse, freshness and scope isolation passed');

  // Bearer auth and remote benchmark header helpers.
  assert.equal(await authorized(new Request('https://example.invalid/health'), undefined), true);
  assert.equal(await authorized(new Request('https://example.invalid/health'), 'secret-token'), false);
  assert.equal(
    await authorized(new Request('https://example.invalid/health', { headers: { Authorization: 'Bearer wrong' } }), 'secret-token'),
    false,
  );
  assert.equal(
    await authorized(new Request('https://example.invalid/health', { headers: { Authorization: 'Bearer secret-token' } }), 'secret-token'),
    true,
  );
  assert.deepEqual(authHeaders({}), {});
  assert.deepEqual(
    authHeaders({ BENCH_AUTH_TOKEN: 'tok', CF_ACCESS_CLIENT_ID: 'id', CF_ACCESS_CLIENT_SECRET: 'sec' }),
    { Authorization: 'Bearer tok', 'CF-Access-Client-Id': 'id', 'CF-Access-Client-Secret': 'sec' },
  );

  // Rolling Wasm fetcher verifies SHA-256 and strict commit checks.
  const payload = Buffer.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
  const digest = createHash('sha256').update(payload).digest('hex');
  let manifestBody = JSON.stringify({ commit: 'abc1234', sha256: digest, bytes: payload.byteLength });
  const server = createServer((req, res) => {
    if (req.url === '/wasm-main.json') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(manifestBody);
      return;
    }
    if (req.url === '/ml2drender_wasm.wasm') {
      res.writeHead(200, { 'content-type': 'application/wasm' });
      res.end(payload);
      return;
    }
    res.writeHead(404).end();
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const dir = mkdtempSync(join(tmpdir(), 'ml2d-fetch-wasm-'));
  try {
    const addr = server.address();
    assert(addr && typeof addr !== 'string');
    const baseUrl = `http://127.0.0.1:${addr.port}`;
    const outPath = join(dir, 'ml2drender_wasm.wasm');
    const fetched = await fetchWasm({ baseUrl, outPath, expectedCommit: 'abc1234', strictCommit: true });
    assert.equal(fetched.manifest.commit, 'abc1234');
    assert(readFileSync(outPath).equals(payload));
    await assert.rejects(
      fetchWasm({ baseUrl, outPath, expectedCommit: 'different', strictCommit: true }),
      /does not match expected commit/,
    );
    manifestBody = JSON.stringify({ commit: 'abc1234', sha256: '0'.repeat(64), bytes: payload.byteLength });
    await assert.rejects(fetchWasm({ baseUrl, outPath }), /SHA-256 mismatch/);
  } finally {
    server.close();
    rmSync(dir, { recursive: true, force: true });
  }
  console.log('Bearer auth, remote headers and rolling Wasm fetcher checks passed');
}
