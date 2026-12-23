// Use the same fixture selection, operations, references and quality checks as the native CLI.
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { basename, resolve } from 'node:path';
import { WASI } from 'node:wasi';

const root = resolve(import.meta.dirname, '..');
const reports = resolve(root, 'target/test-report/wasm');
const metal = process.env.ML2D_METAL_DIR;
mkdirSync(reports, { recursive: true });
// Stage only the requested atlas under the existing report mount. Its
// parent directory on the host need not be accessible from WASI.
const glyphs: Record<string, string> = {};
for (const key of ['ML2D_LOCAL_GLYPHS', 'ML2D_LOCAL_GLYPH_OVERLAY']) {
  const path = process.env[key];
  if (path === undefined) continue;
  if (!path && key === 'ML2D_LOCAL_GLYPHS') {
    glyphs[key] = '';
    continue;
  }
  const dir = mkdtempSync(resolve(reports, 'atlas-'));
  copyFileSync(path, resolve(dir, 'glyphs.json'));
  glyphs[key] = '/target/test-report/' + basename(dir) + '/glyphs.json';
}
const wasi = new WASI({
  version: 'preview1',
  args: ['ml2drender', 'render-tests', ...process.argv.slice(2)],
  env: {
    ML2D_VERIFY_REUSE: '1',
    ...(metal && { ML2D_METAL_DIR: '/metal' }),
    ...(process.env.ML2D_IDEOGRAPHS === '1' && { ML2D_IDEOGRAPHS: '1' }),
    ...glyphs,
  },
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
