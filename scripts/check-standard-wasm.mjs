// Check the artifact copied by build:wasm, including the actual linked feature set.
import { readFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';

const bytes = readFileSync(process.argv[2] ?? new URL('../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url));
const names = WebAssembly.Module.exports(new WebAssembly.Module(bytes)).map(e => e.name);
const gpu = names.filter(name => name.startsWith('renderer_gpu_'));
const limit = 2_500_000;
const size = gzipSync(bytes, { level: 9 }).length;
console.log(`Standard Wasm: ${bytes.length} bytes, ${size} gzip (limit ${limit})`);
if (gpu.length) throw new Error(`gpu-prototype in standard Wasm: ${gpu.join(', ')}`);
if (size > limit) throw new Error(`Standard Wasm exceeds the gzip budget by ${size - limit} bytes`);
