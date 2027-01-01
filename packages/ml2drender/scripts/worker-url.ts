// tsc rewrites .ts in imports but not in new URL(), which bundlers need to see literally.
import { readFileSync, writeFileSync } from 'node:fs';

const file = new URL('../dist/browser-entry.js', import.meta.url);
const source = readFileSync(file, 'utf8');
const built = source.replace("new URL('./map-worker.ts'", "new URL('./map-worker.js'");
if (built === source) throw new Error('No worker URL found in dist/browser-entry.js');
writeFileSync(file, built);
