// Opens the test app with and without WebGL, and compares screenshots.
import type { Browser } from '@playwright/test';
import { installInContext } from '@ml2d/testing/playwright';
import type { Map as GLMap } from 'maplibre-gl';
import pixelmatch from 'pixelmatch';
import { PNG } from 'pngjs';

declare global {
  interface Window { map: GLMap; center: [number, number]; events: string[]; hits: number }
}

const SIZE = { width: 900, height: 600 };
// The defaults of GL JS's own render tests.
const THRESHOLD = 0.1285;
/** Pixels that may differ: 0.025%. */
export const MAX_DIFFERENT = 0.00025 * SIZE.width * SIZE.height;

export async function open(browser: Browser, mode: 'webgl' | 'settled' | 'none') {
  const context = await browser.newContext({ viewport: SIZE });
  const check = mode === 'webgl' ? () => {} : await installInContext(context, { mode });
  const page = await context.newPage();
  await page.goto('/app.html');
  await page.waitForFunction(() => window.events?.includes('idle'));
  return { page, check, close: () => context.close() };
}

export function differentPixels(left: Buffer, right: Buffer): number {
  const [a, b] = [PNG.sync.read(left), PNG.sync.read(right)];
  return pixelmatch(a.data, b.data, undefined, a.width, a.height, { threshold: THRESHOLD });
}
