import { createMapSession } from '@ml2d/render';
import { serveWorkerSession } from '@ml2d/render/browser';

serveWorkerSession(self, host => createMapSession({
  ...host, immutable: true, queryable: true, progressive: true, symbolFadeDuration: 180,
}));
