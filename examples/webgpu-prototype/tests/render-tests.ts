// The GL JS render tests on WebGPU, with the references and limits of `pnpm test:render`:
//   node tests/render-tests.ts [id-substring-filter]
// Needs the fixtures. Set CHROME to use another executable, and JOBS for the number of pages.
import { execFileSync } from 'node:child_process';
import { existsSync, globSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';

const root = new URL('../../..', import.meta.url).pathname;
const frames = join(root, 'target/webgpu-frames');
const filter = process.argv.slice(2);
const cli = process.env.ML2D_CLI ?? join(root, 'target/release/ml2drender');
const run = (step: string) => {
  try {
    execFileSync(cli, ['render-tests', ...filter], { cwd: root, env: { ...process.env, ML2D_GPU: step }, stdio: ['ignore', 'pipe', 'inherit'], maxBuffer: 1 << 28 });
    return true;
  } catch (error) {
    // Cases that fail are in the report. Anything else is a crash.
    if ((error as { status?: number }).status !== 1) throw error;
    return false;
  }
};

rmSync(frames, { recursive: true, force: true });
run('frames');
const ids = globSync('**/frame.bin', { cwd: frames }).map(dirname).sort();
console.log(`${ids.length} frames`);

const server = await createServer({
  root: new URL('..', import.meta.url).pathname, logLevel: 'error', server: { port: 0 },
  plugins: [{
    name: 'frames',
    configureServer({ middlewares }) {
      middlewares.use('/frames', (request, response) => {
        const { pathname, search } = new URL(request.url!, 'http://localhost');
        const dir = join(frames, decodeURIComponent(pathname.slice(1)));
        if (request.method !== 'POST') {
          response.end(readFileSync(join(dir, search === '?json' ? 'frame.json' : 'frame.bin')));
          return;
        }
        const chunks: Buffer[] = [];
        request.on('data', chunk => chunks.push(chunk)).on('end', () => {
          writeFileSync(join(dir, 'pixels.rgba'), Buffer.concat(chunks));
          response.end();
        });
      });
    },
  }],
});
await server.listen();
const { CHROME, JOBS = '3' } = process.env;
const browser = await chromium.launch({
  ...(CHROME ? { executablePath: CHROME } : { channel: 'chrome' }), args: ['--enable-unsafe-webgpu'],
});
try {
  const queue = ids[Symbol.iterator]();
  await Promise.all(Array.from({ length: Number(JOBS) }, async (_, i) => {
    const page = await browser.newPage();
    await page.goto(new URL('tests/render-tests.html', server.resolvedUrls!.local[0]).href);
    await page.waitForFunction(() => !!window.draw);
    if (!i) console.log(`adapter: ${await page.evaluate(() => window.adapter())}, Chrome ${browser.version()}`);
    for (const id of queue) {
      const error = await page.evaluate(id => window.draw(id), id);
      if (error) writeFileSync(join(frames, id, 'error.txt'), `WebGPU: ${error}`);
    }
  }));
} finally {
  await browser.close();
  await server.close();
}
const passed = run('pixels');
if (!passed) process.exitCode = 1;
const summary = join(root, 'target/test-report/render-webgpu/summary.md');
mkdirSync(dirname(summary), { recursive: true });
if (existsSync(summary)) {
  const text = readFileSync(summary, 'utf8');
  console.log(text.split('\n').slice(0, 3).join('\n'), text.slice(text.indexOf('\n### Known failures')));
}
