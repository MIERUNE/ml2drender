// A synthetic block at the equator. At zoom 17 the view spans about 306 m.
import { Core, loadCore } from './core.ts';
import { Executor } from './executor.ts';
import { toLngLat, view } from './scene.ts';

const canvas = document.querySelector('canvas')!;
const height = document.querySelector<HTMLInputElement>('#height')!;
const opacity = document.querySelector<HTMLInputElement>('#opacity')!;
const hit = document.querySelector('#hit')!;
const ring = (x: number, y: number, w: number, h: number) =>
  [[0, 0], [w, 0], [w, h], [0, h], [0, 0]].map(([u, v]) =>
    toLngLat(256 + (x + u! - 256) / 32, 256 + (y + v! - 256) / 32));

const tower = 9;
const buildings = Array.from({ length: 25 }, (_, i) => {
  const id = i + 1;
  const x = 38 + 90 * (i % 5), y = 38 + 90 * Math.floor(i / 5);
  const w = 50 + (i * 7 % 20), h = 46 + (i * 17 % 22);
  const coordinates = [ring(x, y, w, h)];
  if (i % 3 === 0) coordinates.push(ring(x + 12, y + 12, w - 24, h - 24).reverse());
  return { type: 'Feature', id, properties: { meters: 6 + i * 29 % 44 },
    geometry: { type: 'Polygon', coordinates } };
});
const style = {
  version: 8,
  sources: { city: { type: 'geojson', data: { type: 'FeatureCollection', features: buildings } } },
  layers: [
    { id: 'ground', type: 'background', paint: { 'background-color': '#e3e8e5' } },
    { id: 'blocks', type: 'fill-extrusion', source: 'city', paint: {
      'fill-extrusion-height': ['get', 'meters'],
      'fill-extrusion-color': ['case', ['==', ['id'], tower], '#ef7333',
        ['interpolate', ['linear'], ['get', 'meters'], 6, '#b9d3cc', 50, '#237378']],
      'fill-extrusion-opacity': opacity.valueAsNumber / 100,
    } },
  ],
};
try {
  const core = new Core(await loadCore('ml2drender_wasm.wasm'), style, { ...view(), zoom: 17, pixelRatio: 2 });
  const gpu = await Executor.create(canvas);
  let lastOpacity = opacity.valueAsNumber;
  let pointer: [number, number] | undefined;
  function pick() {
    const id = pointer && gpu.hits(...pointer)[0];
    hit.textContent = id ? `Building ${id} · ${buildings[id - 1]!.properties.meters} m` : 'Ground';
  }
  function draw() {
    const feature = buildings[tower - 1]!;
    const edits: object[] = [];
    if (feature.properties.meters !== height.valueAsNumber) {
      feature.properties.meters = height.valueAsNumber;
      edits.push({ type: 'update-geojson', id: 'city', upsert: [feature], remove: [] });
    }
    if (opacity.valueAsNumber !== lastOpacity) {
      lastOpacity = opacity.valueAsNumber;
      edits.push({ type: 'paint', id: 'blocks', property: 'fill-extrusion-opacity', value: lastOpacity / 100 });
    }
    gpu.change(core, () => { if (edits.length) core.edit(edits); });
    document.querySelector('#heightValue')!.textContent = height.value + ' m';
    document.querySelector('#opacityValue')!.textContent = opacity.value + '%';
    pick();
  }
  canvas.onpointermove = e => {
    pointer = [e.offsetX * 512 / canvas.clientWidth, e.offsetY * 512 / canvas.clientHeight];
    pick();
  };
  canvas.onpointerleave = () => { pointer = undefined; pick(); };
  height.oninput = opacity.oninput = draw;
  draw();
} catch (error) {
  hit.textContent = String(error);
  throw error;
}
