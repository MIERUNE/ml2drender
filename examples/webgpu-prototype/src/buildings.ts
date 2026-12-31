// A synthetic district at the equator. Local drawing coordinates are CSS pixels at zoom 17.
import { Core, loadCore } from './core.ts';
import { Executor } from './executor.ts';
import { toLngLat, view } from './scene.ts';

const canvas = document.querySelector('canvas')!;
const pitch = document.querySelector<HTMLInputElement>('#pitch')!;
const lighting = document.querySelector<HTMLInputElement>('#lighting')!;
const hill = document.querySelector<HTMLInputElement>('#hill')!;
const road = document.querySelector<HTMLInputElement>('#road')!;
const height = document.querySelector<HTMLInputElement>('#height')!;
const opacity = document.querySelector<HTMLInputElement>('#opacity')!;
const hit = document.querySelector('#hit')!;
const location = (x: number, y: number) => toLngLat(256 + (x - 256) / 32, 256 + (y - 256) / 32);
const ring = (x: number, y: number, w: number, h: number) =>
  [location(x, y), location(x + w, y), location(x + w, y + h), location(x, y + h), location(x, y)];

const names = new Map<number, string>();
function groundFeature(id: number, name: string, geometry: object) {
  names.set(id, name);
  return { type: 'Feature', id, properties: { name }, geometry };
}
function districts() {
  const blocks = Array.from({ length: 25 }, (_, i) => {
    const x = 33 + 90 * (i % 5), y = 33 + 90 * Math.floor(i / 5);
    const name = [0, 4, 10, 19, 21].includes(i) ? 'Park' : i % 5 === 3 ? 'Commercial' : 'Residential';
    return groundFeature(100 + i, name, { type: 'Polygon', coordinates: [ring(x, y, 78, 78)] });
  });
  const bank = (offset: number) => Array.from({ length: 41 }, (_, i) =>
    location(-57 + 15 * i, 511 + 19 * Math.sin(i / 5) + offset));
  const water = [...bank(0), ...bank(19).reverse()];
  blocks.push(groundFeature(151, 'River', { type: 'Polygon', coordinates: [[...water, water[0]!]] }));
  return blocks;
}
function streets() {
  return Array.from({ length: 12 }, (_, i) => {
    const k = 27 + (i % 6) * 90;
    const coordinates = i < 6 ? [location(27, k), location(477, k)] : [location(k, 27), location(k, 477)];
    return groundFeature(200 + i, i === 3 || i === 9 ? 'Avenue' : 'Street', { type: 'LineString', coordinates });
  });
}
const source = (features: object[]) => ({ type: 'geojson', data: { type: 'FeatureCollection', features } });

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
  sources: { city: source(buildings), land: source(districts()), roads: source(streets()) },
  layers: [
    { id: 'ground', type: 'background', paint: { 'background-color': '#e3e8e5' } },
    { id: 'parcels', type: 'fill', source: 'land', paint: {
      'fill-color': ['match', ['get', 'name'], 'Park', '#88c696', 'Commercial', '#efcfa8', 'River', '#64b6cc', '#e9dfca'],
      'fill-opacity': 0.86,
    } },
    { id: 'casing', type: 'line', source: 'roads', layout: { 'line-cap': 'round' },
      paint: { 'line-color': '#a39f8e', 'line-width': road.valueAsNumber + 2 } },
    { id: 'streets', type: 'line', source: 'roads', layout: { 'line-cap': 'round' },
      paint: { 'line-color': '#fffefa', 'line-width': road.valueAsNumber } },
    { id: 'markings', type: 'line', source: 'roads', filter: ['==', ['get', 'name'], 'Avenue'],
      paint: { 'line-color': '#d99336', 'line-width': 1.5, 'line-dasharray': [4, 3] } },
    ...[true, false].map(isTower => ({
      id: isTower ? 'tower' : 'blocks', type: 'fill-extrusion', source: 'city',
      filter: [isTower ? '==' : '!=', ['id'], tower],
      paint: {
        'fill-extrusion-height': ['get', 'meters'],
        'fill-extrusion-color': ['case', ['==', ['id'], tower], '#ef7333',
          ['interpolate', ['linear'], ['get', 'meters'], 6, '#b9d3cc', 50, '#237378']],
        'fill-extrusion-opacity': opacity.valueAsNumber / 100,
      },
    })),
  ],
};
// Fixed geographic samples and a separate camera so moving the view never
// changes the terrain itself. Each grid cell covers about 14 meters.
function landscape(relief: number) {
  const [west, north] = toLngLat(208, 208), [east, south] = toLngLat(304, 304);
  const size = 129;
  const elevations = Float32Array.from({ length: size * size }, (_, i) => {
    const x = (i % size - 64) * 24, y = (Math.floor(i / size) - 64) * 24;
    const peak = (a: number, b: number, r: number) => Math.exp(-((x - a) ** 2 + (y - b) ** 2) / (r * r));
    return relief * (peak(-220, -210, 190) + 0.78 * peak(190, 255, 135) + 0.75 * peak(290, -510, 260));
  });
  return { bounds: [west, south, east, north] as [number, number, number, number], columns: size, rows: size, elevations };
}
try {
  const camera = () => ({ ...view(), zoom: 16.6, pitch: pitch.valueAsNumber, pixelRatio: 2 });
  const core = new Core(await loadCore('ml2drender_wasm.wasm'), style, camera());
  const gpu = await Executor.create(canvas);
  let lastHill = -1, lastPitch = pitch.valueAsNumber;
  let lastWidth = road.valueAsNumber;
  let lastOpacity = opacity.valueAsNumber;
  let pointer: [number, number] | undefined;
  function pick() {
    const id = pointer && gpu.hits(...pointer)[0];
    hit.textContent = id ? names.get(id) ?? `Building ${id} · ${buildings[id - 1]!.properties.meters} m` : 'Ground';
  }
  function draw() {
    const feature = buildings[tower - 1]!;
    const edits: object[] = [];
    if (feature.properties.meters !== height.valueAsNumber) {
      feature.properties.meters = height.valueAsNumber;
      edits.push({ type: 'update-geojson', id: 'city', upsert: [feature], remove: [] });
    }
    if (road.valueAsNumber !== lastWidth) {
      lastWidth = road.valueAsNumber;
      edits.push({ type: 'paint', id: 'streets', property: 'line-width', value: lastWidth },
        { type: 'paint', id: 'casing', property: 'line-width', value: lastWidth + 2 });
    }
    if (opacity.valueAsNumber !== lastOpacity) {
      lastOpacity = opacity.valueAsNumber;
      for (const id of ['tower', 'blocks']) edits.push({ type: 'paint', id, property: 'fill-extrusion-opacity', value: lastOpacity / 100 });
    }
    gpu.change(core, () => {
      if (lastHill !== hill.valueAsNumber) core.setTerrain(landscape(lastHill = hill.valueAsNumber));
      if (lastPitch !== pitch.valueAsNumber) {
        core.setView(camera());
        lastPitch = pitch.valueAsNumber;
      }
      if (edits.length) core.edit(edits);
    });
    document.querySelector('#pitchValue')!.textContent = pitch.value + '°';
    document.querySelector('#hillValue')!.textContent = hill.value + ' m';
    document.querySelector('#roadValue')!.textContent = road.value + ' px';
    document.querySelector('#heightValue')!.textContent = height.value + ' m';
    document.querySelector('#opacityValue')!.textContent = opacity.value + '%';
    pick();
  }
  canvas.onpointermove = e => {
    pointer = [e.offsetX * 512 / canvas.clientWidth, e.offsetY * 512 / canvas.clientHeight];
    pick();
  };
  canvas.onpointerleave = () => { pointer = undefined; pick(); };
  function setLighting() {
    gpu.setGroundLighting(lighting.valueAsNumber / 100);
    document.querySelector('#lightingValue')!.textContent = lighting.value + '%';
  }
  lighting.oninput = () => { setLighting(); gpu.redraw(); };
  setLighting();
  pitch.oninput = hill.oninput = road.oninput = height.oninput = opacity.oninput = draw;
  draw();
} catch (error) {
  hit.textContent = String(error);
  throw error;
}
