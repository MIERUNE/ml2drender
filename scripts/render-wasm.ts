// Use the same fixture selection, operations, references and quality checks as the native CLI.
import { mkdirSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { resolve } from 'node:path';
import { WASI } from 'node:wasi';

const root = resolve(import.meta.dirname, '..');
const reports = resolve(root, 'target/test-report/wasm');
const metal = process.env.ML2D_METAL_DIR;
mkdirSync(reports, { recursive: true });
const wasi = new WASI({
  version: 'preview1',
  args: ['ml2drender', 'render-tests', ...process.argv.slice(2)],
  env: { ML2D_VERIFY_REUSE: '1', ...(metal && { ML2D_METAL_DIR: '/metal' }) },
  preopens: {
    '/fixtures': realpathSync(resolve(root, 'fixtures')),
    ...(metal && statSync(metal, { throwIfNoEntry: false })?.isDirectory() && { '/metal': realpathSync(metal) }),
    '/crates/cli/tests': resolve(root, 'crates/cli/tests'),
    '/target/test-report': reports,
  },
});
const module = await WebAssembly.compile(readFileSync(resolve(root, 'target/wasm32-wasip1/wasm/ml2drender.wasm')));
const instance = await WebAssembly.instantiate(module, wasi.getImportObject());
process.exitCode = wasi.start(instance);
