// Browser replay. Serve this module with the package TypeScript stripped to JS.
import { createMapSession, getFrameUpdate } from '../../../packages/ml2drender/src/index.ts';
import { attachMapCanvas } from '../../../packages/ml2drender/src/browser-entry.ts';

const style = {
  version: 8,
  sources: { points: { type: 'geojson', data: { type: 'FeatureCollection',
    features: Array.from({ length: 10000 }, (_, id) => ({
      type: 'Feature', id, properties: {},
      geometry: { type: 'Point', coordinates: [13.405 + (id % 100 - 50) * 0.000104, 52.52 + (Math.floor(id / 100) - 50) * 0.000067] },
    })),
  } } },
  layers: [
    { id: 'paper', type: 'background', paint: { 'background-color': '#fff' } },
    { id: 'dots', type: 'circle', source: 'points', paint: { 'circle-radius': 2, 'circle-color': '#215493' } },
  ],
};

export async function replay(wasm, pixelRatio, pixelPan, queryable = false) {
  let view = { center: [13.405, 52.52], zoom: 15.25, width: 496, height: 384, pixelRatio };
  const session = createMapSession({ wasm, immutable: true, queryable, reusePixelBuffer: true });
  const canvas = document.createElement('canvas');
  canvas.style.cssText = 'display:block;width:496px;height:384px';
  document.body.appendChild(canvas);
  let tick, applied, presented, reject, shifts = 0;
  const durations = [], draws = [];
  const render = session.render.bind(session);
  session.render = async (...args) => {
    const frame = await render(...args);
    const update = getFrameUpdate(frame.image);
    if (update?.dx || update?.dy) shifts++;
    return frame;
  };
  const off = session.presented.subscribe(map => { if (map) presented?.(); });
  const host = attachMapCanvas(session, canvas, {
    pixelPan, inertia: false, getView: () => view,
    onViewChange(v) { view = v; applied = session.submit({ view, style }); },
    scheduleFrame(cb) { tick = cb; return 1; },
    cancelFrame() { tick = undefined; },
    onError(error) { reject(error); },
  });
  const pointer = (kind, t) => canvas.dispatchEvent(new PointerEvent(kind, {
    pointerId: 1, pointerType: 'mouse', clientX: 180 + t * 145.32, clientY: 180 + t * 56.27,
  }));
  async function draw() {
    const cb = tick;
    tick = undefined;
    if (!cb) throw Error('missing draw');
    await new Promise((resolve, fail) => { presented = resolve; reject = fail; cb(performance.now()); });
  }
  try {
    await session.submit({ view, style });
    await draw();
    pointer('pointerdown', 0);
    for (let step = 1; step <= 63; step++) {
      await new Promise(requestAnimationFrame);
      const start = performance.now();
      pointer('pointermove', step / 63);
      await applied;
      const ready = performance.now();
      await draw();
      const end = performance.now();
      durations.push(end - start);
      draws.push(end - ready);
    }
    pointer('pointerup', 1);
    if (pixelPan) await draw();
    const fresh = createMapSession({ wasm, immutable: true, queryable });
    try {
      await fresh.submit({ view, style });
      const frame = await fresh.render();
      const pixels = canvas.getContext('2d').getImageData(0, 0, canvas.width, canvas.height).data;
      const data = frame.image.data;
      if (pixels.length !== data.length || pixels.some((x, i) => x !== data[i])) throw Error('settled image differs');
    } finally { fresh.dispose(); }
    const percentiles = values => {
      values.sort((a, b) => a - b);
      return [values[31], values[59]].map(x => +x.toFixed(3));
    };
    return { pixelRatio, pixelPan, queryable, shifts, total: percentiles(durations), draw: percentiles(draws) };
  } finally {
    off();
    host.dispose();
    session.dispose();
    canvas.remove();
  }
}
