import { createMapSession, getFrameUpdate, type RenderedImage, type StyleSpecification } from '@ml2drender/wasm';
import wasmUrl from '@ml2drender/wasm/renderer.wasm?url';
import { canvasPresenter } from '../src/paint-frame.ts';

const report = document.querySelector('pre')!;
const actual = document.querySelector('canvas')!.getContext('2d')!;
const reference = document.createElement('canvas').getContext('2d')!;
const zoom = 12;
const degree = 360 / (512 * 2 ** zoom);
const style = (x: number): StyleSpecification => ({
  version: 8,
  sources: { point: { type: 'geojson', data: {
    type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [x * degree, 0] },
  } } },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ea7437', 'background-opacity': 0.5 } },
    { id: 'marker', type: 'circle', source: 'point', paint: {
      'circle-color': '#70eece', 'circle-opacity': 0.65, 'circle-radius': 8,
    } },
  ],
});

function compare() {
  const { width, height } = actual.canvas;
  const a = actual.getImageData(0, 0, width, height).data;
  const b = reference.getImageData(0, 0, width, height).data;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) throw Error(`Mismatch at byte ${i}: ${a[i]} vs ${b[i]}`);
}

async function edits(wasm: WebAssembly.Module, size: number) {
  const session = createMapSession({ wasm, immutable: true, queryable: true, cache: { ttlMs: Infinity } });
  const view = { center: [0, 0] as [number, number], zoom, width: size, height: size };
  const full: number[] = [], partial: number[] = [];
  const presenter = canvasPresenter(actual);
  let painted = 0;
  reference.canvas.width = reference.canvas.height = size;
  try {
    for (let i = 0; i < 40; i++) {
      await session.submit({ style: style(i * 7 % 60), view });
      const frame = await session.render();
      if (!frame) throw Error('No visible frame');
      const update = getFrameUpdate(frame.image);
      if (i >= 8) {
        if (!update?.previous || update.dx || update.dy) throw Error('Missing stationary update');
        for (let j = 0; j < update.rects.length; j += 4) {
          const [x, y, x1, y1] = update.rects.subarray(j, j + 4);
          painted += (x1 - x) * (y1 - y);
        }
      }
      const show = (image: RenderedImage) => {
        const draw = () => presenter.draw(image);
        const all = () => reference.putImageData(new ImageData(image.data, size, size), 0, 0);
        for (const f of i % 2 ? [draw, all] : [all, draw]) {
          const t = performance.now();
          f();
          if (i >= 8) (f === draw ? partial : full).push(performance.now() - t);
        }
      };
      if (i === 3) continue; // The next frame must replace the whole canvas.
      if (!session.present(frame, show)) throw Error('Frame rejected');
      if (i < 8 || i % 8 === 7) compare();
    }
    const mean = (a: number[]) => a.reduce((sum, x) => sum + x, 0) / a.length;
    return { size, fullMs: mean(full), partialMs: mean(partial), pixels: painted / partial.length };
  } finally {
    presenter.dispose();
    session.dispose();
  }
}

async function run() {
  const wasm = await WebAssembly.compileStreaming(fetch(wasmUrl));
  const rows = [];
  for (const size of [512, 1024, 2048]) rows.push(await edits(wasm, size));
  report.textContent = 'PASS · upload time in ms per frame (32 samples)\n' +
    rows.map(row => `${row.size}²   full ${row.fullMs.toFixed(3)}   partial ${row.partialMs.toFixed(3)}   mean dirty pixels ${row.pixels}`).join('\n');
}
run().catch(e => { report.textContent = 'FAIL ' + e.stack; });
