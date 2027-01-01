// createBrowserMap submissions, drawn on this thread. Run: node tests/browser-map.ts
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createBrowserMap } from '../src/browser-entry.ts';
import type { StyleSpecification, SubmitOutcome, View } from '../src/index.ts';

const wasm = new WebAssembly.Module(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const listeners = new Map<string, (event: unknown) => void>();
const canvas = {
  width: 0, height: 0, tabIndex: -1, style: {},
  hasAttribute: () => false, removeAttribute() {},
  getContext: () => ({ putImageData() {} }),
  getBoundingClientRect: () => ({ left: 0, top: 0, width: 32, height: 32 }),
  addEventListener: (type: string, fn: (event: unknown) => void) => { listeners.set(type, fn); },
  removeEventListener: (type: string) => { listeners.delete(type); },
} as unknown as HTMLCanvasElement;

let reads = 0;
function style(color: string): StyleSpecification {
  const layers = [{ id: 'bg', type: 'background' as const, paint: { 'background-color': color } }];
  return Object.defineProperty({ version: 8, sources: {}, transition: { duration: 0 } }, 'layers', {
    enumerable: true, get() { reads++; return layers; },
  }) as unknown as StyleSpecification;
}

const waiting: ((outcome: SubmitOutcome) => void)[] = [];
/** Run an action that submits once and return its outcome and whether it read the style. */
async function after(action: () => void) {
  const before = reads;
  const outcome = await new Promise<SubmitOutcome>(resolve => { waiting.push(resolve); action(); });
  return { status: outcome.status, read: reads > before };
}
let view: View | undefined;
let map!: ReturnType<typeof createBrowserMap>;

// A declaration that was never valid is sent whole again, so its own problem is reported.
const first = await after(() => {
  map = createBrowserMap({
    canvas, wasm, execution: 'main', style: style('not a color'), center: [0, 0], zoom: 2, pixelRatio: () => 1, reducedMotion: () => true,
    scheduleFrame: () => 1, cancelFrame() {},
    onViewChange(next) { view = next; },
    onSubmit(outcome) { waiting.shift()!(outcome); },
  });
});
assert.equal(first.status, 'rejected');
assert.deepEqual(await after(() => map.update({ zoom: 3 })), { status: 'rejected', read: true });

const red = style('#ff0000');
assert.deepEqual(await after(() => map.update({ style: red })), { status: 'applied', read: true });

// A gesture and a camera update leave the declaration alone.
assert.deepEqual(await after(() => listeners.get('keydown')!({ key: '-', preventDefault() {} })), { status: 'applied', read: false });
assert.ok(view && view.zoom < 3);
assert.deepEqual(await after(() => map.update({ center: [10, 0], zoom: 4, bearing: 5 })), { status: 'applied', read: false });

// Anything else is read again, also the same object after an edit in place.
red.layers[0]!.paint = { 'background-color': '#00ff00' };
assert.deepEqual(await after(() => map.update({ style: red, zoom: 5 })), { status: 'applied', read: true });
const frame = (await map.session.render())!;
assert.deepEqual([[...frame.image.data.subarray(0, 3)], frame.view.center, frame.view.zoom, frame.view.bearing], [[0, 255, 0], [10, 0], 5, 5]);

// The camera still moves over the last valid declaration after a rejected one.
assert.equal((await after(() => map.update({ style: style('not a color') }))).status, 'rejected');
assert.deepEqual(await after(() => map.update({ zoom: 6 })), { status: 'applied', read: false });
map.dispose();
console.log('ok: browser-map');
