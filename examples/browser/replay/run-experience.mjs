import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';

function report({ pixelRatio, cold, motion, stability, peakWasmBytes, largePanPeakBytes, worker }) {
  const mib = bytes => (bytes / 1048576).toFixed(1);
  console.log(`\n### Berlin Bright · DPR ${pixelRatio}\n`);
  console.log(`First map ${cold.firstMapPaint.toFixed(1)} ms · First text query after glyph delivery ${cold.firstLabel.toFixed(1)} ms · Complete ${cold.complete.toFixed(1)} ms`);
  console.log(`\nFirst glyph request ${cold.firstGlyphRequest.toFixed(1)} ms · First glyph response ${cold.firstGlyphResponse.toFixed(1)} ms · ${cold.frames} frames · ${cold.drawMs.toFixed(1)} ms drawing during load`);
  console.log(`\nSymbols shown ${stability.shown} · Withdrawn ${stability.withdrawn} · Returned ${stability.returned}`);
  console.log(`\nWorker pan response p50 / p95 / p99 (ms) · ${[worker.p50, worker.p95, worker.p99].map(n => n.toFixed(1)).join(' / ')}`);
  console.log(`\n${worker.inputs} inputs · ${worker.draws} draws · ${worker.displayed} positions shown · ${worker.superseded} superseded · ${worker.requests} requests · First east tile request ${worker.eastRequestMs.toFixed(1)} ms after crossing`);
  console.log(`\nPeak Wasm ${mib(peakWasmBytes)} MiB` + (largePanPeakBytes ? ` · After 1440 × 800 pan ${mib(largePanPeakBytes)} MiB` : ''));
  console.log('\n| Motion | p50 ms | p95 ms | p99 ms | Overrun ms | Estimated missed refreshes at 60 Hz |');
  console.log('|---|---:|---:|---:|---:|---:|');
  for (const { phase, p50, p95, p99, overrun, missed } of motion) {
    console.log(`| ${phase} | ${[p50, p95, p99, overrun].map(n => n.toFixed(1)).join(' | ')} | ${missed} |`);
  }
}

const server = await createServer({
  root: fileURLToPath(new URL('../../../', import.meta.url)),
  configFile: false, logLevel: 'error', server: { host: '127.0.0.1', port: 0, hmr: false },
  optimizeDeps: { entries: ['examples/browser/replay/experience.html'] },
});
let browser;
try {
  await server.listen();
  const { CHROME } = process.env;
  browser = await chromium.launch(CHROME ? { executablePath: CHROME } : { channel: 'chrome' });
  const url = new URL('examples/browser/replay/experience.html', server.resolvedUrls.local[0]);
  for (const pixelRatio of [1, 2]) {
    const page = await browser.newPage({ deviceScaleFactor: pixelRatio });
    page.on('pageerror', error => console.error(error));
    await page.goto(url.href);
    const result = await page.evaluate(async ratio => {
      // Each replay has one instance. Wasm linear memory can grow but cannot shrink.
      const instantiate = WebAssembly.instantiate;
      let memory;
      WebAssembly.instantiate = async (...args) => {
        const result = await instantiate(...args);
        if (args[0] instanceof WebAssembly.Module) memory = result.exports.memory;
        return result;
      };
      const bytes = () => memory.buffer.byteLength;
      const run = await window.replay(ratio, false, bytes);
      const { stability } = await window.replay(ratio, true, bytes);
      return { ...run, stability, worker: await window.workerPan(ratio) };
    }, pixelRatio);
    if (process.argv.includes('--markdown')) report(result);
    else console.log(JSON.stringify({ chrome: browser.version(), ...result },
      (_, value) => typeof value === 'number' ? Math.round(value * 10) / 10 : value));
    await page.close();
  }
} finally {
  await browser?.close();
  await server.close();
}
