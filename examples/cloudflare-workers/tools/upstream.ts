import { createServer } from 'node:http';
import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';
import { glyphs, resource, style } from './fixtures.ts';

export async function upstream() {
  const state = {
    metadata: process.env.METADATA_MS !== undefined,
    lag: { metadata: 0, tiles: 5, dem: 15, glyphs: 25, sprites: 2 },
    alternate: false, alternateStyle: false, fail: '', code: 404, cancelled: new Set<number>(), batches: 0, requested: [] as number[],
  };
  for (const key of Object.keys(state.lag) as (keyof typeof state.lag)[]) {
    const ms = Number(process.env[key.toUpperCase() + '_MS'] ?? state.lag[key]);
    if (!Number.isFinite(ms) || ms < 0 || ms > 60_000) throw Error('Invalid delay for ' + key);
    state.lag[key] = ms;
  }
  const server = createServer(async (req, res) => {
    const path = req.url!;
    try {
      if (state.fail && path.startsWith(state.fail)) { res.writeHead(state.code).end(); return; }
      if (state.metadata && (path.startsWith('/styles/') || path === '/planet')) {
        if (state.lag.metadata) await delay(state.lag.metadata);
        res.setHeader('Cache-Control', 'public, max-age=300');
        const doc = style(origin, path.endsWith('/bright'));
        const sources = { ...doc.sources, place: { type: 'vector', url: origin + '/planet' } };
        res.end(JSON.stringify(path === '/planet' ? doc.sources.place : { ...doc, sources }));
        return;
      }
      if (path.startsWith('/styles/')) {
        res.end(JSON.stringify(style(origin, state.alternateStyle || path.endsWith('/bright'))));
        return;
      }
      if (path === '/batch' && req.method === 'POST') {
        let body = '';
        for await (const chunk of req) {
          body += chunk;
          if (body.length > 65536) throw Error('Large batch');
        }
        const requests: {font: string; codepoints: number[]}[] = JSON.parse(body);
        const id = ++state.batches;
        res.on('close', () => { if (!res.writableEnded) state.cancelled.add(id); });
        state.requested = requests.flatMap(r => r.codepoints);
        const data = requests.flatMap(({ font, codepoints }) => {
          if (font !== 'Test' || codepoints.length > 256) throw Error('Unexpected font request');
          const bytes = glyphs(codepoints), length = Buffer.alloc(4);
          length.writeUInt32LE(bytes.length);
          return [length, bytes];
        });
        await delay(state.lag.glyphs);
        res.end(Buffer.concat(data));
        return;
      }
      const kind = path.startsWith('/fonts/') ? 'glyphs' : path.startsWith('/tiles/') ? 'tiles'
        : path.startsWith('/dem/') ? 'dem' : 'sprites';
      const data = resource(path, state.alternate, process.env.SNAPSHOT);
      await delay(state.lag[kind]);
      if (!data) res.writeHead(404);
      res.end(data);
    } catch {
      res.writeHead(500).end();
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const address = server.address();
  if (!address || typeof address === 'string') throw Error('No HTTP port');
  const origin = 'http://127.0.0.1:' + address.port;
  return { state, port: address.port, close() { server.close(); server.closeAllConnections(); } };
}
