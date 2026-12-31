// Offline Americana replay.
import { createWasmMemory } from '../packages/ml2drender/src/wasm-memory.ts';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';

if (process.argv[2] === 'summary') {
  const median = values => {
    values.sort((a, b) => a - b);
    return (values[Math.floor((values.length - 1) / 2)] + values[Math.floor(values.length / 2)]) / 2;
  };
  const samples = [[], []];
  for (const file of process.argv.slice(3)) {
    const [header, ...rows] = readFileSync(file, 'utf8').trim().split(/\r?\n/);
    assert.equal(header, 'round,pass,row,tile,base,strip,baseTotal,stripTotal');
    const groups = new Map();
    for (const row of rows) {
      const [round, pass, y, tile, ...times] = row.split(',').map(Number);
      const key = round * 2 + pass;
      if (!groups.has(key)) groups.set(key, new Map());
      const group = groups.get(key);
      assert(!group.has(y + '/' + tile) && times.length === 4 && times.every(t => t > 0 && Number.isFinite(t)));
      group.set(y + '/' + tile, times);
    }
    assert(groups.size && groups.size % 2 === 0);
    for (let key = 0; key < groups.size; key++) {
      const group = groups.get(key);
      assert.equal(group.size, 16);
      const [a, b, x, y] = [0, 1, 2, 3].map(i => [...group.values()].reduce((sum, t) => sum + t[i], 0) / 16);
      samples[key % 2].push([a, b, a - b, 100 * (1 - b / a), x, y, x - y, 100 * (1 - y / x)]);
    }
  }
  console.log('pass,rounds,baseMs,stripMs,savedMs,savedPct,baseTotalMs,stripTotalMs,totalSavedMs,totalSavedPct');
  samples.forEach((rows, pass) => {
    assert(rows.length);
    console.log([pass, rows.length, ...rows[0].map((_, i) => median(rows.map(row => row[i])).toFixed(3))].join(','));
  });
  process.exit(0);
}

// Measure CPU time on the calling thread, excluding V8 background work.
function cpuMs() {
  const {user, system} = process.threadCpuUsage();
  return (user + system) / 1000;
}

const now = process.argv.includes('--wall') ? () => performance.now() : cpuMs;

const [snapshot, before, after, rounds = '7'] = process.argv.slice(2);
assert(snapshot && before && after && Number.isSafeInteger(+rounds) && +rounds > 0,
  'Expected SNAPSHOT before.wasm after.wasm [rounds] [reverse]');
const style = readFileSync(join(snapshot, 'styles/americana.json'));
const cache = new Map();
const view = (x, y) => [
  (x + 0.5) / 16384 * 360 - 180,
  Math.atan(Math.sinh(Math.PI * (1 - 2 * (y + 0.5) / 16384))) * 180 / Math.PI,
  14 + 1e-10, 0, 512, 512, 1, 0, 1,
];

function make(file) {
  const module = new WebAssembly.Module(readFileSync(file));
  const w = new WebAssembly.Instance(module, { env: { memory: createWasmMemory(module) }, ml2drender: { word_starts: () => 0 } }).exports;
  const output = () => Buffer.from(w.memory.buffer, w.out_ptr(), w.out_len());
  function input(bytes, fn) {
    const ptr = w.alloc(bytes.length);
    if (!ptr && bytes.length) throw new RangeError("Cannot allocate Wasm input");
    try {
      new Uint8Array(w.memory.buffer, ptr, bytes.length).set(bytes);
      return fn(ptr, bytes.length);
    } finally {
      w.dealloc(ptr, bytes.length);
    }
  }
  return (x, y) => {
    const r = input(style, (p, n) => w.renderer_new(p, n, ...view(x, y)));
    if (!r) throw Error(output().toString());
    return {
      free: () => w.renderer_free(r),
      frame(x, y) {
        w.renderer_set_view(r, ...view(x, y));
        let prepare = 0;
        const requests = [];
        for (let step = 0; ; step++) {
          assert(step < 32);
          const start = now();
          const n = w.renderer_needs(r);
          prepare += now() - start;
          if (!n) break;
          const urls = output().toString().split('\n');
          assert.equal(urls.length, n);
          for (const url of urls) {
            requests.push(url);
            if (url.endsWith('.mvt')) assert(url.endsWith('/14/' + x + '/' + y + '.mvt'));
            if (!cache.has(url)) {
              assert(url.startsWith('https://') && !url.includes('\\'));
              const path = join(snapshot, 'cache', url.replaceAll('/', '%2F'));
              try { cache.set(url, readFileSync(path)); }
              catch (e) {
                if (e.code !== 'ENOENT') throw e;
                cache.set(url, readFileSync(path.replaceAll('%20', ' ')));
              }
            }
            input(Buffer.from(url), (p, n) => input(cache.get(url), (q, m) => {
              const t = now();
              w.renderer_provide(r, p, n, q, m, 1);
              prepare += now() - t;
            }));
          }
        }
        const t = now();
        const ok = w.renderer_render(r, 0);
        const render = now() - t;
        if (!ok) throw Error(output().toString());
        const rgba = output();
        assert.equal(rgba.length, 512 * 512 * 4);
        return {requests, rgba, render, total: prepare + render};
      },
    };
  };
}
const reverse = process.argv.includes('reverse');
const modules = reverse ? [make(after), make(before)].reverse() : [make(before), make(after)];
console.log('round,pass,row,tile,base,strip,baseTotal,stripTotal');
for (let round = -3; round < Number(rounds); round++) {
  for (const [x, y] of [[8799, 5377], [14549, 6452]]) {
    const pair = modules.map(init => init(x, y));
    for (let pass = 0; pass < 2; pass++) {
      for (let tile = 0; tile < 8; tile++) {
        const first = (round + pass + tile + Number(reverse)) & 1;
        const results = [];
        for (const arm of [first, 1 - first]) results[arm] = pair[arm].frame(x + tile, y);
        const [a, b] = results;
        assert.deepEqual(a.requests, b.requests);
        assert(a.rgba.equals(b.rgba), 'RGBA mismatch at ' + (x + tile) + '/' + y);
        if (round >= 0) console.log([round, pass, y, tile, a.render, b.render, a.total, b.total].join(','));
      }
    }
    for (const r of pair) r.free();
  }
}
