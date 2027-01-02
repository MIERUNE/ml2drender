// Sample the Worker isolate, not the Node process running the load generator.
import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';

type Heap = { usedSize: number; embedderHeapUsedSize: number; backingStorageSize: number };

async function heapUsage(socket: WebSocket, id: number): Promise<Heap> {
  const signal = AbortSignal.timeout(10_000);
  socket.send(JSON.stringify({ id, method: 'Runtime.getHeapUsage' }));
  for (;;) {
    const [event] = await once(socket, 'message', { signal });
    const reply = JSON.parse(event.data);
    if (reply.id !== id) continue;
    const heap = reply.result as Heap | undefined;
    if (!heap || ![heap.usedSize, heap.embedderHeapUsedSize, heap.backingStorageSize].every(Number.isFinite)) {
      throw Error('Missing workerd heap counters');
    }
    const { usedSize, embedderHeapUsedSize, backingStorageSize } = heap;
    return { usedSize, embedderHeapUsedSize, backingStorageSize };
  }
}

export async function memory(url: string, inspector: number) {
  const count = Number(process.argv[3] ?? 4);
  if (![1, 4, 8].includes(count)) throw Error('Choose 1, 4 or 8 concurrent requests');
  // Wrangler checks the Origin of connections to its local inspector.
  // @ts-expect-error Node supports request headers here, unlike the DOM constructor.
  const socket = new WebSocket('ws://127.0.0.1:' + inspector + '/ws', { headers: { Origin: url } });
  let id = 0;
  const sample = () => heapUsage(socket, ++id);
  try {
    await once(socket, 'open', { signal: AbortSignal.timeout(10_000) });
    const baseline = await sample();
    const rounds = [];
    // Keep the request mix, order and total work fixed across concurrency levels.
    for (let round = 0; round < 80 / count; round++) {
      const burst = Array.from({ length: count }, async (_, j) => {
        const i = (round * count + j) % 8;
        const path = i % 2
          ? '/static?center=139.76,35.68&zoom=14&width=512&height=512&ratio=2'
          : '/tiles/liberty/14/' + (14552 + i) + '/6452@2x.png';
        const res = await fetch(url + path, { signal: AbortSignal.timeout(30_000), redirect: 'error' });
        if (!res.ok || res.headers.get('content-type') !== 'image/png' || !(await res.arrayBuffer()).byteLength) {
          throw Error('Expected a PNG from ' + path + ', got ' + res.status);
        }
        const active = Number(res.headers.get('X-Active-At-Start'));
        const wasmMiB = Number(res.headers.get('X-Wasm-Memory-MiB'));
        if (!(active > 0 && wasmMiB > 0)) throw Error('Missing local Worker measurements');
        return { active, wasmMiB };
      });
      let done = false;
      const responses = Promise.all(burst).finally(() => { done = true; });
      const samples: Heap[] = [];
      const poll = async () => {
        while (!done) {
          samples.push(await sample());
          await delay(10);
        }
      };
      const [results] = await Promise.all([responses, poll()]);
      const end = await sample();
      samples.push(end);
      rounds.push({
        round: round + 1, active: Math.max(...results.map(r => r.active)),
        wasmMiB: Math.max(...results.map(r => r.wasmMiB)), samples: samples.length,
        peak: {
          usedSize: Math.max(...samples.map(s => s.usedSize)),
          embedderHeapUsedSize: Math.max(...samples.map(s => s.embedderHeapUsedSize)),
          backingStorageSize: Math.max(...samples.map(s => s.backingStorageSize)),
        },
        end,
      });
    }
    await delay(1000);
    console.log(JSON.stringify({ count, baseline, rounds, idle: await sample() }, null, 2));
  } finally {
    socket.close();
  }
}
