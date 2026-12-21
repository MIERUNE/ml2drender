// Use the same fixture selection, operations, references and quality checks as the native CLI.
import { mkdirSync, readFileSync, realpathSync } from 'node:fs';
import { resolve } from 'node:path';
import { WASI } from 'node:wasi';

const root = resolve(import.meta.dirname, '..');
const reports = resolve(root, 'target/test-report/wasm');
mkdirSync(reports, { recursive: true });
const wasi = new WASI({
  version: 'preview1',
  args: ['ml2drender', 'render-tests', ...process.argv.slice(2)],
  env: { ML2D_VERIFY_REUSE: '1' },
  preopens: {
    '/fixtures/render': realpathSync(resolve(root, 'fixtures/render')),
    '/crates/cli/tests': resolve(root, 'crates/cli/tests'),
    '/target/test-report': reports,
  },
});
const module = await WebAssembly.compile(readFileSync(resolve(root, 'target/wasm32-wasip1/wasm/ml2drender.wasm')));
const instance = await WebAssembly.instantiate(module, wasi.getImportObject());
process.exitCode = wasi.start(instance);
