// A synthetic district at the equator. Local drawing coordinates are CSS pixels at zoom 17.
import { Core, loadCore } from './core.ts';
import { terrainFromTiles } from './terrain.ts';
import { Executor } from '../../../packages/ml2drender/src/webgpu/executor.ts';
import { toLngLat, view } from './scene.ts';

const canvas = document.querySelector('canvas')!;
const pitch = document.querySelector<HTMLInputElement>('#pitch')!;
const bearing = document.querySelector<HTMLInputElement>('#bearing')!;
const lighting = document.querySelector<HTMLInputElement>('#lighting')!;
const hill = document.querySelector<HTMLInputElement>('#hill')!;
const road = document.querySelector<HTMLInputElement>('#road')!;
const height = document.querySelector<HTMLInputElement>('#height')!;
const opacity = document.querySelector<HTMLInputElement>('#opacity')!;
const hit = document.querySelector('#hit')!;
const location = (x: number, y: number) => toLngLat(256 + (x - 256) / 32, 256 + (y - 256) / 32);
const ring = (x: number, y: number, w: number, h: number) =>
  [location(x, y), location(x + w, y), location(x + w, y + h), location(x, y + h), location(x, y)];

const dense = new URLSearchParams(window.location.search).has('dense');
const names = new Map<number, string>();
function groundFeature(id: number, name: string, geometry: object) {
  if (dense) id += 1024;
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

const shape = document.querySelector<HTMLSelectElement>('#shape')!;
const profiles = Array.from(shape.options).slice(1).map(o => o.value);
const shadow = document.querySelector<HTMLInputElement>('#shadow')!;
const controls = [
  ['rise', 'paint', 'roof-height', ' m'],
  ['direction', 'layout', 'roof-direction', '°'],
  ['corners', 'layout', 'rounded-corner-distance', ' m'],
  ['wall', 'paint', 'ambient-occlusion-wall-intensity', '%'],
  ['ground', 'paint', 'ambient-occlusion-ground-intensity', '%'],
  ['wallRadius', 'paint', 'ambient-occlusion-wall-radius', ' m'],
  ['groundRadius', 'paint', 'ambient-occlusion-ground-radius', ' m'],
] as const;
const slider = (id: string) => document.querySelector<HTMLInputElement>('#' + id)!;
function lightInputs() {
  return {
    shadow: shadow.valueAsNumber / 100,
    sunPosition: [1.15, slider('sun').valueAsNumber, 90 - slider('elevation').valueAsNumber],
    direct: slider('direct').valueAsNumber / 100,
    ambient: slider('ambient').valueAsNumber / 100,
    sunTint: slider('sunTint').value,
    skyTint: slider('skyTint').value,
  };
}
const tower = 9;
const buildings = Array.from({ length: dense ? 1024 : 25 }, (_, i) => {
  const id = i + 1;
  if (dense) {
    const coordinates = [ring(i % 32 * 16, Math.floor(i / 32) * 16, 11, 10)];
    return { type: 'Feature', id, properties: { meters: 6 + i % 38, profile: 'flat' },
      geometry: { type: 'Polygon', coordinates } };
  }
  const x = 38 + 90 * (i % 5), y = 38 + 90 * Math.floor(i / 5);
  const w = 50 + (i * 7 % 20), h = 46 + (i * 17 % 22);
  const coordinates = [ring(x, y, w, h)];
  if (i % 3 === 0) coordinates.push(ring(x + 12, y + 12, w - 24, h - 24).reverse());
  return { type: 'Feature', id, properties: { meters: 6 + i * 29 % 44, profile: i % 3 === 0 ? 'flat' : profiles[i % profiles.length] },
    geometry: { type: 'Polygon', coordinates } };
});
export const style = {
  version: 8,
  state: Object.fromEntries(Object.entries(lightInputs()).map(([key, value]) => [key, { default: value }])),
  light: {
    anchor: 'map', position: ['global-state', 'sunPosition'], 'shadow-intensity': ['global-state', 'shadow'],
    intensity: ['global-state', 'direct'], 'ambient-intensity': ['global-state', 'ambient'],
    color: ['global-state', 'sunTint'], 'ambient-color': ['global-state', 'skyTint'],
  },
  sources: {
    city: source(buildings), land: source(districts()), roads: source(streets()),
    stops: source([117, 297, 387].map((x, i) => groundFeature(301 + i, 'Transit stop ' + (i + 1),
      { type: 'Point', coordinates: location(x, 207) }))),
  },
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
    { id: 'stops', type: 'circle', source: 'stops', paint: {
      'circle-radius': 5, 'circle-color': '#185792', 'circle-stroke-color': '#fff', 'circle-stroke-width': 2,
      'circle-pitch-alignment': 'map', 'circle-pitch-scale': 'map',
    } },
    ...[true, false].map(isTower => ({
      id: isTower ? 'tower' : 'blocks', type: 'fill-extrusion', source: 'city',
      filter: [isTower ? '==' : '!=', ['id'], tower],
      layout: {
        'fill-extrusion-roof-shape': isTower ? 'flat' : ['get', 'profile'],
        'fill-extrusion-roof-direction': slider('direction').valueAsNumber,
        'fill-extrusion-rounded-corner-distance': slider('corners').valueAsNumber,
      },
      paint: {
        'fill-extrusion-roof-color': isTower ? '#ef7333' : '#e4ad7b',
        'fill-extrusion-roof-height': slider('rise').valueAsNumber,
        'fill-extrusion-ambient-occlusion-wall-intensity': slider('wall').valueAsNumber / 100,
        'fill-extrusion-ambient-occlusion-wall-radius': slider('wallRadius').valueAsNumber,
        'fill-extrusion-ambient-occlusion-ground-intensity': slider('ground').valueAsNumber / 100,
        'fill-extrusion-ambient-occlusion-ground-radius': slider('groundRadius').valueAsNumber,
        'fill-extrusion-height': ['get', 'meters'],
        'fill-extrusion-color': ['case', ['==', ['id'], tower], '#ef7333',
          ['interpolate', ['linear'], ['get', 'meters'], 6, '#b9d3cc', 50, '#237378']],
        'fill-extrusion-opacity': opacity.valueAsNumber / 100,
      },
    })),
  ],
};
// The camera is centered at the junction of four synthetic z16 DEM tiles.
// Each spans 1024 local z17 pixels. The grid and the city use the same origin.
// Only the amplitude changes. Keep the unit elevations in double precision
// so each slider update still rounds to Float32 after multiplication.
const unitHills = Array.from({ length: 4 }, (_, k) => {
  const col = k % 2, row = Math.floor(k / 2), size = 128;
  const unit = Float64Array.from({ length: size * size }, (_, i) => {
    const x = (col - 1 + (i % size + 0.5) / size) * 1024;
    const y = (row - 1 + (Math.floor(i / size) + 0.5) / size) * 1024;
    const peak = (a: number, b: number, r: number) => Math.exp(-((x - a) ** 2 + (y - b) ** 2) / (r * r));
    return peak(-220, -210, 190) + 0.78 * peak(190, 255, 135) + 0.75 * peak(290, -510, 260);
  });
  return { col, row, unit };
});

export function landscape(relief: number) {
  const cover = { z: 16, x: 32783, y: 32767, across: 2, down: 2 };
  const tiles = unitHills.map(({ col, row, unit }) => {
    const elevations = new Float32Array(unit.length);
    for (let i = 0; i < unit.length; i++) elevations[i] = relief * unit[i]!;
    return { z: cover.z, x: cover.x + col, y: cover.y + row, elevations };
  });
  return terrainFromTiles(cover, tiles, 64);
}
try {
  const samples = document.querySelector<HTMLSelectElement>('#samples')!;
  const ratio = document.querySelector<HTMLSelectElement>('#ratio')!;
  const camera = () => ({ ...view(), zoom: 16.6, bearing: bearing.valueAsNumber, pitch: pitch.valueAsNumber, pixelRatio: Number(ratio.value) });
  const core = new Core(await loadCore('ml2drender_wasm.wasm'), style, camera());
  const gpu = await Executor.create(canvas);
  let lastHill = -1, lastBearing = bearing.valueAsNumber, lastPitch = pitch.valueAsNumber;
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
      if (lastPitch !== pitch.valueAsNumber || lastBearing !== bearing.valueAsNumber) {
        lastBearing = bearing.valueAsNumber;
        core.setView(camera());
        lastPitch = pitch.valueAsNumber;
      }
      if (edits.length) core.edit(edits);
    });
    update('bearing', '°');
    document.querySelector('#pitchValue')!.textContent = pitch.value + '°';
    document.querySelector('#hillValue')!.textContent = hill.value + ' m';
    document.querySelector('#roadValue')!.textContent = road.value + ' px';
    document.querySelector('#heightValue')!.textContent = height.value + ' m';
    document.querySelector('#opacityValue')!.textContent = opacity.value + '%';
    pick();
  }
  samples.onchange = () => {
    gpu.setSceneSamples(samples.value === '4' ? 4 : 1);
    gpu.redraw();
  };
  ratio.onchange = () => {
    gpu.change(core, () => core.setView(camera()));
    pick();
  };
  canvas.onpointermove = e => {
    pointer = [e.offsetX * 512 / canvas.clientWidth, e.offsetY * 512 / canvas.clientHeight];
    pick();
  };
  canvas.onpointerleave = () => { pointer = undefined; pick(); };
  function update(id: string, unit: string) {
    document.querySelector('#' + id + 'Value')!.textContent = slider(id).value + unit;
  }
  shape.onchange = () => gpu.change(core, () => core.edit([{ type: 'layout', id: 'blocks',
    property: 'fill-extrusion-roof-shape', value: shape.value === 'mixed' ? ['get', 'profile'] : shape.value }]));
  for (const [name, type, key, unit] of controls) {
    update(name, unit);
    slider(name).oninput = () => {
      const value = slider(name).valueAsNumber / (unit === '%' ? 100 : 1);
      gpu.change(core, () => core.edit(['blocks', 'tower'].map(id => ({ type, id, property: 'fill-extrusion-' + key, value }))));
      update(name, unit);
    };
  }
  for (const [id, unit] of Object.entries({ shadow: '%', sun: '°', elevation: '°', direct: '%', ambient: '%', sunTint: '', skyTint: '' })) {
    if (unit) update(id, unit);
    slider(id).oninput = () => {
      gpu.change(core, () => core.setGlobalState(lightInputs()));
      if (unit) update(id, unit);
    };
  }
  function setLighting() {
    gpu.setGroundLighting(lighting.valueAsNumber / 100);
    document.querySelector('#lightingValue')!.textContent = lighting.value + '%';
  }
  lighting.oninput = () => { setLighting(); gpu.redraw(); };
  setLighting();
  bearing.oninput = pitch.oninput = hill.oninput = road.oninput = height.oninput = opacity.oninput = draw;
  draw();
} catch (error) {
  hit.textContent = String(error);
  throw error;
}
