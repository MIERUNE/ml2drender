// Bundled and served by run.ts. Loads one map over the simulated network of ../map-experience.ts.
import { createMapSession, type GlyphRequest, type RenderedImage } from '@src/index.ts';

const query = new URLSearchParams(location.search);
const [width, height, pixelRatio, rtt, mbps] = ['width', 'height', 'pixelRatio', 'rtt', 'mbps'].map(name => Number(query.get(name)));
const mode = query.get('mode');
const FRAME = 1000 / 60, ZOOM = 14, CENTER = [139.7671, 35.6812];

// Every recorded response, so that only the simulated network delays them.
const bundle = await (await fetch('/bundle')).arrayBuffer();
const headerLength = new DataView(bundle).getUint32(0, true);
const header: [url: string, offset: number, length: number, wire: number][] =
  JSON.parse(new TextDecoder().decode(new Uint8Array(bundle, 4, headerLength)));
const files = new Map(header.map(([url, offset, length, wire]) =>
  [url, { bytes: offset < 0 ? null : new Uint8Array(bundle, 4 + headerLength + offset, length), wire }]));
const wasm = await WebAssembly.compileStreaming(fetch('/ml2drender.wasm'));
const style = JSON.parse(new TextDecoder().decode(files.get('https://tiles.openfreemap.org/styles/liberty')!.bytes!));
await fetch('/ready'); // The runner slows the CPU down from here.

let requests = 0, bytes = 0, free = 0;
async function arrive(start: number, wire: number) {
  requests++;
  bytes += wire;
  free = Math.max(start + rtt, free) + wire * 8 / (mbps * 1000);
  await new Promise(resolve => setTimeout(resolve, Math.max(0, free - performance.now())));
}
const session = createMapSession({
  wasm,
  localIdeographFontFamily: mode === 'device' ? 'sans-serif' : false,
  localIdeographLang: 'ja',
  async loadResource(url) {
    const file = files.get(url);
    if (!file) throw new Error(`Not recorded: ${url}`);
    await arrive(performance.now(), file.wire);
    return file.bytes && file.bytes.slice();
  },
  ...(mode === 'characters' && {
    async loadGlyphs(wanted: readonly GlyphRequest[]) {
      // The time the server takes counts toward the round trip.
      const start = performance.now();
      const { wire, pbfs } = await (await fetch('/glyphs', { method: 'POST', body: JSON.stringify(wanted) })).json();
      await arrive(start, wire);
      return pbfs.map((pbf: string) => Uint8Array.from(atob(pbf), c => c.charCodeAt(0)));
    },
  }),
});

const canvas = document.querySelector('canvas')!;
canvas.width = Math.round(width * pixelRatio);
canvas.height = Math.round(height * pixelRatio);
canvas.style.width = `${width}px`;
const context = canvas.getContext('2d')!;
let dirty = true, wake: (() => void) | undefined;
session.subscribe(() => { dirty = true; wake?.(); });

/** Every fourth pixel in both directions, enough to compare frames. */
function thumbnail({ data, width, height }: RenderedImage) {
  const out = new Uint8Array(Math.ceil(width / 4) * Math.ceil(height / 4) * 3);
  let n = 0;
  for (let y = 0; y < height; y += 4) for (let x = 0; x < width; x += 4) {
    const i = (y * width + x) * 4;
    out[n++] = data[i]; out[n++] = data[i + 1]; out[n++] = data[i + 2];
  }
  return out;
}
const difference = (a: Uint8Array, b: Uint8Array) => a.reduce((sum, v, i) => sum + Math.abs(v - b[i]), 0);
const view = (x: number) => ({
  center: [CENTER[0] + x * 360 / (512 * 2 ** ZOOM), CENTER[1]] as [number, number], zoom: ZOOM, width, height, pixelRatio,
});

let overrun = 0, longestFrame = 0;
/** Draw on each notification until nothing is missing. */
async function settle(seen?: (at: number, image: RenderedImage) => void) {
  for (;;) {
    if (!dirty) await new Promise<void>(resolve => { wake = resolve; });
    await new Promise(requestAnimationFrame);
    dirty = false;
    const start = performance.now();
    const frame = await session.render();
    if (!frame || !session.present(frame, ({ data, width, height }) => context.putImageData(new ImageData(data, width, height), 0, 0))) continue;
    const end = performance.now();
    overrun += Math.max(0, end - start - FRAME);
    longestFrame = Math.max(longestFrame, end - start);
    seen?.(end, frame.image);
    if (!frame.isLoading && !frame.needsRedraw && !dirty) return end;
  }
}

const origin = performance.now();
await session.submit({ style, view: view(0) });
const frames: { at: number; pixels: Uint8Array }[] = [];
const complete = await settle((at, image) => { frames.push({ at: at - origin, pixels: thumbnail(image) }); }) - origin;
const empty = frames[0].pixels, final = frames.at(-1)!.pixels, range = difference(empty, final);
const left = frames.map(({ pixels }) => Math.min(1, difference(pixels, final) / range));
const cold = {
  firstMapPaint: frames.find(({ pixels }) => difference(pixels, empty) > 0)!.at,
  speedIndex: frames[0].at + frames.slice(1).reduce((sum, { at }, i) => sum + (at - frames[i].at) * left[i], 0),
  complete, overrun, longestFrame, frames: frames.length, requests, megabytes: bytes / 1e6,
};
const picture = await new Promise<Blob | null>(resolve => { canvas.toBlob(resolve); });

// Jump to the east, where other characters appear.
bytes = 0;
const start = performance.now();
await session.submit({ style, view: view(600) });
const moved = { movedComplete: await settle() - start, movedMegabytes: bytes / 1e6 };
await fetch('/picture', { method: 'POST', body: picture });
await fetch('/done', { method: 'POST', body: JSON.stringify({ ...cold, ...moved }) });
