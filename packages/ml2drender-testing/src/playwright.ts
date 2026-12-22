import { test as base, type BrowserContext } from '@playwright/test';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { ERROR_PREFIX, type InstallOptions } from './install.ts';

export { expect } from '@playwright/test';

/** Options of the test, set with `test.use` or in the config's `use`. */
export interface MapOptions {
  /** `settled` (default) paints maps with ml2drender, `none` paints nothing, and `webgl` leaves them alone. */
  mapRenderer: 'settled' | 'none' | 'webgl';
  /** Schemes the app registers with `addProtocol`, such as `pmtiles`. */
  mapProtocols: string[];
}

const WASM_PATH = '/__ml2drender__/renderer.wasm';
let files: Promise<[script: string, wasm: Buffer]> | undefined;

function load(): Promise<[script: string, wasm: Buffer]> {
  return files ??= Promise.all([
    // An init script is a classic script. This module has no imports, so only its exports are in the way.
    readFile(new URL('./install.js', import.meta.url), 'utf8').then((source) => source.replaceAll(/^export /gm, '')),
    readFile(fileURLToPath(import.meta.resolve('@ml2drender/wasm/renderer.wasm'))),
  ]);
}

/**
 * Take over the maps of every page of a context. The `test` of this module does it for its own
 * context. Call it for contexts you create yourself.
 *
 * @returns a function that throws if a map could not be drawn. Call it at the end of the test.
 */
export async function installInContext(context: BrowserContext, options: Omit<InstallOptions, 'wasm'> = {}): Promise<() => void> {
  const [script, wasm] = await load();
  const errors: string[] = [];
  context.on('weberror', (event) => {
    const { message } = event.error();
    if (message.startsWith(ERROR_PREFIX)) errors.push(message);
  });
  await context.route((url) => url.pathname === WASM_PATH, (route) =>
    route.fulfill({ contentType: 'application/wasm', headers: { 'access-control-allow-origin': '*' }, body: wasm }));
  // A page without an origin, such as one from `page.setContent`, has no path of its own.
  const url = `location.protocol.startsWith('http') ? '${WASM_PATH}' : 'https://ml2drender.invalid${WASM_PATH}'`;
  await context.addInitScript({ content: `(() => {\n${script}\ninstall({ ...${JSON.stringify(options)}, wasm: ${url} });\n})();` });
  return () => { if (errors.length) throw new Error([...new Set(errors)].join('\n')); };
}

/** Playwright's `test`, with maps that do not use WebGL. */
export const test = base.extend<MapOptions>({
  mapRenderer: ['settled', { option: true }],
  mapProtocols: [[], { option: true }],
  context: async ({ context, mapRenderer, mapProtocols }, use) => {
    if (mapRenderer === 'webgl') return use(context);
    const check = await installInContext(context, { mode: mapRenderer, protocols: mapProtocols });
    await use(context);
    check();
  },
});
