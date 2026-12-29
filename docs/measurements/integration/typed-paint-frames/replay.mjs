import { WASI } from 'node:wasi';
import { readFileSync } from 'node:fs';

const [file, dir] = process.argv.slice(2);
const wasi = new WASI({
  version: 'preview1',
  args: ['paint_frame', '/tiles'],
  preopens: { '/tiles': dir },
});
const mod = new WebAssembly.Module(readFileSync(file));
const instance = new WebAssembly.Instance(mod, wasi.getImportObject());
process.exitCode = wasi.start(instance);
