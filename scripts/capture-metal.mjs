// Capture independent GL JS references on a Mac. Only read from the pinned
// checkout and fixtures. Each run writes to a new directory for review.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join, resolve } from 'node:path';

const root = resolve(import.meta.dirname, '..');
const fixtures = join(root, 'fixtures');
const [checkout, ...ids] = process.argv.slice(2);
assert(checkout, 'Usage: node scripts/capture-metal.mjs <built GL JS checkout> [fixture ID ...]');
const gljs = resolve(checkout);
const git = (...args) => execFileSync('git', args, { cwd: gljs, encoding: 'utf8' }).trim();
const commit = git('rev-parse', 'HEAD');
assert.equal(readFileSync(join(fixtures, 'VERSION'), 'utf8').split('\n')[0], 'maplibre-gl-js ' + commit,
  'GL JS checkout and fixtures must have the same revision');
git('diff', '--quiet', 'HEAD', '--', 'src', 'package.json');

// Include the local font fallback and the remaining differences seen with host glyphs.
const reviewed = [
  'combinations/symbol-translucent--fill-translucent',
  'icon-text-fit/image-in-text',
  'projection/globe/background-pattern',
  'projection/globe/collision-icon-text-translate-map',
  'projection/globe/collision-text-point-pole-to-pole',
  'projection/globe/icon-text-translate-viewport',
  'regressions/mapbox-gl-js#5740',
  'symbol-placement/line-overscaled-debug',
  'text-field/formatted-images',
  'visibility/symbol/visible',
];
const cases = ids.length ? ids : reviewed;
const styles = new Map();
const origin = 'http://fixtures.invalid';
for (const id of cases) {
  assert(id.split('/').every(s => /^[\w#-][\w.#-]*$/.test(s)), 'Invalid fixture ID ' + id);
  const file = join(fixtures, 'render/tests', id, 'style.json');
  const raw = readFileSync(file, 'utf8');
  assert.equal(raw.trim(), git('show', 'HEAD:test/integration/render/tests/' + id + '/style.json'),
    'Fixture style differs from pinned GL JS ' + id);
  const style = JSON.parse(raw.replaceAll('local://', origin + '/'));
  const options = style.metadata?.test ?? {};
  const supported = [
    'width', 'height', 'collisionDebug', 'threshold', 'allowed', 'pixelRatio', 'description', 'fadeDuration', 'operations',
  ];
  for (const key of Object.keys(options)) {
    assert(supported.includes(key), 'Unsupported test option ' + key + ' in ' + id);
  }
  if (options.operations !== undefined) {
    const ops = options.operations;
    assert(Array.isArray(ops) && !options.collisionDebug, 'Unsupported operation sequence in ' + id);
    // Keep the replay vocabulary explicit. Never dispatch an arbitrary map method.
    for (const op of ops) {
      assert(Array.isArray(op) && (
        (op[0] === 'setZoom' && op.length === 2 && Number.isFinite(op[1])) ||
        (op[0] === 'wait' && (op.length === 1 || (op.length === 2 && Number.isFinite(op[1]) && op[1] >= 0)))
      ), 'Unsupported operation in ' + id);
    }
    assert(ops.at(-1)?.[0] === 'wait', 'Expected a final wait in ' + id);
  }
  styles.set(id, style);
}

const require = createRequire(join(gljs, 'package.json'));
const puppeteer = require('puppeteer');
const { PNG } = require('pngjs');
const { rolldown } = require('rolldown');
const spec = process.env.STYLE_SPEC && resolve(process.env.STYLE_SPEC);
const specRoot = spec ? resolve(spec, '../..') : join(gljs, 'node_modules/@maplibre/maplibre-gl-style-spec');
const styleSpec = JSON.parse(readFileSync(join(specRoot, 'package.json'), 'utf8')).version;
const bundles = new Map();
for (const [url, entry] of [['/map.mjs', 'src/index.ts'], ['/worker.mjs', 'src/source/worker.ts']]) {
  const bundle = await rolldown({
    input: join(gljs, entry), cwd: gljs, platform: 'browser',
    resolve: spec ? {
      modules: ['node_modules', join(gljs, 'node_modules')],
      alias: { '@maplibre/maplibre-gl-style-spec': spec },
    } : {},
  });
  const { output } = await bundle.generate({ format: 'es', minify: 'dce-only' });
  await bundle.close();
  assert.equal(output.length, 1);
  bundles.set(url, output[0].code);
}

// Run in a fresh page, with no network access and no shader modifications.
async function draw(style) {
  const lib = await import('/map.mjs');
  lib.setWorkerUrl(URL.createObjectURL(await (await fetch('/worker.mjs')).blob()));
  lib.setWorkerCount(1);
  const opt = style.metadata?.test ?? {};
  const div = document.body.appendChild(document.createElement('div'));
  div.style.width = (opt.width ?? 512) + 'px';
  div.style.height = (opt.height ?? 512) + 'px';
  const map = new lib.Map({
    container: div, style, pixelRatio: opt.pixelRatio ?? 1, fadeDuration: opt.fadeDuration ?? 0,
    attributionControl: false, interactive: false, localIdeographFontFamily: false,
    canvasContextAttributes: { preserveDrawingBuffer: true, antialias: false },
  });
  const gl = map.painter.context.gl;
  const ext = gl.getExtension('WEBGL_debug_renderer_info');
  const renderer = ext && gl.getParameter(ext.UNMASKED_RENDERER_WEBGL);
  if (!renderer || !/ANGLE Metal Renderer/i.test(renderer) || /SwiftShader/i.test(renderer)) {
    throw Error('Expected ANGLE Metal, got ' + renderer);
  }
  await Promise.race([
    new Promise((_, reject) => map.on('error', e => reject(e.error))),
    new Promise((_, reject) => setTimeout(() => reject(Error('GL JS idle timeout')), 30000)),
    (async () => {
      if (opt.operations) {
        // Follow the GL JS render runner. A bare wait checks loaded(),
        // while a numeric wait (including zero) forces the next frame.
        map.repaint = true;
        await map.once('load');
        for (const [op, value] of opt.operations) {
          if (op === 'setZoom') map.setZoom(value);
          else if (value === undefined) {
            while (!map.loaded()) await map.once('render');
          } else {
            await new Promise(resolve => setTimeout(resolve, value));
            map._render();
          }
        }
        return;
      }
      if (opt.collisionDebug) {
        await map.once('load');
        map.showCollisionBoxes = true;
      }
      await map.once('idle');
    })(),
  ]);
  const [, , width, height] = gl.getParameter(gl.VIEWPORT);
  const rgba = new Uint8Array(width * height * 4);
  gl.readPixels(0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, rgba);
  if (gl.isContextLost() || gl.getError() !== gl.NO_ERROR) throw Error('WebGL readback failed');
  map.remove();
  return { renderer, version: lib.getVersion(), width, height, rgba: rgba.toBase64() };
}

async function capture(browser, style, missingGlyphs) {
  const page = await browser.newPage();
  const errors = [];
  try {
    await page.setRequestInterception(true);
    page.on('pageerror', error => errors.push(error.message));
    page.on('request', req => {
      const u = new URL(req.url());
      if (['blob:', 'data:'].includes(u.protocol)) return req.continue();
      if (u.origin === origin) {
        const path = decodeURIComponent(u.pathname);
        if (path === '/') return req.respond({ contentType: 'text/html', body: '<!DOCTYPE html><link rel="icon" href="data:,"><body style="margin:0">' });
        if (path === '/favicon.ico') return req.respond({ status: 204 });
        if (bundles.has(path)) return req.respond({ contentType: 'application/javascript', body: bundles.get(path) });
        if (/^\/(tiles\/\d+-\d+-\d+\.mvt|sprites\/[\w-]+(?:@2x)?\.(?:json|png)|glyphs\/[\w ,_-]+\/\d+-\d+\.pbf)$/.test(path)) {
          const contentType = path.endsWith('.png') ? 'image/png' : path.endsWith('.json') ? 'application/json' : 'application/octet-stream';
          try {
            return req.respond({ contentType, body: readFileSync(join(fixtures, 'render/assets', path)) });
          } catch (error) {
            // An absent upstream glyph range triggers GL JS's local font fallback.
            // Do not mask incomplete fixture installs or unexpected read errors.
            if (error.code === 'ENOENT' && path.startsWith('/glyphs/') &&
                !git('ls-tree', '--name-only', 'HEAD', '--', 'test/integration/assets' + path)) {
              missingGlyphs.add(path);
              return req.respond({ status: 404 });
            }
            errors.push('Unreadable fixture asset ' + path);
            return req.abort();
          }
        }
      }
      errors.push(u.origin === origin ? 'Unsupported fixture ' + u.pathname : 'Blocked external request');
      return req.abort();
    });
    await page.goto(origin);
    const frame = await page.evaluate(draw, style);
    assert.deepEqual(errors, []);
    return frame;
  } finally {
    await page.close();
  }
}

const browser = await puppeteer.launch({
  headless: true,
  executablePath: process.env.CHROME_PATH ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  args: ['--use-angle=metal', '--disable-background-networking', '--host-resolver-rules=MAP * ~NOTFOUND'],
});
try {
  const manifest = { commit, styleSpec, chrome: await browser.version(), cases: [...styles.keys()].sort() };
  const missingGlyphs = new Set();
  mkdirSync(join(root, 'target'), { recursive: true });
  const out = mkdtempSync(join(root, 'target/gl-js-metal-'));
  for (const [id, style] of styles) {
    const { renderer, version, width, height, rgba } = await capture(browser, style, missingGlyphs);
    manifest.renderer ??= renderer;
    manifest.version ??= version;
    assert.equal(renderer, manifest.renderer);
    assert.equal(version, manifest.version);
    // GL JS unpremultiplies before writing PNGs and flips readPixels vertically.
    const bytes = Buffer.from(rgba, 'base64');
    for (let i = 0; i < bytes.length; i += 4) {
      const alpha = bytes[i + 3] / 255;
      if (alpha) for (let c = 0; c < 3; c++) bytes[i + c] /= alpha;
    }
    const png = new PNG({ width, height });
    const stride = width * 4;
    for (let y = 0; y < height; y++) bytes.copy(png.data, (height - y - 1) * stride, y * stride, (y + 1) * stride);
    mkdirSync(join(out, id), { recursive: true });
    writeFileSync(join(out, id, 'metal.png'), PNG.sync.write(png));
    console.error(id, renderer);
  }
  manifest.missingGlyphs = [...missingGlyphs].sort();
  writeFileSync(join(out, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  console.log(out);
} finally {
  await browser.close();
}
