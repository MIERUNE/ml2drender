// Serves the test app, both GL JS versions and the upstream fixtures, offline.
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { dirname, extname, join, resolve, sep } from 'node:path';

const assets = resolve(import.meta.dirname, '../../../fixtures/render/assets');
const require = createRequire(import.meta.url);
const dist = (name: string) => join(dirname(require.resolve(`${name}/package.json`)), 'dist');
const libraries: Record<string, string> = { v5: dist('maplibre-gl-v5'), v6: dist('maplibre-gl') };
const types: Record<string, string> = {
  '.css': 'text/css', '.html': 'text/html', '.js': 'text/javascript', '.json': 'application/json', '.mjs': 'text/javascript', '.png': 'image/png',
};

/** The file `name` in `root`. A decoded request path can name any file. */
function inside(root: string, name: string): string {
  const file = resolve(root, name);
  if (!file.startsWith(root + sep)) throw new Error(`${name} is outside ${root}`);
  return file;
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
  if (top in libraries) return readFile(inside(libraries[top], file));
  if (top === 'sprites') return readFile(inside(join(assets, 'sprites'), file));
  // The fixtures have one Latin font stack. Use it for every label.
  if (top === 'font') return readFile(join(assets, 'glyphs/Open Sans Semibold,Arial Unicode MS Bold', rest.at(-1)!));
  // The fixtures cover the middle of the view with four tiles. Tiles around it are empty.
  if (top === 'tiles') return /^14-880[23]-537[45]\.mvt$/.test(file) ? readFile(join(assets, 'tiles', file)) : '';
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
