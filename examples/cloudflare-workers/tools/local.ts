// Start the real Worker with a loopback-only mock upstream. CI uses ephemeral ports.
import { createServer } from 'node:net';
import { once } from 'node:events';
import { resolve } from 'node:path';
import { spawn } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import { upstream } from './upstream.ts';

async function port() {
  const s = createServer().listen(0, '127.0.0.1');
  await once(s, 'listening');
  const a = s.address();
  s.close();
  if (!a || typeof a === 'string') throw Error('No port');
  return a.port;
}

const mode = process.argv[2];
if (mode === 'bench' && process.argv[3]) {
  await (await import('./bench.ts')).bench(process.argv[3]);
} else {
  await run();
}

async function run() {
  const mock = await upstream();
  const listen = mode === 'dev' ? Number(process.env.PORT ?? 8787) : await port();
  const url = 'http://127.0.0.1:' + listen;
  const inspector = await port();
  const worker = spawn(process.execPath, [
    'node_modules/wrangler/bin/wrangler.js', 'dev', '--local', '-c', 'wrangler.local.jsonc',
    '--ip', '127.0.0.1', '--port', String(listen), '--inspector-port', String(inspector),
    '--var', 'MOCK_PORT:' + mock.port, '--log-level', 'error', '--no-show-interactive-dev-session',
  ], { stdio: ['ignore','inherit','inherit'], env: {
    ...process.env, WRANGLER_SEND_METRICS: 'false',
    WRANGLER_REGISTRY_PATH: resolve('.wrangler', 'registry-' + listen),
    WRANGLER_LOG_PATH: resolve('.wrangler', 'logs'),
  } });
  const exited = once(worker, 'exit');
  const stop = () => { worker.kill(); };
  process.once('SIGINT', stop);
  process.once('SIGTERM', stop);
  try {
    for (let i = 0; ; i++) {
      if (i >= 150 || worker.exitCode !== null) throw Error('Wrangler failed to start');
      const res = await fetch(url + '/health', { signal: AbortSignal.timeout(1000) }).catch(() => undefined);
      if (res?.ok && (await res.json() as { wasm: boolean }).wasm) break;
      await delay(100);
    }
    console.error('Local workerd', url, mock.state.lag);
    if (mode === 'test') await (await import('./test.ts')).test(url, mock.state);
    else if (mode === 'bench') await (await import('./bench.ts')).bench(url);
    else if (mode === 'memory') await (await import('./memory.ts')).memory(url, inspector);
    else await exited;
  } finally {
    stop();
    mock.close();
    await exited;
  }
}
