import { authorized } from './auth.ts';
import { serve } from './worker.ts';

interface Env {
  ENABLE_BENCH_CONTROLS: string;
  GLYPH_BATCH_URL?: string;
  AUTH_TOKEN?: string;
}

export default {
  async fetch(request: Request, env: Env) {
    if (!(await authorized(request, env.AUTH_TOKEN))) {
      return new Response('Unauthorized', { status: 401, headers: { 'WWW-Authenticate': 'Bearer' } });
    }
    return serve(request, env.ENABLE_BENCH_CONTROLS === '1', undefined, env.GLYPH_BATCH_URL);
  },
};
