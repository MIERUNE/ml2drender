import assert from 'node:assert/strict';
import test from 'node:test';
import { resourceLoader } from '../src/resource-cache.ts';

const headers = { 'cache-control': 'public, max-age=60' };

test('reuse is per style and capped at five seconds or the remaining lifetime', async t => {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const fetch = t.mock.method(globalThis, 'fetch', async (url: string) =>
    new Response('ok', { headers: { ...headers, age: url === 'old' ? '59' : '0' } }));
  const load = resourceLoader();
  const first = await load('tile');
  const old = await load('old');
  now = 999;
  assert.equal(await load('old'), old);
  now = 1000;
  assert.notEqual(await load('old'), old);
  now = 4999;
  assert.equal(await load('tile'), first);
  assert.notEqual(await resourceLoader()('tile'), first);
  now = 5000;
  assert.notEqual(await load('tile'), first);
  assert.equal(fetch.mock.callCount(), 5);
});

test('skip uncacheable responses and preserve 404 and error handling', async t => {
  const load = resourceLoader();
  t.mock.method(globalThis, 'fetch', async (url: string) => {
    if (url === '404' || url === '500') return new Response(null, { status: Number(url) });
    return new Response('ok', { headers: url === 'vary' ? { ...headers, vary: 'Cookie' } : { 'cache-control': url } });
  });
  for (const url of ['', 'no-store, max-age=60', 'private, max-age=60', 'no-cache, max-age=60',
    'max-age=0', 'max-age=1, max-age=60', 'vary']) {
    assert.notEqual(await load(url), await load(url));
  }
  assert.equal(await load('404'), null);
  await assert.rejects(load('500'), /HTTP 500/);
});

test('evict least recently used bytes and bypass oversized responses', async t => {
  const load = resourceLoader();
  t.mock.method(globalThis, 'fetch', async (url: string) =>
    new Response(new Uint8Array((url === 'big' ? 4 : 1) * 1024 * 1024), { headers }));
  const a = await load('a');
  const b = await load('b');
  await load('c');
  assert.equal(await load('a'), a);
  await load('d');
  assert.notEqual(await load('big'), await load('big'));
  assert.equal(await load('a'), a);
  assert.notEqual(await load('b'), b);
});

test('cancelled response bodies do not enter the worker cache', async t => {
  const controller = new AbortController();
  const load = resourceLoader();
  let calls = 0;
  t.mock.method(globalThis, 'fetch', async (_: string, options: RequestInit) => {
    if (++calls === 1) {
      assert.equal(options.signal, controller.signal);
      controller.abort();
    }
    return new Response('ok', { headers });
  });
  await assert.rejects(load('tile', controller.signal), { name: 'AbortError' });
  await load('tile');
  assert.equal(calls, 2);
});
