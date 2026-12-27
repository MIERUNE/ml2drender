import { serve } from './worker.ts';

interface Env {
  ENABLE_BENCH_CONTROLS: string;
  GLYPH_BATCH_URL?: string;
}

export default {
  fetch(request: Request, env: Env) {
    return serve(request, env.ENABLE_BENCH_CONTROLS === '1', undefined, env.GLYPH_BATCH_URL);
  },
};
