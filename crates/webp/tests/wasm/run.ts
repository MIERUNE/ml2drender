// Exercise this crate with a small linear memory and checked arithmetic.
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {dirname, join, resolve} from 'node:path';

const cwd = resolve(import.meta.dirname, '../..');
const target = 'wasm32-unknown-unknown';
const codec = 'ml2d_webp';
let wasm: string | undefined;
const messages = execFileSync('cargo', [
  'build', '--lib', '--locked', '--release', '--target', target,
  '--message-format=json-render-diagnostics',
], {cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], env: {...process.env, CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS: 'true'}});
// Cargo can put rmeta and rlib in separate directories.
const flags = new Set<string>();
for (const line of messages.trim().split('\n')) {
  const entry = JSON.parse(line);
  if (entry.reason !== 'compiler-artifact') continue;
  for (const path of entry.filenames) {
    if (!/\.(rlib|rmeta)$/.test(path)) continue;
    flags.add('-Ldependency=' + dirname(path));
    if (entry.target.name === codec) {
      flags.add('--extern=' + codec + '=' + path);
      if (path.endsWith('.rlib')) wasm = join(dirname(path), codec + '_check.wasm');
    }
  }
}
if (!wasm) throw new Error('Missing library for ' + codec);
execFileSync('rustc', [
  'tests/wasm/check.rs', '--edition=2024', '--crate-type=cdylib', '--target', target,
  '-O', '-Ctarget-feature=+simd128', '-Coverflow-checks=yes', '-Clink-arg=--max-memory=8388608',
  ...flags, '-o', wasm,
], {cwd, stdio: 'inherit'});

const module = new WebAssembly.Module(readFileSync(wasm));
const instance = new WebAssembly.Instance(module);
for (const name of ['dimensions', 'encode', 'decode']) {
  (instance.exports[name] as () => void)();
  console.log(codec, 'wasm32 check passed:', name);
}
