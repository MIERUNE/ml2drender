import assert from 'node:assert/strict';
import test from 'node:test';
import { ResourceRequests, type ResourceResult } from '../src/resources.ts';

function request(pool: ResourceRequests, url = 'https://example.org/tile') {
  const { port1, port2 } = new MessageChannel();
  return new Promise<ResourceResult>((resolve) => {
    port1.onmessage = ({ data }) => {
      port1.close();
      resolve(data);
    };
    void pool.load(url, port2);
  });
}

test('workers share an in-flight fetch and receive independent bytes', async t => {
  const pool = new ResourceRequests();
  const fetch = t.mock.method(globalThis, 'fetch', async () => new Response(new Uint8Array([1, 2])));
  const [a, b] = await Promise.all([request(pool), request(pool)]);
  assert.equal(fetch.mock.callCount(), 1);
  assert.deepEqual(a, { bytes: new Uint8Array([1, 2]) });
  assert.deepEqual(b, a);
  assert.notEqual(a.bytes.buffer, b.bytes.buffer);
  await request(pool);
  assert.equal(fetch.mock.callCount(), 2);
});

test('missing tiles, failed fetches and style changes settle every caller', async t => {
  const pool = new ResourceRequests();
  t.mock.method(globalThis, 'fetch', async (url: string, { signal }: RequestInit) => {
    if (url === 'pending') return new Promise((_, reject) => signal!.addEventListener('abort', () => reject(signal!.reason)));
    return new Response(null, { status: Number(url) });
  });
  assert.deepEqual(await request(pool, '404'), { bytes: null });
  assert.match((await request(pool, '503')).error, /HTTP 503/);
  const pending = Promise.all([request(pool, 'pending'), request(pool, 'pending')]);
  pool.abort();
  for (const result of await pending) assert.match(result.error, /AbortError/);
});
