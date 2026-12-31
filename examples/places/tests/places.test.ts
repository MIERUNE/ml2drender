// Runs the same checks on the React and the Svelte page in Chrome. Set CHROME to use another executable.
import assert from 'node:assert/strict';
import { after, before, describe, test } from 'node:test';
import { chromium, type Browser, type Page } from 'playwright-core';
import { createServer, type ViteDevServer } from 'vite';
import { styles, tile } from './basemap.ts';

let server: ViteDevServer, browser: Browser;
before(async () => {
  server = await createServer({ root: new URL('..', import.meta.url).pathname, logLevel: 'error', server: { port: 0 } });
  await server.listen();
  const { CHROME } = process.env;
  browser = await chromium.launch(CHROME ? { executablePath: CHROME } : { channel: 'chrome' });
});
after(async () => {
  await browser?.close();
  await server?.close();
});

/** Without motion, a selected place is there at once, however busy the machine is. */
async function open(name: string, { fail = false, motion = false } = {}) {
  const page = await browser.newPage({
    viewport: { width: 1060, height: 600 }, reducedMotion: motion ? 'no-preference' : 'reduce',
  });
  page.setDefaultTimeout(10_000);
  const errors: string[] = [], tiles = { fail, delay: 0, requests: 0 };
  page.on('pageerror', error => errors.push(String(error)));
  await page.route('https://tiles.openfreemap.org/**', async route => {
    const [, kind, id] = new URL(route.request().url()).pathname.split('/');
    const headers = { 'access-control-allow-origin': '*' };
    if (kind === 'styles') return route.fulfill({ json: styles[id], headers });
    if (kind !== 'tile') return route.fulfill({ status: 404, headers });
    tiles.requests++;
    const { fail } = tiles;
    if (tiles.delay) await new Promise(resolve => setTimeout(resolve, tiles.delay));
    return fail ? route.fulfill({ status: 503, headers }) : route.fulfill({ body: tile, headers });
  });
  await page.goto(new URL(`${name}.html`, server.resolvedUrls!.local[0]).href);
  const map = driver(page);
  await map.count('#345', n => n > 0);
  return { page, errors, tiles, ...map };
}

function driver(page: Page) {
  /** Pixels of about this color on the map. */
  const pixels = (color: string) => page.evaluate(value => {
    const canvas = document.querySelector('canvas'), context = canvas?.getContext('2d');
    if (!canvas?.width || !context) return -1;
    const probe = new OffscreenCanvas(1, 1).getContext('2d')!;
    probe.fillStyle = value;
    probe.fillRect(0, 0, 1, 1);
    const [r, g, b] = probe.getImageData(0, 0, 1, 1).data;
    const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
    let n = 0;
    for (let i = 0; i < data.length; i += 4) {
      if (Math.abs(data[i] - r) + Math.abs(data[i + 1] - g) + Math.abs(data[i + 2] - b) < 6) n++;
    }
    return n;
  }, color);
  async function count(color: string, accept: (n: number) => boolean): Promise<number> {
    const end = Date.now() + 10_000;
    for (;;) {
      const n = await pixels(color);
      if (accept(n)) return n;
      if (Date.now() > end) assert.fail(`${n} pixels of ${color}`);
      await page.waitForTimeout(30);
    }
  }
  const list = (name: string) => page.getByRole('button', { name, exact: true });
  const popup = page.locator('.popup');
  /** Offset of the popup from where a selected place ends up. */
  const popupX = async () => { const box = await popup.boundingBox(); return box ? box.x + box.width / 2 - 660 : undefined; };
  return {
    pixels, count, list, popup, popupX,
    alert: page.getByRole('alert'),
    /** Select in the list and wait until the map shows the place in the middle. */
    async visit(name: string) {
      await list(name).click();
      await page.waitForFunction(() => {
        const box = document.querySelector('.popup')?.getBoundingClientRect();
        return box && Math.abs(box.x + box.width / 2 - 660) < 1;
      });
    },
    click: (x: number, y: number) => page.mouse.click(260 + x, y),
  };
}

const CAFE = '#b5651d', BUILDING = '#00ffff';
// The highlight at 70% over a building.
const HIGHLIGHT = '#b37697';
/** Symbols can differ by a few edge pixels after a flight. */
const near = (expected: number) => (n: number) => Math.abs(n - expected) <= expected * .02;

describe('places', { concurrency: true }, () => {
for (const name of ['react', 'svelte']) {
  describe(name, { concurrency: 3 }, () => {
    test('list, map and popup stay together', async () => {
      const { page, visit, click, popup, list, count, errors } = await open(name);
      await visit('cafe 0');
      const large = await count(CAFE, n => n > 0);
      assert.equal(await list('cafe 0').getAttribute('class'), 'selected');
      await popup.getByRole('button').click();
      assert.equal(await popup.count(), 0);
      const small = await count(CAFE, n => n < large);
      await page.mouse.move(660, 300);
      await count(CAFE, n => n > small && n < large);
      assert.equal(await list('cafe 0').getAttribute('class'), 'hovered');
      await click(400, 300);
      await popup.waitFor();
      await count(CAFE, near(large));
      assert.deepEqual(errors, []);
    });

    test('a gesture takes over from a flight', async () => {
      const { page, list, popup, popupX, errors } = await open(name, { motion: true });
      await list('cafe 3').click();
      await page.waitForTimeout(250);
      await page.mouse.move(600, 500);
      await page.mouse.wheel(0, 10);
      await page.waitForTimeout(150);
      const [x, before] = [await popupX(), await popup.boundingBox()];
      await page.waitForTimeout(400);
      assert.deepEqual(await popup.boundingBox(), before);
      assert.notEqual(Math.round(x!), 0);
      assert.deepEqual(errors, []);
    });

    test('a click on a cluster zooms in', async () => {
      const { page, count, pixels, errors } = await open(name);
      const before = await pixels('#345');
      const at = await page.evaluate(() => {
        const canvas = document.querySelector('canvas')!;
        const { data, width } = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height);
        for (let i = 60 * width * 4; i < data.length; i += 4) {
          const row = [0, 4, 8, 12].every(d => data[i + d * 4] === 0x33 && data[i + d * 4 + 1] === 0x44);
          if (row) return [i / 4 % width / devicePixelRatio, Math.floor(i / 4 / width) / devicePixelRatio];
        }
      });
      await page.mouse.click(260 + at![0] + 4, at![1] + 3);
      await count('#345', n => n < before * .8);
      assert.deepEqual(errors, []);
    });

    test('a selection survives a filter that hides it for a while', async () => {
      const { page, visit, count, errors } = await open(name);
      await visit('cafe 0');
      const large = await count(CAFE, n => n > 0);
      await page.getByLabel('cafe').uncheck();
      await count(CAFE, n => n === 0);
      await page.getByLabel('cafe').check();
      await count(CAFE, near(large));
      assert.deepEqual(errors, []);
    });

    test('a highlighted building survives basemaps with slow tiles or without buildings', async () => {
      const { page, visit, popup, click, count, tiles, alert, errors } = await open(name);
      await visit('cafe 0');
      await popup.getByRole('button').click();
      await count(BUILDING, n => n > 0);
      const at = await page.evaluate(() => {
        const canvas = document.querySelector('canvas')!;
        const { data, width } = canvas.getContext('2d')!.getImageData(0, 0, canvas.width, canvas.height);
        for (let y = 20; y < canvas.height - 20; y += 10) {
          for (let x = 20; x < width - 20; x += 10) {
            const all = [[0, 0], [-15, -15], [15, 15]].every(([dx, dy]) => {
              const i = ((y + dy) * width + x + dx) * 4;
              return data[i] === 0 && data[i + 1] === 255 && data[i + 2] === 255;
            });
            if (all) return [x / devicePixelRatio, y / devicePixelRatio];
          }
        }
      });
      await click(at![0], at![1]);
      const shown = await count(HIGHLIGHT, n => n > 0);
      tiles.delay = 300;
      await page.selectOption('select', 'bright');
      await count('#ffff00', n => n > 1000);
      await count(HIGHLIGHT, n => n === 0);
      assert.match((await alert.textContent())!, /openmaptiles/);
      for (const basemap of ['dark', 'positron']) {
        await page.selectOption('select', basemap);
        await count(HIGHLIGHT, near(shown));
      }
      assert.equal(await alert.count(), 0);
      assert.deepEqual(errors, []);
    });

    test('a broken expression leaves the rest of the map working', async () => {
      const { page, visit, alert, count, pixels, errors } = await open(name);
      await visit('cafe 0');
      const good = await count(CAFE, n => n > 0);
      await page.getByLabel('Color').fill('["match", 3]');
      await alert.waitFor();
      assert.ok(near(good)(await pixels(CAFE)));
      await page.selectOption('select', 'bright');
      await count('#ffff00', n => n > 1000);
      await page.mouse.move(700, 500);
      await page.mouse.wheel(0, -50);
      await page.waitForTimeout(200);
      assert.equal(await alert.count(), 1, 'the message stays while the map moves');
      await page.getByLabel('Color').fill('"#ff0000"');
      await count('#ff0000', n => n > 0);
      assert.equal(await alert.count(), 0);
      assert.deepEqual(errors, []);
    });

    test('a retry brings back failed tiles', async () => {
      const { page, tiles, count, pixels, errors } = await open(name, { fail: true });
      await page.getByText('failed downloads').waitFor();
      assert.equal(await pixels(BUILDING), 0);
      tiles.fail = false;
      await page.getByRole('button', { name: 'Retry' }).click();
      await count(BUILDING, n => n > 0);
      await page.getByRole('status').waitFor({ state: 'detached' });
      assert.deepEqual(errors, []);
    });
  });
}
});
