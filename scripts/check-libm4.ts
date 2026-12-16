// The four-lane libm (crates/core/src/render/libm4.rs: musl's atanf, atan2f, sinf, cosf lane by
// lane, used by the WASM hillshade) must return exactly what std's f32 functions return on wasm32,
// which compile in compiler_builtins' libm: a toolchain update may change them. Builds
// scripts/libm4-check with the repository's toolchain and SIMD flags and compares:
//   atan: all 2^32 inputs; sin and cos: every |x| < 8 (libm4 reduces |x| <= 9π/4 itself and
//   calls the scalar functions beyond); atan2: 2^29 pairs (random, slope-like, special values,
//   |y/x| near 2^±26).
// Usage: node scripts/check-libm4.ts
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {join, resolve} from 'node:path';

const root = resolve(import.meta.dirname, '..');
const targetDir = join(root, 'target/libm4-check');
execFileSync('cargo', ['build', '--release', '--target', 'wasm32-unknown-unknown', '--manifest-path', join(root, 'scripts/libm4-check/Cargo.toml'), '--target-dir', targetDir], {cwd: root, stdio: 'inherit'});
const wasm = readFileSync(join(targetDir, 'wasm32-unknown-unknown/release/libm4_check.wasm'));
const e = new WebAssembly.Instance(new WebAssembly.Module(wasm), {}).exports as Record<string, (...a: (number | bigint)[]) => number>;

const hex = (v: number) => '0x' + (v >>> 0).toString(16).padStart(8, '0');
let failed = false;
const report = (label: string, mismatches: number, start: number) => {
  const f = [0, 1, 2, 3].map((i) => e.first(i) >>> 0);
  const detail = mismatches ? `, first: args ${hex(f[0])} ${hex(f[1])}, got ${hex(f[2])}, std ${hex(f[3])}` : '';
  console.log(`${label}: ${mismatches} mismatches${detail} (${((performance.now() - start) / 1000).toFixed(1)} s)`);
  failed ||= mismatches > 0;
};
const chunk = 2 ** 26;
const range = (fn: string, from: number, to: number) => {
  let n = 0;
  for (let s = from; s < to; s += chunk) n += e[fn](s >>> 0, Math.min(chunk, to - s));
  return n;
};

let t = performance.now();
report('atan, all inputs', range('check_atan', 0, 2 ** 32), t);
t = performance.now();
// 0x41000000 = 8.0.
report('sin and cos, |x| < 8', range('check_sin_cos', 0, 0x41000000) + range('check_sin_cos', 0x80000000, 0xc1000000), t);
t = performance.now();
let n = 0;
for (let i = 0; i < 8; i++) n += e.check_atan2(BigInt(0x9e3779b97f4a7c15n) * BigInt(i + 1) & 0xffffffffffffffffn, 2 ** 24);
report('atan2, 2^29 pairs', n, t);
if (failed) process.exit(1);
