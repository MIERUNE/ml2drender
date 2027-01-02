import { createMapSession, type MapFrame, type StyleSpecification, type View } from '@ml2d/render';
import { attachMapCanvas, createCanvasPresenter, createWorkerSession } from '@ml2d/render/browser';
import wasmUrl from '@ml2d/render/renderer.wasm?url';
import { center, trajectory } from './trajectory.ts';
import { labelStats, motionStats, panResponse } from './experience-metrics.ts';

const canvas = document.querySelector('canvas')!;
const next = () => new Promise<number>(resolve => requestAnimationFrame(resolve));
async function resource(url: string) {
  const response = await fetch(url, { cache: 'no-store' });
  if (!response.ok) throw Error(`${response.status} ${url}`);
  return response;
}

const assets = '/fixtures/render/assets/';
async function bright() {
  const style: StyleSpecification = await (await resource(assets + 'styles/bright-v9.json')).json();
  style.sources.maplibre = { type: 'vector', tiles: ['local://tiles/{z}-{x}-{y}.mvt'], maxzoom: 14 };
  return style;
}

async function load(url: string) {
  if (!url.startsWith('local://')) throw Error(url);
  const file = decodeURIComponent(url.slice(8)).replace('bright-v9@2x.', 'bright-v9.')
    .replace('Open Sans Semibold,Arial Unicode MS Bold/7680-7935.pbf', 'Noto Sans Regular/7680-7935.pbf')
    .replace(/^glyphs\/Open Sans (Regular|Italic),Arial Unicode MS Regular\//, 'glyphs/Noto Sans Regular/');
  // Hold back one tile, then the glyphs, so intermediate pictures are observable.
  const latency = file.startsWith('glyphs/') ? 90 : file.endsWith('8803-5375.mvt') ? 60 : 20;
  const [data] = await Promise.all([
    resource(assets + file).then(r => r.arrayBuffer()), new Promise(resolve => setTimeout(resolve, latency)),
  ]);
  return new Uint8Array(data);
}

async function replay(pixelRatio: number, verify: boolean, memoryBytes: () => number) {
  const start = performance.now();
  const wasm = await WebAssembly.compileStreaming(resource(wasmUrl));
  const style = await bright();
  const setup = performance.now() - start;
  const textLayers = new Set(style.layers.filter(layer =>
    layer.type === 'symbol' && layer.layout?.['text-field'] && !layer.layout['icon-image']
  ).map(layer => layer.id));
  const path = [...trajectory(verify ? 12 : 60)].map(({ phase, view }) => ({ phase, view: { ...view, pixelRatio } }));
  let requests = 0, bytes = 0, firstGlyphRequest = 0, firstGlyphResponse = 0;
  let failure: unknown;
  const session = createMapSession({
    wasm, immutable: true, queryable: true, progressive: true, symbolFadeDuration: 180,
    onError(error) { failure = error; },
    async loadResource(url) {
      const glyph = url.startsWith('local://glyphs/');
      if (glyph) firstGlyphRequest ||= performance.now() - origin;
      const data = await load(url);
      if (glyph) firstGlyphResponse ||= performance.now() - origin;
      requests++;
      bytes += data.byteLength;
      return data;
    },
  });
  const presenter = createCanvasPresenter(canvas);
  const ctx = canvas.getContext('2d')!;
  let dirty = true;
  session.subscribe(() => { dirty = true; });
  function check(frame: MapFrame) {
    if (failure) throw failure;
    if (verify) {
      // Bright has an opaque background. Full readback belongs outside the timing run.
      const { width, height, data } = frame.image;
      const actual = ctx.getImageData(0, 0, width, height).data;
      const expected = new Uint32Array(data.buffer, data.byteOffset, data.length / 4);
      const pixels = new Uint32Array(actual.buffer, actual.byteOffset, actual.length / 4);
      for (let i = 0; i < pixels.length; i++) {
        if (pixels[i] !== expected[i]) throw Error(`Stale canvas at frame ${frame.sequence}, pixel ${i}`);
      }
    }
  }
  async function draw(panOrigin?: typeof path[number]['view']) {
    dirty = false;
    const frame = await session.render(performance.now(), panOrigin ? { panOrigin } : undefined);
    if (!frame || !session.present(frame, presenter.draw)) throw Error('Missing or rejected frame');
    check(frame);
    return frame;
  }
  const origin = performance.now();
  try {
    let firstMapPaint = 0, firstLabel = 0, complete = 0, frames = 0;
    let drawStart = 0, drawMs = 0;
    const labels: Set<string>[] = [];
    const ready = Promise.withResolvers<void>();
    function observe(frame: MapFrame) {
      const end = performance.now();
      drawMs += end - drawStart;
      check(frame);
      frames++;
      const at = end - origin;
      const { data } = frame.image;
      const pixels = new Uint32Array(data.buffer, data.byteOffset, data.length / 4);
      const visible = pixels.some(pixel => pixel !== pixels[0]);
      if (visible) firstMapPaint ||= at;
      else if (firstMapPaint) throw Error('Map disappeared while loading');
      if (verify || !firstLabel) {
        const { features } = session.presented.getSnapshot()!.queryRenderedFeatures();
        const hasText = features.some(f => textLayers.has(f.layer.id));
        // Placement can reserve a text box before any font data has arrived.
        if (hasText && firstGlyphResponse && drawStart - origin >= firstGlyphResponse) firstLabel ||= at;
        else if (verify && firstLabel) throw Error('All text labels disappeared while loading');
        if (verify) labels.push(new Set(features.filter(f => f.layer.type === 'symbol').map(f => f.key)));
      }
      if (!frame.isLoading && !frame.needsRedraw && !dirty) {
        complete = at;
        ready.resolve();
      }
    }
    // Exercise the real controller during loading. Only motion below uses a scripted clock.
    const controller = attachMapCanvas({
      ...session,
      render(now) {
        dirty = false;
        drawStart = performance.now();
        return session.render(now);
      },
      presentFrame(frame, commit) {
        const accepted = session.presentFrame(frame, commit);
        if (accepted) observe(frame as MapFrame);
        return accepted;
      },
    }, canvas, { presenter, onError: ready.reject });
    const timeout = setTimeout(() => ready.reject(failure ?? Error('Map did not settle')), 15000);
    try {
      const result = await session.submit({ style, view: path[0].view });
      if (result.status === 'rejected') throw Error(JSON.stringify(result.diagnostics));
      await ready.promise;
    } finally {
      clearTimeout(timeout);
      controller.dispose();
    }
    const stability = labelStats(labels);
    if (!firstMapPaint || !firstLabel || (verify && !stability.final)) throw Error('Missing map or labels');
    const cold = { firstMapPaint, firstGlyphRequest, firstGlyphResponse, firstLabel, complete, frames, drawMs, requests, bytes };
    const motion = [];
    for (const phase of ['pan', 'zoom', 'rotate']) {
      const durations: number[] = [], intervals: number[] = [];
      let last = 0;
      for (const sample of path) {
        if (sample.phase !== phase) continue;
        const time = await next();
        if (last) intervals.push(time - last);
        last = time;
        const before = performance.now();
        await session.submit({ style, view: sample.view });
        const frame = await draw();
        durations.push(performance.now() - before);
        if (verify) {
          const { data } = frame.image;
          const pixels = new Uint32Array(data.buffer, data.byteOffset, data.length / 4);
          if (!pixels.some(pixel => pixel !== pixels[0])) throw Error(`Blank frame during ${phase}`);
        }
      }
      intervals.push(await next() - last);
      motion.push({ phase, ...motionStats(durations, intervals) });
    }
    const peakWasmBytes = memoryBytes();
    // Cross the old 16 MiB retention limit, with picking and labels enabled.
    let largePanPeakBytes;
    if (!verify && pixelRatio === 2) {
      const base = { ...path[0].view, zoom: 16, width: 1440, height: 800 };
      const started = performance.now();
      for (let i = 0; i <= 6; i++) {
        const center: [number, number] = [base.center[0] + i * .0001, base.center[1]];
        await session.submit({ style, view: { ...base, center } });
        for (;;) {
          await next();
          if (performance.now() - started > 15000) throw Error('Large pan did not settle');
          const frame = await draw(base);
          if (!frame.isLoading && !frame.needsRedraw && !dirty) break;
        }
      }
      largePanPeakBytes = memoryBytes();
    }
    return { pixelRatio, setup, cold, stability, motion, peakWasmBytes, largePanPeakBytes };
  } finally {
    presenter.dispose();
    session.dispose();
  }
}

async function workerPan(pixelRatio: number) {
  const style = await bright();
  const worker = new Worker(new URL('./experience.worker.ts', import.meta.url), { type: 'module' });
  const count = 96;
  const zoom = 15.25;
  const degree = 360 / (512 * 2 ** zoom);
  const stride = 2;
  const gap = 65;
  const crossing = Math.floor(gap / stride); // Zero-based index of the first input east of the boundary.
  const camera = (step: number): View => ({
    center: [center[0] + (step * stride - 256 - gap) * degree, center[1]], zoom, width: 512, height: 512, pixelRatio,
  });
  const base = camera(0);
  const inputs: number[] = [];
  const frames: { index: number; at: number }[] = [];
  const done = Promise.withResolvers<MapFrame>();
  let timer: ReturnType<typeof setInterval> | undefined;
  let firstEast: number | undefined;
  let requests = 0, superseded = 0, draws = 0;
  const session = createWorkerSession(worker, {
    immutable: true, onError: done.reject, onResourceError: done.reject,
    loadResource(url) {
      if (url.includes('/14-8803-')) firstEast ??= performance.now();
      requests++;
      return load(url);
    },
  });
  function submit(view: View) {
    void session.submit({ style, view }).then(result => {
      if (result.status === 'superseded') superseded++;
      if (result.status === 'rejected') done.reject(Error(JSON.stringify(result.diagnostics)));
    }, done.reject);
  }
  function input() {
    inputs.push(performance.now());
    submit(camera(inputs.length));
    if (inputs.length === count) clearInterval(timer);
  }
  const controller = attachMapCanvas({
    ...session,
    render(now) {
      // Include repeated and unpresented draws up to the first final position.
      if (inputs.length && frames.at(-1)?.index !== count - 1) draws++;
      return session.render(now, inputs.length && inputs.length < count ? { panOrigin: base } : undefined);
    },
    presentFrame(frame, commit) {
      if (!session.presentFrame(frame, commit)) return false;
      const at = performance.now();
      const step = Math.round((frame.view.center[0] - base.center[0]) / (stride * degree));
      if (step > 0) frames.push({ index: step - 1, at });
      if (!frame.isLoading && !frame.needsRedraw) {
        if (!step && timer === undefined) timer = setInterval(input, 8);
        if (step === count) done.resolve(frame as MapFrame);
      }
      return true;
    },
  }, canvas, { onError: done.reject });
  const timeout = setTimeout(() => done.reject(Error('Worker pan did not settle')), 20000);
  try {
    submit(base);
    const frame = await done.promise;
    const { width, height, data } = frame.image;
    const actual = canvas.getContext('2d')!.getImageData(0, 0, width, height).data;
    const pixels = new Uint32Array(data.buffer, data.byteOffset, data.length / 4);
    if (!pixels.some(p => p !== pixels[0])) throw Error('Blank worker canvas');
    if (!actual.every((v, i) => v === data[i])) throw Error('Stale worker canvas');
    if (firstEast === undefined) throw Error('Missing east tile request');
    return { ...panResponse(inputs, frames), draws, superseded, requests, eastRequestMs: firstEast - inputs[crossing] };
  } finally {
    clearInterval(timer);
    clearTimeout(timeout);
    controller.dispose();
    session.dispose();
    worker.terminate();
  }
}

Object.assign(window, { replay, workerPan });
