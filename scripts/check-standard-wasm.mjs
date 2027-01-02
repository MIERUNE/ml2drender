// Check the artifact copied by build:wasm, including the actual linked feature set. With the module of a base as the
// second argument, also check how much it grew.
import { readFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';

const [path, basePath] = process.argv.slice(2);
const read = file => {
  const bytes = readFileSync(file);
  return { bytes, gzip: gzipSync(bytes, { level: 9 }).length };
};
const head = read(path ?? new URL('../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url));
console.log(`Standard Wasm: ${head.bytes.length} bytes, ${head.gzip} gzip`);
const names = WebAssembly.Module.exports(new WebAssembly.Module(head.bytes)).map(e => e.name);
const gpu = names.filter(name => name.startsWith('renderer_gpu_'));
if (gpu.length) throw new Error(`gpu-prototype in standard Wasm: ${gpu.join(', ')}`);

if (basePath) {
  const base = read(basePath);
  const growth = (head.gzip / base.gzip - 1) * 100;
  console.log(`Base: ${base.bytes.length} bytes, ${base.gzip} gzip (${growth >= 0 ? '+' : ''}${growth.toFixed(2)}%)`);
  if (growth > 10) {
    throw new Error(`Standard Wasm grew by ${growth.toFixed(1)}% gzipped: consider a feature or a separate module (AGENTS.md)`);
  }
}
