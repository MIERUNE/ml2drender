// Compares software WebGL with the shim on one scenario, in fresh headless browsers.
// `webgl+fade` keeps GL JS's default label fades and paint transitions. The other modes turn both off.
//
// Usage: pnpm --filter @ml2drender/testing bench [--samples 5] [--workers 1] [--modes webgl+fade,webgl,none,settled] [--out dir]
//   Needs `pnpm fixtures`, `pnpm build:wasm` and `playwright-core install chromium-headless-shell`.
//   CHROMIUM_PATH uses another Chromium. Pin the process to fewer cores with taskset (Linux).
import {execFileSync} from 'node:child_process';
import {mkdirSync, readdirSync, readFileSync, writeFileSync} from 'node:fs';
import {availableParallelism} from 'node:os';
import {join} from 'node:path';
import {parseArgs} from 'node:util';
import {chromium} from 'playwright-core';
import type {Result, Step} from './page.ts';
import {script, serve} from './server.ts';
import type {Stats} from '../src/shim.ts';

const {values: options} = parseArgs({options: {
  samples: {type: 'string', default: '5'},
  workers: {type: 'string', default: '1'},
  modes: {type: 'string', default: 'webgl+fade,webgl,none,settled'},
  out: {type: 'string', default: ''},
}});
const samples = Number(options.samples);
const workers = Number(options.workers);
const modes = options.modes.split(',');
const TIMEOUT_MS = 90_000;
/** 0.1% of the screenshot. Glyph and line edges differ in about 50 pixels. */
const MAX_DIFFERENT_PIXELS = 1000;
const known = ['webgl+fade', 'webgl', 'none', 'settled'];
if (modes.some((mode) => !known.includes(mode))) throw new Error(`--modes takes ${known.join(', ')}`);

/** CPU seconds used so far by a process and its descendants. */
function cpuSeconds(root: number): number {
  const rows: {pid: number; parent: number; seconds: number}[] = [];
  if (process.platform === 'linux') {
    const ticks = Number(execFileSync('getconf', ['CLK_TCK'], {encoding: 'utf8'}));
    for (const pid of readdirSync('/proc').filter((name) => /^\d+$/.test(name))) {
      let stat: string;
      try { stat = readFileSync(`/proc/${pid}/stat`, 'utf8'); } catch { continue; } // It has exited.
      // Fields after the command name, which may contain spaces: state, ppid, ..., utime (11), stime (12).
      const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      rows.push({pid: Number(pid), parent: Number(fields[1]), seconds: (Number(fields[11]) + Number(fields[12])) / ticks});
    }
  } else {
    for (const line of execFileSync('ps', ['-axo', 'pid=,ppid=,time='], {encoding: 'utf8'}).trim().split('\n')) {
      const [pid, parent, time] = line.trim().split(/\s+/);
      rows.push({pid: Number(pid), parent: Number(parent), seconds: time.split(':').reduce((sum, part) => sum * 60 + Number(part), 0)});
    }
  }
  const family = new Set([root]);
  for (let size = 0; size !== family.size;) {
    size = family.size;
    for (const row of rows) if (family.has(row.parent)) family.add(row.pid);
  }
  return rows.reduce((sum, row) => sum + (family.has(row.pid) ? row.seconds : 0), 0);
}

// GL JS can report idle before the software GL has finished. A screenshot waits for the rest, so
// one follows each part of the scenario. The first two do not depend on the animation.
const SCENARIO: (Step | 'shot 1' | 'shot 2' | 'shot 3')[] = ['load', 'shot 1', '5 jumps', '3 edits', 'shot 2', '1 s ease', 'shot 3'];
const STILL = SCENARIO.slice(0, SCENARIO.indexOf('1 s ease'));

interface Sample {ms: Record<string, number>; cpu: number; result: Result; pngs: Buffer[]}

const server = await serve();
const shim = (await script('src/shim.ts')).replaceAll(/^export /gm, '');

let version = '';

async function sample(mode: string): Promise<Sample> {
  // SwiftShader is what headless Chromium uses on a machine without a GPU. Ask for it by name
  // so that a developer's GPU does not take part.
  const launched = await chromium.launchServer({
    executablePath: process.env.CHROMIUM_PATH,
    args: ['--use-angle=swiftshader', '--enable-unsafe-swiftshader'],
  });
  try {
    const browser = await chromium.connect(launched.wsEndpoint());
    const page = await browser.newPage({viewport: {width: 1280, height: 720}});
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()); });
    const real = mode.startsWith('webgl');
    if (!real) {
      await page.addInitScript({content: `(() => { ${shim}
        window.shimStats = {draws: 0, drawMs: 0, errors: []};
        install(${JSON.stringify(mode)}, '/renderer.wasm', window.shimStats); })();`});
    }
    await page.goto(`${server.origin}/bench/page.html?fade=${mode === 'webgl+fade' ? 300 : 0}`);
    await page.waitForFunction('window.bench');
    const pid = launched.process().pid!;
    const before = cpuSeconds(pid);
    version = browser.version();
    let timer: NodeJS.Timeout | undefined;
    const ms: Record<string, number> = {};
    const pngs: Buffer[] = [];
    const scenario = async () => {
      for (const step of SCENARIO) {
        if (step.startsWith('shot')) {
          const start = performance.now();
          pngs.push(await page.screenshot());
          ms[step] = performance.now() - start;
        } else {
          ms[step] = await page.evaluate((name) => window.bench.run(name), step as Step);
        }
      }
    };
    await Promise.race([
      scenario(),
      new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error(`${mode}: timed out. ${errors.join('; ')}`)), TIMEOUT_MS); }),
    ]).finally(() => clearTimeout(timer));
    const cpu = (cpuSeconds(pid) - before) * 1000;
    const result = await page.evaluate(() => window.bench.result());
    const stats = await page.evaluate('window.shimStats') as Stats | undefined;
    if (errors.length || stats?.errors.length) throw new Error(`${mode}: ${[...errors, ...stats?.errors ?? []].join('; ')}`);
    if (real !== result.renderer.includes('SwiftShader')) throw new Error(`${mode}: unexpected renderer ${result.renderer}`);
    if (mode === 'settled' && !stats?.draws) throw new Error('settled: ml2drender did not draw');
    ms.total = SCENARIO.reduce((sum, step) => sum + ms[step], 0);
    return {ms, cpu, result, pngs};
  } finally {
    await launched.close();
  }
}

async function differentPixels(a: Buffer, b: Buffer): Promise<number> {
  const browser = await chromium.launch({executablePath: process.env.CHROMIUM_PATH});
  try {
    const page = await browser.newPage();
    await page.goto(`${server.origin}/bench/page.html`);
    await page.waitForFunction('window.bench');
    const urls = [a, b].map((png) => `data:image/png;base64,${png.toString('base64')}`) as [string, string];
    return await page.evaluate(([left, right]) => window.bench.differentPixels(left, right), urls);
  } finally {
    await browser.close();
  }
}

const median = (values: number[]) => values.toSorted((a, b) => a - b)[values.length >> 1];
const all = new Map<string, Sample[]>(modes.map((mode) => [mode, []]));
try {
  // Every round runs each mode, starting from a different one.
  for (let round = 0; round < samples; round++) {
    for (let i = 0; i < modes.length; i++) {
      const mode = modes[(round + i) % modes.length];
      all.get(mode)!.push(...await Promise.all(Array.from({length: workers}, () => sample(mode))));
    }
  }

  const results = [...all.values()].flat().map(({result}) => `${result.features} features, ${result.hit} hit`);
  if (new Set(results).size !== 1) throw new Error(`feature queries differ between modes: ${[...new Set(results)].join(' / ')}`);

  const columns = Object.keys(all.get(modes[0])![0].ms);
  const lines = [
    `### ${availableParallelism()} cores, ${workers} parallel browser${workers > 1 ? 's' : ''}, ${samples * workers} samples`,
    '',
    `Chromium ${version}. Median milliseconds. CPU is all browser processes. Every mode returned ${results[0]}.`,
    '',
    `| Mode | ${columns.join(' | ')} | CPU |`,
    `|---|${'---:|'.repeat(columns.length + 1)}`,
  ];
  for (const [mode, runs] of all) {
    lines.push(`| ${mode} | ${columns.map((c) => Math.round(median(runs.map((r) => r.ms[c])))).join(' | ')} | ${Math.round(median(runs.map((r) => r.cpu)))} |`);
  }
  const [webgl, settled] = [all.get('webgl'), all.get('settled')];
  const different: number[] = [];
  if (webgl && settled) {
    for (const [i, png] of webgl[0].pngs.entries()) different.push(await differentPixels(png, settled[0].pngs[i]));
    lines.push('', `The \`webgl\` and \`settled\` screenshots differ in ${different.join(', ')} of ${1280 * 720} pixels.`);
  }
  if (webgl) {
    const sum = (steps: string[]) => (s: Sample) => steps.reduce((total, step) => total + s.ms[step], 0);
    const measures: [string, (s: Sample) => number][] = [
      ['load + shot 1', sum(['load', 'shot 1'])],
      ['all before the animation', sum(STILL)],
      ['animation + shot 3', sum(['1 s ease', 'shot 3'])],
      ['total', (s) => s.ms.total],
      ['CPU', (s) => s.cpu],
    ];
    lines.push('', `| Times faster than webgl | ${measures.map(([name]) => name).join(' | ')} |`, `|---|${'---:|'.repeat(measures.length)}`);
    for (const [mode, runs] of all) {
      if (mode === 'webgl') continue;
      lines.push(`| ${mode} | ${measures.map(([, of]) => (median(webgl.map(of)) / median(runs.map(of))).toFixed(2)).join(' | ')} |`);
    }
  }
  const report = `${lines.join('\n')}\n`;
  console.log(report);
  if (options.out) {
    mkdirSync(options.out, {recursive: true});
    writeFileSync(join(options.out, 'report.md'), report);
    writeFileSync(join(options.out, 'samples.json'), JSON.stringify([...all].map(([mode, runs]) => ({mode, runs: runs.map(({ms, cpu}) => ({ms, cpu}))})), null, 1));
    for (const [mode, [first]] of all) first.pngs.forEach((png, i) => writeFileSync(join(options.out, `${mode}-${i + 1}.png`), png));
  }
  if (different.some((count) => count > MAX_DIFFERENT_PIXELS)) throw new Error(`settled: ${different.join(', ')} pixels differ from WebGL`);
} finally {
  server.close();
}
