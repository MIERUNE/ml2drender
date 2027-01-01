// Drag any corner of the blue parcel.
import { Core, loadCore } from './core.ts';
import { Executor } from '../../../packages/ml2drender/src/webgpu/executor.ts';
import { features, middle, MIDDLE, replace, style, toLngLat, view } from './scene.ts';

const canvas = document.querySelector('canvas')!;
const status = document.querySelector('output')!;
const core = new Core(await loadCore('ml2drender_wasm.wasm'), style(features(10_000), false, 'outlined'), view());
const gpu = await Executor.create(canvas);
let shape = middle();
let corner = -1;
let queued = false;

function draw() {
  queued = false;
  const start = performance.now();
  gpu.change(core, () => core.edit([replace(shape)]));
  status.value = `${(performance.now() - start).toFixed(1)} ms, ${gpu.uploaded} bytes uploaded`;
}
function submit() {
  if (!queued) { queued = true; requestAnimationFrame(draw); }
}
canvas.addEventListener('pointerdown', event => {
  if (!gpu.hits(event.offsetX, event.offsetY).includes(MIDDLE)) return;
  const [lng, lat] = toLngLat(event.offsetX, event.offsetY);
  const distance = ([x, y]: number[]) => Math.hypot(x! - lng, y! - lat);
  const ring = shape.geometry.coordinates[0]!.slice(0, 4);
  corner = ring.indexOf(ring.reduce((a, b) => (distance(b) < distance(a) ? b : a)));
  canvas.setPointerCapture(event.pointerId);
});
canvas.addEventListener('pointermove', event => {
  if (corner < 0) return;
  const ring = shape.geometry.coordinates[0]!.slice(0, 4);
  ring[corner] = toLngLat(event.offsetX, event.offsetY);
  shape = { ...shape, geometry: { type: 'Polygon', coordinates: [[...ring, ring[0]!]] } };
  submit();
});
canvas.addEventListener('pointerup', () => { corner = -1; });
draw();
