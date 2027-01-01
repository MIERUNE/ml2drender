// tsc rewrites .ts in imports but not in new URL(), which bundlers need to see literally.
import { readFileSync, writeFileSync } from 'node:fs';

const file = new URL('../dist/browser-entry.js', import.meta.url);
let source = readFileSync(file, 'utf8');
for (const name of ['map-worker', 'map-worker-webgpu']) {
  const built = source.replace(`new URL('./${name}.ts'`, `new URL('./${name}.js'`);
  if (built === source) throw new Error(`No URL of ${name} found in dist/browser-entry.js`);
  source = built;
}
writeFileSync(file, source);
