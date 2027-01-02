// One workload on base and head. The test-only observer runs in a separate build.
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {appendFileSync, copyFileSync, existsSync, mkdirSync, mkdtempDisposableSync, readFileSync, readdirSync, symlinkSync, writeFileSync} from 'node:fs';
import {cpus, tmpdir} from 'node:os';
import {dirname, join, resolve} from 'node:path';
import {gzipSync} from 'node:zlib';

const root = resolve(import.meta.dirname, '..');
const example = 'crates/core/examples/cache_replay.rs';
const camera = 'crates/core/examples/support/camera.rs';
const revision = (cwd: string) => execFileSync('git', ['rev-parse', 'HEAD'], {cwd, encoding: 'utf8'}).trim();

function prepare(source: string, dir: string) {
  mkdirSync(join(dir, 'crates/core/examples/support'), {recursive: true});
  for (const file of ['Cargo.toml', 'Cargo.lock', 'crates/core/Cargo.toml']) {
    copyFileSync(join(source, file), join(dir, file));
  }
  // Cargo validates explicitly declared examples even when building only cache_replay.
  // Older revisions may lack the SIMD build script or the feature-gated example.
  for (const file of ['crates/core/build.rs', 'crates/core/examples/measure_batch.rs']) {
    if (existsSync(join(source, file))) copyFileSync(join(source, file), join(dir, file));
  }
  for (const crate of readdirSync(join(source, 'crates'))) {
    if (crate !== 'core') symlinkSync(join(source, 'crates', crate), join(dir, 'crates', crate), 'dir');
  }
  symlinkSync(join(source, 'crates/core/src'), join(dir, 'crates/core/src'), 'dir');
  copyFileSync(join(root, camera), join(dir, camera));
  // The base can have another crate name, such as ml2drender.
  const manifest = readFileSync(join(dir, 'crates/core/Cargo.toml'), 'utf8');
  const crate = manifest.match(/^name = "(.+)"$/m)![1].replaceAll('-', '_');
  writeFileSync(join(dir, example), readFileSync(join(root, example), 'utf8').replaceAll('ml2d_render::', crate + '::'));
  return dir;
}

function build(dir: string, wasm: boolean): string {
  const output = execFileSync('cargo', [
    'build', '--locked', '--manifest-path', join(dir, 'crates/core/Cargo.toml'),
    '--target-dir', join(dir, 'target'), '--message-format=json', '--example', 'cache_replay',
    ...(wasm ? ['--target', 'wasm32-unknown-unknown', '--profile', 'wasm'] : ['--release']),
  ], {cwd: root, stdio: ['ignore', 'pipe', 'inherit'], encoding: 'utf8', maxBuffer: 16 * 1024 * 1024});
  for (const line of output.trim().split('\n')) {
    const item = JSON.parse(line);
    if (item.reason === 'compiler-artifact' && item.target.name === 'cache_replay' && item.executable) {
      return item.executable;
    }
  }
  throw Error('Missing replay binary');
}

type Frame = [phase: string, ns: number, pending: boolean, pages: number | null];
type Pair = {base: Frame[], head: Frame[]};
type Trace = {frame: number, phase: string, pending: boolean}[];

function runner(file: string, wasm: boolean): () => Frame[] {
  if (!wasm) return () => JSON.parse(execFileSync(file, {encoding: 'utf8'}));
  const module = new WebAssembly.Module(readFileSync(file));
  return () => {
    let raw = '';
    const instance = new WebAssembly.Instance(module, {bench: {
      now: () => performance.now(),
      report(ptr: number, len: number) {
        const mem = instance.exports.memory as WebAssembly.Memory;
        raw = new TextDecoder().decode(new Uint8Array(mem.buffer, ptr, len));
      },
    }});
    (instance.exports.run_replay as () => void)();
    return JSON.parse(raw);
  };
}

export function compare(before: () => Frame[], after: () => Frame[], trace: Trace, wasm: boolean) {
  if (!trace.length) throw Error('Empty trace');
  const pairs: Pair[] = [];
  before();
  after();
  for (let i = 0; i < 20; i++) {
    const [base, head] = i % 2 ? [after(), before()].reverse() : [before(), after()];
    for (const rows of [base, head]) {
      if (rows.length !== trace.length) throw Error('Incomplete replay');
      for (const [j, [phase, ns, pending, pages]] of rows.entries()) {
        if (j !== trace[j].frame || phase !== trace[j].phase || !Number.isFinite(ns) || ns <= 0 ||
          typeof pending !== 'boolean' || (wasm ? !Number.isSafeInteger(pages) || !pages || pages < 0 : pages !== null)) {
          throw Error('Invalid frame ' + j);
        }
        if (rows === head && pending !== trace[j].pending) throw Error('Fade differs from diagnostic frame ' + j);
      }
    }
    pairs.push({base, head});
  }
  return pairs;
}

export function stats(pairs: Pair[], phase?: string) {
  const select = (rows: Frame[]) => rows.filter(row => !phase || row[0] === phase).map(row => row[1]);
  const sum = (ns: number[]) => ns.reduce((a, b) => a + b);
  const percentile = (values: number[], q: number) => values.sort((a,b) => a-b)[Math.ceil(values.length * q) - 1];
  const times = (side: keyof Pair) => {
    const ns = pairs.flatMap(pair => select(pair[side]));
    return [.5, .95, .99].map(q => Math.round(percentile(ns, q)));
  };
  const deltas = pairs.map(p => 100 * (sum(select(p.head)) / sum(select(p.base)) - 1)).sort((a,b) => a-b);
  const delta = (deltas[Math.floor((deltas.length - 1) / 2)] + deltas[Math.floor(deltas.length / 2)]) / 2;
  const slower = deltas.filter(d => d > 0).length;
  // The middle half of the paired deltas exposes noisy runs even when the median is near zero.
  const q25 = deltas[Math.ceil(deltas.length * 0.25) - 1];
  const q75 = deltas[Math.ceil(deltas.length * 0.75) - 1];
  return {baseNs: times('base'), headNs: times('head'), delta, q25, q75, slower};
}

// The head is checked against its own diagnostic trace during compare(). Older
// revisions can legitimately change when a fade ends. Keep those samples for
// inspection, but do not present a speedup for different amounts of work.
export function fadeDifferences(pairs: Pair[]) {
  return pairs[0].head.flatMap(([phase, , pending], frame) => {
    const count = pairs.filter(p => p.base[frame][2] !== p.head[frame][2]).length;
    return count ? [{frame, phase, headPending: pending, count}] : [];
  });
}

export function changeLabel(row: ReturnType<typeof stats>, fades: ReturnType<typeof fadeDifferences>, phase?: string) {
  const changed = fades.filter(f => phase === undefined || f.phase === phase);
  if (changed.length) {
    const frames = changed.map(f => f.frame + ' (' + f.count + ' pairs)');
    return 'Fade differs at frame ' + frames.join(', ');
  }
  return row.delta.toFixed(2) + '% [' + row.q25.toFixed(2) + '%, ' + row.q75.toFixed(2) + '%] (' +
    row.slower + '/20 slower)';
}

if (import.meta.main) {
  if (process.argv.length !== 4) throw Error('Usage: node scripts/bench-cache.ts <base> <output.json>');
  const base = resolve(process.argv[2]);
  const baseSha = revision(base);
  const headSha = revision(root);
  const output = execFileSync('cargo', ['test', '--locked', '-p', 'ml2d-render', '--lib',
    'cache_replay_matches', '--', '--nocapture'], {
    cwd: root, encoding: 'utf8', env: {...process.env, ML2D_CACHE_TRACE: '1'},
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  const line = output.split('\n').find(l => l.startsWith('CACHE_TRACE='));
  if (!line) throw Error('Missing test-build cache counters');
  const trace = JSON.parse(line.slice(12)) as (Trace[number] & {
    bucketEvictions: number, returningBuckets: number, bucketBufferBytes: number, glyphBitmapBytes: number
  })[];
  using temp = mkdtempDisposableSync(join(tmpdir(), 'ml2d-replay-'));
  const dirs = [prepare(base, join(temp.path, 'base')), prepare(root, join(temp.path, 'head'))];
  const summary = ['# Cache replay (informational)', '', baseSha + ' → ' + headSha,
    '', '20 alternating pairs. Frame percentiles in µs. Changes use paired total times per phase.',
    'Each change shows the median and [p25, p75]. Check the same-binary spread before interpreting differences.', '',
    '| Target / phase | Base p50 / p95 / p99 | Head p50 / p95 / p99 | Change | Same binary A/A |',
    '|---|---:|---:|---:|---:|'];
  const lanes = [];
  for (const wasm of [false,true]) {
    const mode = wasm ? 'wasm-simd128' : 'native';
    const binaries = dirs.map(dir => build(dir, wasm));
    const before = runner(binaries[0],wasm);
    const after = runner(binaries[1],wasm);
    // Keep A/A from warming just the candidate before the comparison.
    const pairs = compare(before, after, trace, wasm);
    const controls = compare(runner(binaries[1],wasm), runner(binaries[1],wasm), trace, wasm);
    const fades = fadeDifferences(pairs);
    const controlFades = fadeDifferences(controls);
    if (controlFades.length) throw Error(mode + ' A/A fade mismatch at frame ' + controlFades[0].frame);
    const sizes = binaries.map(path => {
      const bytes = readFileSync(path);
      return {bytes: bytes.length, gzip: gzipSync(bytes).length};
    });
    lanes.push({mode, sizes, pairs, controls, fadeDifferences: fades});
    for (const phase of [undefined, ...new Set(trace.map(t => t.phase))]) {
      const row = stats(pairs,phase);
      const aa = stats(controls,phase);
      const us = (v: number[]) => v.map(ns => (ns/1000).toFixed(1)).join(' / ');
      summary.push('| ' + [mode + ' / ' + (phase ?? 'all'), us(row.baseNs), us(row.headNs),
        changeLabel(row, fades, phase), changeLabel(aa, controlFades, phase)].join(' | ') + ' |');
    }
  }
  const evicted = trace.reduce((sum,t) => sum + t.bucketEvictions, 0);
  const rebuilt = trace.reduce((sum,t) => sum + t.returningBuckets, 0);
  const peak = Math.max(...trace.map(t => t.bucketBufferBytes + t.glyphBitmapBytes));
  summary.push('', 'Head diagnostic over ' + trace.length + ' frames. ' + evicted + ' bucket evictions, ' +
    rebuilt + ' returning buckets. Peak tracked bucket and glyph buffers ' + peak + ' B.', '');
  const hash = createHash('sha256');
  for (const file of [example,camera]) hash.update(readFileSync(join(root,file)));
  const record = {schema: 1, date: new Date().toISOString(), baseSha, headSha, input: hash.digest('hex'),
    rustc: execFileSync('rustc',['-Vv'],{encoding:'utf8'}), node: process.version, cpu: cpus()[0]?.model,
    profiles:['release','wasm'], eagerOptimized: process.execArgv.includes('--no-liftoff') && process.execArgv.includes('--no-wasm-lazy-compilation'), pairOrder:'base first on even zero-based indices',
    frameFields:['phase','ns','pending','linearMemoryPages'], trace, lanes};
  mkdirSync(dirname(process.argv[3]), {recursive: true});
  writeFileSync(process.argv[3],JSON.stringify(record) + '\n');
  console.log(summary.join('\n'));
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY,summary.join('\n') + '\n');
}
