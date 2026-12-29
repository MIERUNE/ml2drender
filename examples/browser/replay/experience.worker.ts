import { createMapSession, serveWorkerSession } from '@ml2drender/wasm';

serveWorkerSession(self, host => createMapSession({
  ...host, immutable: true, queryable: true, progressive: true, symbolFadeDuration: 180,
}));
