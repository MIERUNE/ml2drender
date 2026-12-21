// Serves the scenario, GL JS, the renderer's WASM and the upstream fixtures, offline.
import {readFile} from 'node:fs/promises';
import {createServer} from 'node:http';
import {createRequire, stripTypeScriptTypes} from 'node:module';
import type {AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';

const pkg = resolve(import.meta.dirname, '..');
const root = resolve(pkg, '../..');
const assets = join(root, 'fixtures/render/assets');
const glDist = join(dirname(createRequire(import.meta.url).resolve('maplibre-gl/package.json')), 'dist');
const types: Record<string, string> = {
  '.css': 'text/css', '.html': 'text/html', '.json': 'application/json', '.mjs': 'text/javascript',
  '.png': 'image/png', '.ts': 'text/javascript', '.wasm': 'application/wasm',
};

export const script = async (path: string) => stripTypeScriptTypes(await readFile(join(pkg, path), 'utf8'));

async function body(path: string, origin: string): Promise<string | Buffer> {
  const [, top, ...rest] = path.split('/');
  const file = rest.join('/');
  if (path === '/style.json' || path === '/style-still.json') {
    const style = JSON.parse(await readFile(join(assets, 'styles/bright-v9.json'), 'utf8'));
    style.sources.maplibre = {type: 'vector', tiles: [`${origin}/tiles/{z}-{x}-{y}.mvt`], maxzoom: 14};
    style.sprite = `${origin}/sprites/bright-v9`;
    style.glyphs = `${origin}/font/{fontstack}/{range}.pbf`;
    // Paint changes otherwise take 300 ms, whatever draws them.
    if (path === '/style-still.json') style.transition = {duration: 0};
    return JSON.stringify(style);
  }
  if (path === '/renderer.wasm') return readFile(join(root, 'packages/ml2drender/wasm/ml2drender_wasm.wasm'));
  if (top === 'bench') return path.endsWith('.ts') ? script(path) : readFile(join(pkg, path));
  if (top === 'gl') return readFile(join(glDist, file));
  if (top === 'sprites') return readFile(join(assets, 'sprites', file));
  // The fixtures have one Latin font stack. Use it for every label.
  if (top === 'font') return readFile(join(assets, 'glyphs/Open Sans Semibold,Arial Unicode MS Bold', rest.at(-1)!));
  // The fixtures cover the middle of the view with four tiles. Tiles around it are empty.
  if (top === 'tiles') return /^14-880[23]-537[45]\.mvt$/.test(file) ? readFile(join(assets, 'tiles', file)) : '';
  throw new Error(`no route for ${path}`);
}

export async function serve(): Promise<{origin: string; close(): void}> {
  const server = createServer((request, response) => {
    const path = decodeURIComponent(new URL(request.url!, 'http://localhost').pathname);
    body(path, `http://${request.headers.host}`).then((data) => {
      response.writeHead(200, {'content-type': types[extname(path)] ?? 'application/octet-stream', 'cache-control': 'max-age=3600'});
      response.end(data);
    }, () => {
      response.writeHead(404);
      response.end();
    });
  });
  await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
  return {
    origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
    close: () => { server.close(); server.closeAllConnections(); },
  };
}
