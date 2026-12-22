// Draw the font stacks that need a synthetic weight using the browser's own fallback.
// This reads the grapheme inventory only. No style, placement or reference images.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdirSync, mkdtempSync, readFileSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';
import {join, resolve} from 'node:path';

const root = resolve(import.meta.dirname, '..');
const checkout = process.argv[2];
assert(checkout, 'Usage: node scripts/capture-local-glyphs.mjs <built GL JS checkout>');
const gljs = resolve(checkout);
const commit = execFileSync('git', ['rev-parse', 'HEAD'], {cwd: gljs, encoding: 'utf8'}).trim();
assert.equal(readFileSync(join(root, 'fixtures/VERSION'), 'utf8').split('\n')[0], 'maplibre-gl-js ' + commit);
const require = createRequire(join(gljs, 'package.json'));
const puppeteer = require('puppeteer');
const tiny = readFileSync(require.resolve('@mapbox/tiny-sdf')).toString('base64');
const {stacks} = JSON.parse(readFileSync(join(root, 'crates/cli/tests/local-glyphs.json'), 'utf8'));
const browser = await puppeteer.launch({
  executablePath: process.env.CHROME_PATH ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
  args: ['--disable-background-networking', '--host-resolver-rules=MAP * ~NOTFOUND'],
});
try {
  const page = await browser.newPage();
  await page.setOfflineMode(true);
  const atlas = await page.evaluate(async ({stacks, tiny}) => {
    const {default: TinySDF} = await import('data:text/javascript;base64,' + tiny);
    const entries = {};
    for (const [stack, spec] of Object.entries(stacks)) {
      if (!spec.synthetic_bold) continue;
      const fontFamily = stack + ',sans-serif';
      const fontWeight = /\bsemibold\b/i.test(stack.split(',')[0]) ? '600' : '700';
      await document.fonts.load(fontWeight + ' 48px ' + fontFamily);
      // GL JS reserves three ems of canvas for clusters, then restores the
      // same six texels of bitmap padding as for a single code point.
      const sdf = new TinySDF({fontFamily, fontWeight, fontSize: 48, buffer: 24, radius: 16, cutoff: 0.25});
      sdf.buffer = 6;
      entries[stack] = spec.text.map(text => {
        const g = sdf.draw(text);
        if (!g.glyphWidth || !g.glyphHeight || g.glyphWidth >= sdf.maxGlyphDim || g.glyphHeight >= sdf.maxGlyphDim)
          throw Error('Empty or clipped glyph for ' + text);
        const metrics = {width: g.glyphWidth / 2, height: g.glyphHeight / 2,
          left: g.glyphLeft / 2 + 0.5, top: g.glyphTop / 2 - 27.5, advance: g.glyphAdvance / 2};
        return {text, metrics, width: g.width, height: g.height, data: Array.from(g.data)};
      });
    }
    return entries;
  }, {stacks, tiny});
  assert(Object.keys(atlas).length > 0);
  const target = join(root, 'target');
  mkdirSync(target, {recursive: true});
  const path = join(mkdtempSync(join(target, 'canvas-glyphs-')), 'glyphs.json');
  writeFileSync(path, JSON.stringify(atlas));
  console.error(await browser.version(), Object.values(atlas).flat().length, 'local glyphs');
  console.log(path);
} finally {
  await browser.close();
}
