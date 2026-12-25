// Serves the test app, GL JS and the upstream fixtures, offline.
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { dirname, extname, join, resolve, sep } from 'node:path';

const assets = resolve(import.meta.dirname, '../../../fixtures/render/assets');
const require = createRequire(import.meta.url);
const library = join(dirname(require.resolve('maplibre-gl/package.json')), 'dist');
const types: Record<string, string> = {
  '.css': 'text/css', '.html': 'text/html', '.json': 'application/json', '.mjs': 'text/javascript', '.png': 'image/png',
};

// The fixtures have one Latin font stack, used for every label. Another font under another URL is for `setGlyphs`.
const fonts: Record<string, string> = { font: 'Open Sans Semibold,Arial Unicode MS Bold', font2: 'Noto Sans Regular' };

/** The file `name` in `root`. A decoded request path can name any file, so every route reads through this. */
function read(root: string, name: string): Promise<Buffer> {
  const file = resolve(root, name);
  if (!file.startsWith(root + sep)) throw new Error(`${name} is outside ${root}`);
  return readFile(file);
}

async function body(path: string, origin: string): Promise<string | Buffer> {
  const [, top, ...rest] = path.split('/');
  const file = rest.join('/');
  if (path === '/app.html') return readFile(join(import.meta.dirname, 'app.html'));
  if (path === '/style.json') {
    const style = JSON.parse(await readFile(join(assets, 'styles/bright-v9.json'), 'utf8'));
    style.sources.maplibre = { type: 'vector', tiles: [`${origin}/tiles/{z}-{x}-{y}.mvt`], maxzoom: 14 };
    style.sprite = `${origin}/sprites/bright-v9`;
    style.glyphs = `${origin}/font/{fontstack}/{range}.pbf`;
    style.transition = { duration: 0 };
    return JSON.stringify(style);
  }
  if (top === 'maplibre-gl') return read(library, file);
  if (top === 'sprites') return read(join(assets, 'sprites'), file);
  if (Object.hasOwn(fonts, top)) return read(join(assets, 'glyphs', fonts[top]), rest.at(-1)!);
  // The fixtures cover the middle of the view with four tiles. Tiles around it are empty.
  if (top === 'tiles') return /^14-880[23]-537[45]\.mvt$/.test(file) ? read(join(assets, 'tiles'), file) : '';
  throw new Error(`no route for ${path}`);
}

export async function serve(port: number): Promise<() => void> {
  const server = createServer((request, response) => {
    const path = decodeURIComponent(new URL(request.url!, 'http://localhost').pathname);
    body(path, `http://${request.headers.host}`).then((data) => {
      response.writeHead(200, { 'content-type': types[extname(path)] ?? 'application/octet-stream', 'access-control-allow-origin': '*' });
      response.end(data);
    }, () => {
      response.writeHead(404);
      response.end();
    });
  });
  await new Promise<void>((done) => server.listen(port, '127.0.0.1', done));
  return () => { server.close(); server.closeAllConnections(); };
}

if (import.meta.main) await serve(Number(process.argv[2]));
