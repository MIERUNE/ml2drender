// Times from map.update() to the presented frame, for createBrowserMap on the CPU and with WebGPU.
// Run: node measure-browser-map.mjs [globe | style.json URL] [parcels] (default: parcels without network; globe: all over the world)
import { chromium } from 'playwright-core';
import { createServer } from 'vite';
import { execFileSync } from 'node:child_process';

const scene = process.argv[2] ?? 'parcels';
const counts = process.argv[3] ? [+process.argv[3]] : ['parcels', 'globe'].includes(scene) ? [2000, 50_000] : [0];
const server = await createServer({ root: import.meta.dirname, logLevel: 'error', server: { port: 0 } });
await server.listen();
/** Memory of Chrome's page and GPU processes, in MiB. */
function memory(pid) {
  const rows = execFileSync('ps', ['-axo', 'pid=,ppid=,rss=,command=']).toString().trim().split('\n').map(line => line.trim().split(/\s+/));
  const children = rows.filter(([, parent]) => +parent === pid);
  const sum = type => Math.round(children.filter(row => row.join(' ').includes(`--type=${type}`)).reduce((n, row) => n + +row[2], 0) / 1024);
  return { page: sum('renderer'), gpu: sum('gpu-process') };
}
for (const count of counts) for (const renderer of ['cpu', 'webgpu', 'webgpu', 'cpu']) {
  const browserServer = await chromium.launchServer({ channel: 'chrome', args: ['--enable-unsafe-webgpu'] });
  const browser = await chromium.connect(browserServer.wsEndpoint());
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 });
  await page.goto(new URL('tests/browser-map-measure.html', server.resolvedUrls.local[0]).href);
  await page.waitForFunction(() => window.measure);
  const result = await page.evaluate(args => window.measure(...args), [renderer, scene, count, 40]);
  console.log(JSON.stringify({ count, ...result, memory: memory(browserServer.process().pid) }));
  await browser.close();
  await browserServer.close();
}
await server.close();
