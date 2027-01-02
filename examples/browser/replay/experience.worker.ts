import { createMapSession, serveWorkerSession } from '@ml2d/render';

serveWorkerSession(self, host => createMapSession({
  ...host, immutable: true, queryable: true, progressive: true, symbolFadeDuration: 180,
}));
