import { Core, Hits, loadCore, type Frame, type View } from '../src/core.ts';
import { Executor } from '../../../packages/ml2drender/src/webgpu/executor.ts';
import { features as parcels, middle as polygon, open, replace, style, toLngLat, view, type Layers, type Point, type Shape } from '../src/scene.ts';

import { label, labelStyle, points } from '../src/labels.ts';
import { answer, hillAt } from './tiles.ts';
import { build as windBarbs } from '../../custom-layer/wind-barbs.ts';

const wasm = await loadCore('/ml2drender_wasm.wasm');
const gpu = async () => Executor.create(document.querySelector('canvas')!.cloneNode() as HTMLCanvasElement);

/** `line` alone draws open lines. */
const features = (count: number, layers: Layers = 'fill'): Shape[] => layers === 'line' || layers === 'dash' ? parcels(count).map(open) : parcels(count);
const middle = (x?: number, y?: number, layers: Layers = 'fill'): Shape => layers === 'line' || layers === 'dash' ? open(polygon(x, y)) : polygon(x, y);

/** Where the parcels and their overlaps are, and where the dragged corner was and goes. */
const PROBES = [[170, 170], [230, 230], [255, 255], [270, 280], [310, 260], [325, 295], [380, 340], [290, 330], [350, 230], [20, 20],
  [330, 300], [340, 310], [355, 235], [270, 310]] as const;

/** Around the label that moves, and others in the view. */
const LABEL_PROBES = [[250, 260], [262, 251], [250, 275], [262, 270], [100, 100], [130, 300], [300, 300], [400, 200], [20, 480], [350, 256]] as const;
type LabelKind = 'still' | 'pan' | 'drag' | 'zoom' | 'move' | 'rename' | 'color' | 'opacity';
type Kind = 'move' | 'vertex' | 'pan' | 'recolor' | 'palette' | 'ramp' | 'plain' | 'hover' | 'width' | 'widths' | 'apart' | 'look' | 'grab';
/** Pixels that differ by more than one step of a channel, and by more than eight. */
interface Difference { pixels: number; far: number; max: number; hits: boolean }

/** Compare what is on screen with a fresh CPU render of the same scene. */
async function compare(executor: Executor, parcels: Shape[], camera: View, layers?: Layers): Promise<Difference> {
  executor.redraw();
  const actual = await executor.pixels();
  const core = new Core(wasm, style(parcels, false, layers), camera);
  const result = difference(actual, executor, core.render());
  core.free();
  return result;
}

/** Compare pixels and hits with a render that this frees. */
function difference(actual: Uint8Array, executor: Executor, fresh: Frame, probes: readonly (readonly [number, number])[] = PROBES): Difference {
  let pixels = 0, far = 0, max = 0;
  for (let i = 0; i < actual.length; i += 4) {
    // The CPU gives colors without their alpha.
    const alpha = fresh.bytes[i + 3]!;
    const d = Math.max(...[0, 1, 2, 3].map(k => Math.abs(actual[i + k]! - fresh.bytes[i + k]! * (k < 3 ? alpha / 255 : 1))));
    if (d > (alpha < 255 ? 2 : 1)) pixels++;
    if (d > 8) far++;
    max = Math.max(max, d);
  }
  const hits = probes.every(([x, y]) => executor.hits(x, y).join() === fresh.hits.at(x, y).join());
  fresh.hits.free();
  return { pixels, far, max, hits };
}

/** Compare two GPU frames at the same camera. Ignore small rounding differences. */
function changedPixels(a: Uint8Array, b: Uint8Array) {
  let count = 0;
  for (let i = 0; i < a.length; i += 4) {
    for (let k = i; k < i + 4; k++) {
      if (Math.abs(a[k]! - b[k]!) > 8) {
        count++;
        break;
      }
    }
  }
  return count;
}

const all = (list: Shape[], ...changed: Shape[]) => list.map(f => changed.find(c => c.id === f.id) ?? f);
/** One parcel in the background, recognizably changed. */
const other = (list: Shape[]): Shape => {
  const f = list[0]!;
  const points = [[10, 10], [60, 10], [60, 60], [10, 60], [10, 10]].map(([x, y]) => toLngLat(x!, y!));
  return { ...f, geometry: { type: 'Polygon', coordinates: [points] } };
};

type Step = { name?: string; view?: Partial<View>; paint?: [string, unknown]; layout?: [string, unknown]; missing?: (z: number, x: number, y: number) => boolean };
const TILES = { tiles: ['https://local/KIND/{z}/{x}/{y}'], minzoom: 0, maxzoom: 14 };
const source = (kind: string, type: string, more = {}) => ({ ...TILES, tiles: [TILES.tiles[0]!.replace('KIND', kind)], type, ...more });
const corners = (...at: [number, number][]) => ({ type: 'image', url: 'https://local/picture', coordinates: at.map(p => toLngLat(...p)) });
/** The tiles in one quarter of the view at zoom 12, whatever their size. */
const NONE = () => false;
const ONE = (z: number, x: number, y: number) => z >= 12 && [x, y].every(v => (v >> z - 12) % 2 === 0);
const turns: Step[] = [{ view: { bearing: 25 } }, { view: { bearing: -100, zoom: 12.3 } }, { view: { bearing: 0, zoom: 12 } }];
const mixed: Step[] = [{ name: 'a parent', missing: ONE }, { name: 'a turned parent', view: { bearing: 25 } }, { name: 'far', view: { bearing: 0, zoom: 11.6 } }];
const by = (from: unknown, to: unknown, input: unknown = ['get', 'kind']) => ['interpolate', ['linear'], input, 0, from, 2, to];

const byId = (a: unknown, b: unknown, c: unknown) => ['match', ['%', ['id'], 3], 0, a, 1, b, c];
const ramp = (how: unknown[], ...stops: unknown[]) => [...how, ...stops];
/** Lines through several tiles, with sharp turns. */
const wires = () => Array.from({ length: 6 }, (_, i) => ({ type: 'Feature', id: i, properties: { kind: i % 3 }, geometry: { type: 'LineString',
  coordinates: [[-300, 40 + i * 70], [180 + i * 11, 20 + i * 83], [260 - i * 7, 330 - i * 21], [900, 60 + i * 65]].map(([x, y]) => toLngLat(x!, y!)) } }));

/** The layer that each case is about, its source, and what changes. */
const blends = (type: string): Step[] => ['multiply', 'plus-lighter', 'screen', 'overlay', 'hard-light', 'difference', 'exclusion', 'darken', 'lighten', 'soft-light',
  'color-dodge', 'color-burn', 'hue', 'saturation', 'color', 'luminosity'].map(blend => ({ paint: [`${type}-layer-blend`, blend] }));

const CASES = {
  raster: [{ type: 'raster' }, source('photo', 'raster', { tileSize: 256 }), [
    { view: { zoom: 12.4 } }, { view: { zoom: 11.6, pixelRatio: 2 } }, { view: { zoom: 12, pixelRatio: 1 } }, { paint: ['raster-opacity', 0.6] }, { paint: ['raster-hue-rotate', 70] },
    { paint: ['raster-saturation', -0.5] }, { paint: ['raster-saturation', 0.5] }, { paint: ['raster-contrast', 0.3] },
    { paint: ['raster-brightness-min', 0.2] }, { paint: ['raster-brightness-max', 0.75] },
    // At integer zoom texel centres can coincide with pixel centres for both filters.
    { view: { zoom: 12.3 } }, { paint: ['raster-resampling', 'nearest'] }, ...turns, ...mixed]],
  image: [{ type: 'raster' }, corners([80, 90], [400, 60], [430, 350], [110, 380]), [
    { view: { zoom: 11 } }, { view: { zoom: 9 } }, { view: { zoom: 12.5 } }, { paint: ['raster-opacity', 0.5] }, ...turns]],
  'image in perspective': [{ type: 'raster' }, corners([150, 90], [340, 100], [450, 400], [60, 350]), [{ view: { zoom: 11 } }, ...turns]],
  hillshade: [{ type: 'hillshade' }, source('hills', 'raster-dem', { tileSize: 256 }), [
    { view: { zoom: 12.4 } }, { view: { zoom: 12 } }, { paint: ['hillshade-exaggeration', 0.8] },
    ...['basic', 'combined', 'igor', 'multidirectional'].map(m => ({ paint: ['hillshade-method', m] }) as Step),
    { paint: ['hillshade-illumination-direction', [270, 315, 0, 45]] }, { paint: ['hillshade-highlight-color', ['#fff', '#fc8', '#8cf', '#f8f']] },
    { view: { bearing: 35 } }, { paint: ['hillshade-illumination-anchor', 'map'] },
    { paint: ['hillshade-illumination-altitude', [20, 45, 60, 80]] }, { paint: ['hillshade-illumination-anchor', 'viewport'] },
    { paint: ['hillshade-method', 'standard'] }, { paint: ['hillshade-accent-color', '#0ff'] }, ...turns, ...mixed]],
  'color relief': [{ type: 'color-relief', paint: { 'color-relief-color': ['interpolate', ['linear'], ['elevation'], 100, '#036', 300, '#6a4', 500, '#fc8', 700, '#fff'] } },
    source('hills', 'raster-dem', { tileSize: 256 }), [
      { view: { zoom: 12.4 } }, { view: { zoom: 12 } },
      // Distinct stops become a single hard edge at the DEM's 0.1 m precision.
      { paint: ['color-relief-color', ['interpolate', ['linear'], ['elevation'], 400, '#036', 400.04, '#fc8']] },
      { paint: ['color-relief-color', ['interpolate', ['linear'], ['elevation'],
        150, '#124', 210, '#387', 350, 'rgba(80,190,40,0.4)', 550, '#fc8', 650, '#fff']] },
      { paint: ['color-relief-opacity', 0.5] }, ...turns, ...mixed]],
  heatmap: [{ type: 'heatmap', paint: { 'heatmap-radius': 25 } }, { type: 'geojson', data: { type: 'FeatureCollection', features: points(900) } }, [
    { paint: ['heatmap-intensity', 0.5] }, { paint: ['heatmap-weight', by(0, 1.5)] }, { paint: ['heatmap-radius', by(8, 40)] },
    { paint: ['heatmap-opacity', 0.7] }, { paint: ['heatmap-color', ['interpolate', ['linear'], ['heatmap-density'], 0, '#ffd', 0.4, '#f80', 1, '#400']] },
    { view: { zoom: 12.4, pixelRatio: 2 } }, { view: { zoom: 12, pixelRatio: 1 } }, ...turns]],
  'heatmap geometry': [{ type: 'heatmap', layout: { 'heatmap-geometry-mode': 'line' },
    paint: { 'heatmap-radius': 25, 'heatmap-weight': 0.45 } }, { type: 'geojson', data: { type: 'FeatureCollection',
    features: [middle(), ...wires(), ...points(5)].map((feature, id) => ({ ...feature, id })) } }, [
    { name: 'one line', paint: ['heatmap-weight', ['case', ['==', ['id'], 1], 0.45, 0]] },
    { name: 'one outline', paint: ['heatmap-weight', ['case', ['==', ['id'], 0], 0.45, 0]] },
    { paint: ['heatmap-weight', 0.45] },
    { layout: ['heatmap-geometry-mode', 'polygon'] }, ...turns,
    { paint: ['heatmap-radius', byId(10, 20, 30)] }, { view: { pixelRatio: 2 } },
    { name: 'vertices', layout: ['heatmap-geometry-mode', 'point'] }, { layout: ['heatmap-geometry-mode', 'line'] }]],
  fill: [{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#00f', ['%', ['id'], 3]), 'fill-opacity': 0.5 } }, source('squares', 'vector'), [
    ...turns, { paint: ['fill-opacity', 1] }, { paint: ['fill-outline-color', '#000'] }, ...turns, ...mixed,
    { paint: ['fill-rounded-corner-distance', 40] }, { view: { bearing: 30, zoom: 12.4 } }]],
  line: [{ type: 'line', 'source-layer': 'squares', layout: { 'line-miter-limit': 100 }, paint: { 'line-color': by('#f00', '#00f', ['%', ['id'], 3]), 'line-width': 6, 'line-opacity': 0.5 } }, source('squares', 'vector'), [
    ...turns, { paint: ['line-offset', 5] }, { paint: ['line-translate', [6, 3]] }, ...turns, ...mixed, { view: { zoom: 12 } },
    { paint: ['line-dasharray', ['literal', [2, 1]]] }, ...turns]],
  'fill pattern': [{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-pattern': 'dot', 'fill-opacity': 0.8 } }, source('squares', 'vector'), [
    { view: { zoom: 12.4, pixelRatio: 2 } }, { view: { zoom: 12, pixelRatio: 1 } }, ...turns, { paint: ['fill-pattern', 'mark'] }, { paint: ['fill-color', '#00f'] }, ...turns,
    { paint: ['fill-outline-color', '#a00'] }, { paint: ['fill-pattern', byId('dot', 'mark', 'none')] }, { paint: ['fill-color', by('#f00', '#00f', ['%', ['id'], 3])] },
    { paint: ['fill-opacity', by(0.4, 1, ['%', ['id'], 3])] }, ...turns, { paint: ['fill-outline-color', undefined] }, { paint: ['fill-antialias', false] }, ...mixed]],
  'line pattern': [{ type: 'line', 'source-layer': 'squares', layout: { 'line-miter-limit': 100 }, paint: { 'line-pattern': 'dot', 'line-width': 12 } }, source('squares', 'vector'), [
    { view: { zoom: 12.4, pixelRatio: 2 } }, { view: { zoom: 12, pixelRatio: 1 } }, ...turns, { paint: ['line-opacity', 0.5] }, { paint: ['line-pattern', byId('dot', 'mark', 'none')] },
    { paint: ['line-width', by(5, 16, ['%', ['id'], 3])] }, { paint: ['line-offset', 5] }, { paint: ['line-gap-width', 6] }, ...turns, ...mixed]],
  'dashes by feature': [{ type: 'line', 'source-layer': 'squares', layout: { 'line-miter-limit': 100 }, paint: { 'line-dasharray': byId(['literal', [2, 1]], ['literal', [4, 1, 1, 1]], ['literal', [1, 0]]), 'line-width': 6 } },
    source('squares', 'vector'), [{ view: { zoom: 12.4 } }, { paint: ['line-width', by(3, 9, ['%', ['id'], 3])] }, { layout: ['line-cap', 'round'] }, ...turns, { paint: ['line-dasharray', byId(['literal', [0, 0]], ['literal', [4, 1, 1, 1]], ['literal', [1, 0]])] }, { paint: ['line-dasharray', ['literal', [1, 2]]] },
      { paint: ['line-dasharray', ['step', ['zoom'], ['literal', [3, 1]], 12, ['literal', [1, 1]]]] }, { view: { zoom: 11.6 } },
      // A per-feature cap only changes the dash texture when the array also depends on the feature.
      { layout: ['line-cap', byId('round', 'butt', 'square')] },
      { paint: ['line-dasharray', byId(['literal', [2, 2]], ['literal', [3, 2]], ['literal', [1, 2]])] }]],
  gradient: [{ type: 'line', layout: { 'line-miter-limit': 100 }, paint: { 'line-gradient': ramp(['interpolate', ['linear'], ['line-progress']], 0, '#f00', 0.5, '#0f0', 1, '#00f'), 'line-width': 8 } },
    { type: 'geojson', lineMetrics: true, data: { type: 'FeatureCollection', features: wires() } }, [
      { view: { zoom: 12.4 } }, { view: { zoom: 12 } }, { paint: ['line-opacity', by(0.3, 1)] }, ...turns, { paint: ['line-gradient', ['step', ['line-progress'], '#f00', 0.3, '#0a0', 0.7, 'rgba(0,0,255,0.5)']] },
      { view: { zoom: 13 } }, { view: { zoom: 12 } }, { paint: ['line-width', by(4, 12)] }, { paint: ['line-dasharray', ['literal', [2, 1]]] }, { paint: ['line-dasharray', byId(['literal', [2, 1]], ['literal', [1, 1]], ['literal', [4, 2]])] }, ...turns]],
  'background pattern': [{ type: 'background', paint: { 'background-pattern': 'dot' } }, null, [
    { view: { zoom: 12.4, pixelRatio: 2 } }, { view: { zoom: 12, pixelRatio: 1 } }, { paint: ['background-opacity', 0.5] }, ...turns, { paint: ['background-pattern', 'mark'] }, { view: { zoom: 1, center: [139, 75] } }, { view: { bearing: 30 } }]],
  'end of the world': [{ type: 'background', paint: { 'background-color': '#48c' } }, null, [
    { view: { zoom: 1, center: [139, 75] } }, { view: { bearing: 30 } }, { paint: ['background-opacity', 0.5] }, { view: { zoom: 0.5, bearing: -100, center: [139, 0] } }]],
  'fill as a whole': [{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#0c4', ['%', ['id'], 3]), 'fill-opacity': 0.8, 'fill-outline-color': '#024', 'fill-layer-opacity': 0.5 } }, source('squares', 'vector'), [
    ...turns, ...blends('fill'), { paint: ['fill-layer-opacity', 1] }, { paint: ['fill-layer-blend', undefined] }, { paint: ['fill-layer-opacity', ['interpolate', ['linear'], ['zoom'], 12, 0.2, 13, 0.7]] }, { view: { zoom: 12.4, pixelRatio: 2 } }]],
  'line as a whole': [{ type: 'line', 'source-layer': 'squares', layout: { 'line-miter-limit': 100 }, paint: { 'line-color': by('#f00', '#0c4', ['%', ['id'], 3]), 'line-width': 9, 'line-layer-opacity': 0.5 } }, source('squares', 'vector'), [
    ...turns, ...blends('line')]],
  'raster as a whole': [{ type: 'raster' }, source('photo', 'raster', { tileSize: 256 }), [...blends('raster'), ...turns]],
  // Without a background.
  'see through': [{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#0c4', ['%', ['id'], 3]), 'fill-opacity': 0.8, 'fill-layer-opacity': 0.7 } }, source('squares', 'vector'), blends('fill')],
} satisfies Record<string, [object, object | null, Step[]]>;

/** What the ground of a globe looks like at each zoom, and what changes. */
const spins: Step[] = [{ view: { center: [100, -50], bearing: 40 } }, { view: { center: [179, 80], zoom: 1.4 } }, { view: { center: [-30, 20], zoom: 3.6, bearing: 0 } },
  { view: { zoom: 5.5, center: [12.3, 48], bearing: -110 } }, { view: { zoom: 8.7 } }, { view: { zoom: 2.3, pixelRatio: 2 } }, { view: { zoom: 2, pixelRatio: 1, center: [139, 35], bearing: 0 } }];
/** Points all over the world. */
const WORLD = { type: 'geojson', data: { type: 'FeatureCollection', features: Array.from({ length: 400 }, (_, i) => (
  { type: 'Feature', id: i + 1, properties: { kind: i % 3, name: `No ${i + 1}` }, geometry: { type: 'Point', coordinates: [(i * 137.508) % 360 - 180, Math.asin(((i + 0.5) / 400 * 2 - 1) * 0.98) * 180 / Math.PI] } })) } };
/** Lines along parallels and across them. */
const WORLD_LINES = { type: 'geojson', data: { type: 'FeatureCollection', features: Array.from({ length: 14 }, (_, i) => (
  { type: 'Feature', id: i + 1, properties: { kind: i % 3, name: `Line number ${i + 1}` }, geometry: { type: 'LineString', coordinates: i < 7 ? [[-179, i * 25 - 75], [0, i * 25 - 70], [179, i * 25 - 75]] : [[i * 50 - 520, -80], [i * 50 - 500, 0], [i * 50 - 520, 80]] } })) } };
const TEXT = { 'text-field': ['get', 'name'], 'text-font': ['Test Font'], 'text-size': 15 };
const INK = { 'text-color': by('#a00', '#00a'), 'text-halo-color': '#fff', 'text-halo-width': 1.5 };
const TURNED: Step[] = [[180, 20], [200, -30], [-200, 50], [540, 0]].map(([x, y]) => ({ view: { zoom: 11.4, center: [x!, y!] } }));
const WORLDS: Step[] = [{ view: { zoom: 0.4, center: [10, 0], bearing: 90 } }, { view: { zoom: 0.6, center: [200, 20], bearing: -90 } }, { view: { zoom: 0.8, bearing: 60 } }];
const GLOBES = {
  background: [[], {}, [{ view: { zoom: 0.5, center: [139, 60] } }, { paint: ['background-opacity', 0.5] }, { paint: ['background-pattern', 'dot'] }, ...spins]],
  atmosphere: [[], {}, [{ view: { zoom: 0.5, center: [139, 60] } }, { view: { zoom: 1 } }, { paint: ['background-opacity', 0.5] }, { paint: ['background-color', '#024'] }, { paint: ['background-opacity', undefined] }, ...spins]],
  /** Around the end of the world that is behind the globe. */
  end: [[{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#00f', ['%', ['id'], 3]) } }], source('squares', 'vector'), [
    { view: { zoom: 0.5, center: [139, 60] } }, { view: { zoom: 0.5, center: [139, 85] } }, { view: { center: [-100, -70], bearing: 40 } }, { view: { zoom: 0.8, center: [100, 0], bearing: 0 } }]],
  endRaster: [[{ type: 'raster' }], source('photo', 'raster', { tileSize: 512 }), [
    { view: { zoom: 0.5, center: [139, 60] } }, { view: { zoom: 0.5, center: [139, 85] } }, { view: { center: [-100, -70], bearing: 40 } }, { view: { zoom: 0.8, center: [100, 0], bearing: 0 } }]],
  endCircle: [[{ type: 'circle', paint: { 'circle-radius': 6, 'circle-color': by('#f00', '#00f'), 'circle-opacity': 0.7 } }], WORLD, [
    { view: { zoom: 0.5, center: [139, 60] } }, { view: { zoom: 0.5, center: [139, 85] } }, { view: { center: [-100, -70], bearing: 40 } }, { view: { zoom: 0.8, center: [100, 0], bearing: 0 } }]],
  fill: [[{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#00f', ['%', ['id'], 3]), 'fill-opacity': 0.5 } }], source('squares', 'vector'), [
    ...spins, { paint: ['fill-outline-color', '#000'] }, { paint: ['fill-translate', [30, 10]] }, { paint: ['fill-pattern', 'dot'] }, { view: { zoom: 3.4, bearing: 20 } }]],
  line: [[{ type: 'line', 'source-layer': 'squares', layout: { 'line-miter-limit': 100 }, paint: { 'line-color': by('#f00', '#00f', ['%', ['id'], 3]), 'line-width': 5 } }], source('squares', 'vector'), [
    ...spins, { paint: ['line-offset', 5] }, { paint: ['line-translate', [30, 10]] }, { paint: ['line-offset', 0] }, { paint: ['line-dasharray', ['literal', [2, 1]]] }, { view: { zoom: 3.4, bearing: 20 } }, { paint: ['line-offset', 5] }, { paint: ['line-dasharray', undefined] }, { paint: ['line-pattern', 'dot'] }]],
  raster: [[{ type: 'raster' }], source('photo', 'raster', { tileSize: 256 }), [...spins, { paint: ['raster-opacity', 0.6] }, { view: { zoom: 3.4, bearing: 20 } }]],
  image: [[{ type: 'raster' }], { type: 'image', url: 'https://local/picture', coordinates: [[-40, 60], [50, 65], [70, -20], [-20, -40]] }, [
    { paint: ['raster-resampling', 'nearest'] }, { paint: ['raster-opacity', 0.6] }, { paint: ['raster-resampling', undefined] }, ...spins]],
  /** With a light that casts shadows. */
  town: [[{ type: 'fill-extrusion', paint: { 'fill-extrusion-height': ['get', 'height'], 'fill-extrusion-color': by('#c44', '#48c'), 'fill-extrusion-ambient-occlusion-ground-intensity': 0.7, 'fill-extrusion-ambient-occlusion-ground-radius': 8 } }],
    { type: 'geojson', data: { type: 'FeatureCollection', features: Array.from({ length: 36 }, (_, i) => {
      const [x, y, d] = [10 + (i % 6 - 3) * 0.0012, 20 + (Math.floor(i / 6) - 3) * 0.0012, 0.0006];
      return { type: 'Feature', id: i + 1, properties: { kind: i % 3, height: 10 + i % 7 * 8 }, geometry: { type: 'Polygon', coordinates: [[[x, y], [x + d, y], [x + d, y + d], [x, y + d], [x, y]]] } };
    }) } }, [
      { view: { zoom: 16 } }, { view: { zoom: 16.6, bearing: 70 } }, { paint: ['fill-extrusion-opacity', 0.6] }, { view: { center: [10.001, 20.001], pixelRatio: 2 } }]],
  worldImage: [[{ type: 'raster' }], { type: 'image', url: 'https://local/picture', coordinates: [[-180, 85], [180, 85], [180, -85], [-180, -85]] }, spins],
  hillshade: [[{ type: 'hillshade' }], source('hills', 'raster-dem', { tileSize: 256 }), spins],
  /** Where a globe turns into a flat map, at longitudes of more than half a turn. */
  turnedFill: [[{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#00f', ['%', ['id'], 3]) } }], source('squares', 'vector'), TURNED],
  turnedRaster: [[{ type: 'raster' }], source('photo', 'raster', { tileSize: 256 }), TURNED],
  turnedHills: [[{ type: 'hillshade' }], source('hills', 'raster-dem', { tileSize: 256 }), TURNED],
  /** Several worlds one behind the other, if the map is tilted. */
  worlds: [[{ type: 'fill', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#00f', ['%', ['id'], 3]), 'fill-opacity': 0.5 } }], source('squares', 'vector'), WORLDS],
  worldsRaster: [[{ type: 'raster', paint: { 'raster-opacity': 0.5 } }], source('photo', 'raster', { tileSize: 256, maxzoom: 0 }), WORLDS],
  worldsHeatmap: [[{ type: 'heatmap', paint: { 'heatmap-radius': 25 } }], WORLD, WORLDS],
  relief: [[{ type: 'color-relief', paint: { 'color-relief-color': ['interpolate', ['linear'], ['elevation'], 100, '#036', 300, '#6a4', 500, '#fc8', 700, '#fff'] } }], source('hills', 'raster-dem', { tileSize: 256 }), spins],
  circle: [[{ type: 'circle', paint: { 'circle-radius': by(8, 14), 'circle-color': by('#f00', '#00f'), 'circle-opacity': 0.7 } }], WORLD, [
    ...spins, { paint: ['circle-stroke-width', 3] }, { paint: ['circle-pitch-scale', 'viewport'] }, { paint: ['circle-pitch-alignment', 'map'] }, { paint: ['circle-radius', 30] },
    { paint: ['circle-pitch-scale', undefined] }, { paint: ['circle-translate', [30, 10]] }, { view: { zoom: 3.4, bearing: 20 } }]],
  sortedCircle: [[{ type: 'circle', layout: { 'circle-sort-key': ['get', 'kind'] }, paint: { 'circle-radius': 14, 'circle-color': by('#f00', '#00f') } }], WORLD, spins],
  heatmap: [[{ type: 'heatmap', paint: { 'heatmap-radius': 25 } }], WORLD, [
    ...spins, { paint: ['heatmap-intensity', 0.4] }, { paint: ['heatmap-color', ['interpolate', ['linear'], ['heatmap-density'], 0, 'rgba(0,80,200,0.4)', 1, '#f00']] }, { view: { zoom: 3.4, bearing: 20 } }]],
  heatmapLines: [[{ type: 'heatmap', layout: { 'heatmap-geometry-mode': 'line' }, paint: { 'heatmap-radius': 25, 'heatmap-weight': 0.6 } }], WORLD_LINES, [
    ...spins, { paint: ['heatmap-intensity', 0.4] }, { view: { zoom: 3.4, bearing: 20 } }]],
  heatmapAreas: [[{ type: 'heatmap', 'source-layer': 'squares', layout: { 'heatmap-geometry-mode': 'polygon' }, paint: { 'heatmap-radius': 15, 'heatmap-weight': 0.6 } }], source('squares', 'vector'), [
    ...spins, { layout: ['heatmap-geometry-mode', 'line'] }, { view: { zoom: 3.4, bearing: 20 } }]],
  label: [[{ type: 'symbol', layout: { ...TEXT, 'icon-image': 'dot', 'text-anchor': 'top', 'text-offset': [0, 0.6] }, paint: INK }], WORLD, [
    ...spins, { paint: ['text-color', '#070'] }, { layout: ['text-rotation-alignment', 'map'] }, { layout: ['icon-image', 'mark'] }, { layout: ['symbol-sort-key', ['get', 'kind']] },
    { layout: ['icon-allow-overlap', true] }, { layout: ['text-allow-overlap', true] }, { layout: ['text-variable-anchor', ['top', 'left']] }, { paint: ['text-translate', [20, 10]] }, { view: { zoom: 3.4, bearing: 20 } }]],
  groundLabel: [[{ type: 'symbol', layout: { ...TEXT, 'icon-image': 'dot', 'text-anchor': 'top', 'text-offset': [0, 0.6], 'text-pitch-alignment': 'map', 'icon-pitch-alignment': 'map' }, paint: INK }], WORLD, [
    ...spins, { paint: ['text-color', '#070'] }, { layout: ['text-rotation-alignment', 'map'] }, { layout: ['icon-image', 'mark'] }, { layout: ['symbol-sort-key', ['get', 'kind']] },
    { layout: ['icon-allow-overlap', true] }, { layout: ['text-allow-overlap', true] }, { layout: ['text-variable-anchor', ['top', 'left']] }, { paint: ['text-translate', [20, 10]] }, { view: { zoom: 3.4, bearing: 20 } }]],
  lineLabel: [[{ type: 'symbol', layout: { ...TEXT, 'symbol-placement': 'line', 'symbol-spacing': 150 }, paint: INK }], WORLD_LINES, [
    ...spins, { layout: ['text-pitch-alignment', 'viewport'] }, { layout: ['icon-image', 'mark'] }, { layout: ['text-size', 22] }, { layout: ['text-pitch-alignment', undefined] }, { view: { zoom: 3.4, bearing: 20 } }]],
} satisfies Record<string, [object[], object, Step[]]>;

/**
 * Pixels of one picture whose color is nowhere around the same place in the other, by more than 24 steps of a channel.
 * With `both`, only where there is something in both.
 */
function lost(a: Uint8Array, b: Uint8Array, width: number, reach = 1, both = false): number {
  let count = 0;
  const height = a.length / 4 / width;
  for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
    let found = both && !(a[(y * width + x) * 4 + 3]! && b[(y * width + x) * 4 + 3]!);
    for (let v = Math.max(y - reach, 0); v <= Math.min(y + reach, height - 1) && !found; v++) {
      for (let u = Math.max(x - reach, 0); u <= Math.min(x + reach, width - 1) && !found; u++) {
        found = [0, 1, 2, 3].every(k => Math.abs(a[(y * width + x) * 4 + k]! - b[(v * width + u) * 4 + k]!) <= 24);
      }
    }
    if (!found) count++;
  }
  return count;
}
const premultiplied = (bytes: Uint8Array) => bytes.map((v, i) => i % 4 === 3 ? v : Math.round(v * bytes[i | 3]! / 255));
/** Places on a grid whose hits differ from the CPU's. */
function misses(executor: Executor, fresh: Frame): number {
  let count = 0;
  for (let y = 4; y < 512; y += 8) for (let x = 4; x < 512; x += 8) if (executor.hits(x, y).join() !== fresh.hits.at(x, y).join()) count++;
  return count;
}
/** A picture to look at. */
function url(bytes: Uint8Array, width: number) {
  const canvas = document.createElement('canvas');
  Object.assign(canvas, { width, height: bytes.length / 4 / width });
  canvas.getContext('2d')!.putImageData(new ImageData(new Uint8ClampedArray(bytes), width), 0, 0);
  return canvas.toDataURL();
}

/** Frames after a change at a time in milliseconds. */
const after = (start: number, change: Step & { late?: boolean }) => [{ at: start, ...change }, ...[70, 150, 230, 400].map(ms => ({ at: start + ms, ...(change.late && { late: ms < 200 }) }))];
const squares = { data: source('squares', 'vector') };
const dots = { data: { type: 'geojson', data: { type: 'FeatureCollection', features: points(400) } } };
const ANIMATIONS = {
  labels: [[{ id: 'labels', type: 'symbol', source: 'data', layout: { 'text-field': ['get', 'name'], 'text-font': ['Test Font'], 'text-size': 14, 'icon-image': 'dot', 'text-anchor': 'top', 'text-offset': [0, 0.6] },
    paint: { 'text-color': '#024', 'text-halo-color': '#fff', 'text-halo-width': 1.5 } }], dots, [
    ...after(1000, { view: { zoom: 12.6 } }), ...after(2000, { view: { zoom: 11.7 } }), ...after(3000, { view: { center: [139.02, 35.01] } }), ...after(4000, { paint: ['text-color', '#f00'] })]],
  raster: [[{ id: 'layer', type: 'raster', source: 'data' }], { data: source('photo', 'raster', { tileSize: 256 }) }, [
    ...after(1000, { view: { zoom: 13 } }), ...after(2000, { view: { zoom: 12 } }), ...after(3000, { view: { zoom: 13.2 }, late: true })]],
  fill: [[{ id: 'layer', type: 'fill', source: 'data', 'source-layer': 'squares', paint: { 'fill-color': by('#f00', '#00f', ['%', ['id'], 3]) } }], squares, [
    ...after(1000, { paint: ['fill-color', '#0a0'] }), ...after(2000, { paint: ['fill-opacity', by(0.2, 1, ['%', ['id'], 3])] }), ...after(3000, { paint: ['fill-outline-color', '#000'] }),
    ...after(4000, { paint: ['fill-translate', [20, 10]] }), ...after(5000, { paint: ['fill-layer-opacity', 0.3] }), ...after(6000, { paint: ['fill-outline-color', undefined] }), ...after(7000, { view: { zoom: 13 }, late: true })]],
  line: [[{ id: 'layer', type: 'line', source: 'data', 'source-layer': 'squares', layout: { 'line-miter-limit': 100 }, paint: { 'line-width': 4 } }], squares, [
    ...after(1000, { paint: ['line-width', 12] }), ...after(2000, { paint: ['line-color', by('#f00', '#00f', ['%', ['id'], 3])] }), ...after(3000, { paint: ['line-dasharray', ['literal', [2, 1]]] }),
    ...after(4000, { paint: ['line-width', by(4, 9, ['%', ['id'], 3])] })]],
  circle: [[{ id: 'layer', type: 'circle', source: 'data', paint: { 'circle-radius': 8 } }], dots, [
    ...after(1000, { paint: ['circle-radius', by(4, 12)] }), ...after(2000, { paint: ['circle-stroke-width', 4] }), ...after(3000, { paint: ['circle-color', '#f00'] }), ...after(4000, { paint: ['circle-stroke-width', undefined] })]],
  heatmap: [[{ id: 'layer', type: 'heatmap', source: 'data', paint: { 'heatmap-radius': 30 } }], dots, [
    ...after(1000, { paint: ['heatmap-radius', by(10, 40)] }), ...after(2000, { paint: ['heatmap-intensity', 0.5] })]],
  background: [[{ id: 'layer', type: 'background', paint: { 'background-color': '#f00' } }], {}, after(1000, { paint: ['background-color', '#00f'] })],
} satisfies Record<string, [object[], object, (Step & { at: number; late?: boolean })[]]>;

const geographic = { type: 'GeographicCRS', datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } };

const tests = {
  async globeGrid(kind: 'building' | 'circle' | 'bridge') {
    const building = kind === 'building';
    const camera = { ...view(), center: [0, 0] as Point, zoom: 11, width: 256, height: 256, pitch: 45 };
    const core = new Core(wasm, { version: 8, projection: { type: 'globe' },
      terrain: { source: 'hills', exaggeration: 1 },
      sources: { hills: source('hills', 'raster-dem', { tileSize: 256, encoding: 'mapbox' }),
        dot: { type: 'geojson', ...(kind === 'bridge' && { heightMode: 'ground' }),
          data: { type: 'Feature', id: 7, properties: {},
          geometry: kind === 'bridge' ? { type: 'LineString', coordinates: [[-0.02, 0.012, 400], [0.02, 0.012, 400]] }
          : building ? { type: 'Polygon', coordinates: [[[-0.003, 0.009], [0.003, 0.009],
            [0.003, 0.015], [-0.003, 0.015], [-0.003, 0.009]]] } : { type: 'Point', coordinates: [0, 0.012] } } } },
      layers: [kind === 'bridge' ? { id: 'bridge', type: 'line', source: 'dot',
        paint: { 'line-color': 'red', 'line-width': 8 } }
      : building ? { id: 'tower', type: 'fill-extrusion', source: 'dot',
        paint: { 'fill-extrusion-color': 'red', 'fill-extrusion-height': 500 } }
      : { id: 'dot', type: 'circle', source: 'dot', paint: {
        'circle-pitch-alignment': 'map', 'circle-radius': 8, 'circle-color': 'red' } }],
    }, camera);
    const e = await gpu();
    const states = [];
    for (const zoom of [11, 11.4]) {
      core.setView({ ...camera, zoom });
      for (const hill of [false, true, false]) {
        core.setTerrain(hill ? { bounds: [-0.2, -0.024, 0.2, 0.024], columns: 2, rows: 5,
          elevations: new Float32Array([0, 0, 1200, 1200, 0, 0, 0, 0, 0, 0]) } : undefined);
        // Level sea floor when the host grid is removed.
        core.provide(() => ({ width: 8, height: 8, rgba: Uint8Array.from({ length: 256 },
          (_, i) => [1, 134, 160, 255][i % 4]!) }));
        const cpu = hill ? core.renderAt(1000) : core.render();
        e.prepare(core.gpuFrame());
        e.present();
        const middle = (pixels: Uint8Array) => {
          const rows = [];
          for (let y = 0; y < 256; y++) {
            const i = (y * 256 + 128) * 4;
            if (pixels[i]! > (building ? 60 : 220) && pixels[i + 1]! < 30 && pixels[i + 3]! > 200) rows.push(y);
          }
          return rows[Math.floor(rows.length / 2)] ?? -1;
        };
        const y = middle(cpu.bytes);
        states.push({ zoom, hill, y, gpu: middle(await e.pixels()), skipped: e.skipped,
          left: cpu.hits.at(128, y), right: e.hits(128, y) });
        cpu.hits.free();
      }
    }
    core.free();
    e.destroy();
    return states;
  },

  async uprightTerrain(kind: 'label' | 'icon' | 'circle') {
    const out = [];
    const e = await gpu();
    const crs = { type: 'ProjectedCRS', base_crs: geographic,
      conversion: { method: { name: 'Equal Earth' }, parameters: [] } };
    const layer = kind === 'circle'
      ? { type: 'circle', paint: { 'circle-color': 'red', 'circle-radius': 10, 'circle-pitch-scale': 'viewport' } }
      : kind === 'icon'
        ? { type: 'symbol', layout: { 'icon-image': 'mark', 'icon-size': 2 }, paint: { 'icon-color': 'red' } }
        : { type: 'symbol', layout: { 'text-field': 'A', 'text-size': 32,
          'text-font': ['Shapes'], 'text-pitch-alignment': 'viewport' }, paint: { 'text-color': 'red' } };
    for (const projection of ['mercator', 'globe', 'geographic', 'equalEarth']) {
      const camera: View = { ...view(), center: [0, 0], zoom: 11.4, width: 256, height: 256, pitch: 50, bearing: 0 };
      const core = new Core(wasm, { version: 8, projection: { type: projection === 'globe' ? 'globe' : 'mercator' },
        glyphs: '/{fontstack}/{range}',
        sources: { s: { type: 'geojson', data: { type: 'Feature', id: 7, properties: {},
          geometry: { type: 'Point', coordinates: [0, 0.012] } } } },
        layers: [{ id: kind, source: 's', ...layer }],
      }, camera);
      if (projection === 'geographic') core.setProjectedView(geographic, [-0.03, -0.03, 0.03, 0.03], camera);
      if (projection === 'equalEarth') core.setProjectedView(crs, [-3600, -3600, 3600, 3600], camera);
      for (const high of [false, true, false]) {
        const z = high ? 900 : 0;
        core.setTerrain({ bounds: [-0.2, -0.024, 0.2, 0.024], columns: 2, rows: 5,
          elevations: new Float32Array([0, 0, z, z, 0, 0, 0, 0, 0, 0]) });
        core.supply();
        const cpu = high ? core.renderAt(1000) : core.render();
        e.prepare(core.gpuFrame());
        e.present();
        const extent = (pixels: Uint8Array) => {
          let top = 256, bottom = -1;
          for (let i = 0; i < pixels.length; i += 4) if (pixels[i]! > 220 && pixels[i + 1]! < 90 && pixels[i + 3]! > 128) {
            const y = Math.floor(i / 1024);
            top = Math.min(top, y);
            bottom = Math.max(bottom, y);
          }
          return { y: Math.round((top + bottom) / 2), height: bottom - top + 1 };
        };
        const left = extent(cpu.bytes);
        const right = extent(await e.pixels());
        out.push({ projection, high, left, right, skipped: e.skipped,
          cpu: cpu.hits.at(128, left.y), gpu: e.hits(128, left.y) });
        cpu.hits.free();
      }
      core.free();
    }
    e.destroy();
    return out;
  },

  async projectedWithoutTerrain() {
    const camera: View = { ...view(), center: [0, 0], pitch: 45 };
    const crs = { type: 'ProjectedCRS', base_crs: geographic,
      conversion: { method: { name: 'Equal Earth' }, parameters: [] } };
    const out = [];
    for (const kind of ['tower', 'bridge', 'loaded bridge']) {
      const tower = kind === 'tower';
      const geometry = tower
        ? { type: 'Polygon', coordinates: [[[-0.005, -0.005], [0.005, -0.005], [0.005, 0.005],
          [-0.005, 0.005], [-0.005, -0.005]]] }
        : { type: 'LineString', coordinates: [[-0.02, 0, 1000], [0.02, 0, 1000]] };
      const feature = { type: 'Feature', id: 42, properties: {}, geometry };
      const core = new Core(wasm, { version: 8,
        sources: { s: { type: 'geojson', ...(tower ? {} : { heightMode: 'absolute' }),
          data: kind === 'loaded bridge' ? '/bridge.json' : feature } },
        layers: [{ id: 'raised', source: 's', type: tower ? 'fill-extrusion' : 'line',
          paint: tower ? { 'fill-extrusion-color': 'red', 'fill-extrusion-height': 1000 }
            : { 'line-color': 'red', 'line-width': 10 } }],
      }, camera);
      core.setProjectedView(crs, [-5000, -5000, 5000, 5000], camera);
      core.provide(() => ({ bytes: new TextEncoder().encode(JSON.stringify(feature)) }));
      const gpuFrame = core.gpuFrame();
      const at = (frame: Frame) => {
        const hits = frame.hits.at(256.5, 218.5);
        frame.hits.free();
        return hits;
      };
      const gpuHits = at(gpuFrame);
      for (const timed of [false, true]) {
        const cpu = timed ? core.renderAt(1000) : core.render();
        out.push({ kind, timed, gpuHits, hits: at(cpu), alpha: cpu.bytes[(218 * 512 + 256) * 4 + 3] });
      }
      core.free();
    }
    return out;
  },

  async projectedHeights() {
    const crs = { type: 'ProjectedCRS', base_crs: geographic,
      conversion: { method: { name: 'Equal Earth' }, parameters: [] } };
    const line = (id: number, heightMode: string, side: number) => ({
      type: 'geojson', heightMode, data: { type: 'Feature', id, properties: {}, geometry: {
        type: 'LineString', coordinates: [[0.01 * side, 0, 1000], [0.04 * side, 0, 1000]],
      } },
    });
    const camera: View = { ...view(), center: [0, 0], pitch: 45 };
    const states = [];
    for (const lift of [1, 3]) {
      const core = new Core(wasm, { version: 8,
        terrain: { source: 'hills', exaggeration: lift },
        sources: { hills: source('hills', 'raster-dem', { tileSize: 256, encoding: 'mapbox' }),
          absolute: line(1, 'absolute', -1), relative: line(2, 'ground', 1) },
        layers: ['absolute', 'relative'].map(id => ({ id, type: 'line', source: id,
          paint: { 'line-color': 'red', 'line-width': 10 } })),
      }, camera);
      core.setProjectedView(crs, [-5000, -5000, 5000, 5000], camera);
      const e = await gpu();
      // A flat Mapbox DEM at 500 meters. At 3x the absolute line is underground.
      core.provide(() => ({ width: 8, height: 8, rgba: Uint8Array.from({ length: 256 },
        (_, i) => [1, 154, 40, 255][i % 4]!) }));
      const cpu = core.renderPerspective();
      e.prepare(core.gpuFrame());
      e.present();
      const data = await e.pixels();
      const at = (x: number, y: number) => {
        const i = (512 * y + x) * 4;
        const red = (p: Uint8Array) => p[i] === 255 && p[i + 1] === 0;
        return [
          { red: red(data), hits: e.hits(x + 0.5, y + 0.5) },
          { red: red(cpu.bytes), hits: cpu.hits.at(x + 0.5, y + 0.5) },
        ];
      };
      states.push({ lift, absolute: at(140, 237), relative: at(372, 218),
        underground: at(140, 274), skipped: e.skipped });
      cpu.hits.free();
      core.free();
      e.destroy();
    }
    return states;
  },

  async projectedPictures() {
    const stats = [];
    for (const name of ['raster', 'image in perspective', 'hillshade', 'color relief'] as const) {
      const [layer, data] = CASES[name];
      const core = new Core(wasm, {
        version: 8, projection: { type: 'globe' },
        sources: { picture: data, parcel: { type: 'geojson', data: middle() } },
        layers: [
          { id: 'paper', type: 'background', paint: { 'background-color': '#202020' } },
          { ...layer, id: 'picture', source: 'picture' },
          { id: 'parcel', type: 'fill', source: 'parcel', paint: { 'fill-color': '#00ff00' } },
        ],
      }, view());
      const e = await gpu();
      for (const stage of ['mercator', 'transition', 'geographic', 'pitched', 'return']) {
        if (stage === 'geographic' || stage === 'pitched') {
          core.setProjectedView(geographic, [...toLngLat(0, 512), ...toLngLat(512, 0)], { ...view(), bearing: 25, pitch: stage === 'pitched' ? 55 : 0 });
        } else core.setView({ ...view(), zoom: stage === 'transition' ? 11.6 : 12 });
        core.provide(answer(NONE));
        const cpu = core.render();
        e.prepare(core.gpuFrame());
        e.present();
        const actual = await e.pixels();
        // Count visible texture pixels away from the green parcel and plain background.
        let shown = 0;
        for (let i = 0; i < actual.length; i += 4) {
          if (actual[i] !== 32 && actual[i] !== 0) shown++;
        }
        stats.push({ name, stage, shown, ...difference(actual, e, cpu), skipped: e.skipped });
      }
      core.free();
      e.destroy();
    }
    return stats;
  },

  async projectedLayers() {
    const camera: View = { center: [0, 60], zoom: 1, width: 384, height: 192 };
    const feature = (id: number, type: string, coordinates: unknown) =>
      ({ type: 'geojson', data: { type: 'Feature', id, properties: {}, geometry: { type, coordinates } } });
    const doc = {
      version: 8, projection: { type: 'globe' }, glyphs: '/{fontstack}/{range}',
      sources: {
        area: feature(1, 'Polygon', [[[-51, 43], [-8, 43], [-8, 75], [-51, 75], [-51, 43]]]),
        path: feature(2, 'LineString', [[-58, 54], [40, 54], [40, 76]]),
        spot: feature(3, 'Point', [0, 60]), title: feature(4, 'Point', [24, 69]),
        picture: { type: 'raster', tiles: ['/photo/{z}/{x}/{y}'], maxzoom: 0 },
      },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#102030' } },
        { id: 'area', type: 'fill', source: 'area', paint: { 'fill-color': 'blue' } },
        { id: 'image', type: 'raster', source: 'picture', paint: { 'raster-opacity': 0.25 } },
        { id: 'road', type: 'line', source: 'path', paint: { 'line-color': 'lime', 'line-width': 5 } },
        { id: 'spot', type: 'circle', source: 'spot', paint: { 'circle-color': 'red', 'circle-radius': 10, 'circle-pitch-scale': 'viewport' } },
        { id: 'title', type: 'symbol', source: 'title', layout: { 'text-field': 'North', 'text-font': ['Shapes'],
          'text-size': 13, 'icon-image': 'dot', 'icon-pitch-alignment': 'map', 'text-offset': [0, 1] },
          paint: { 'text-color': 'white' } },
      ],
    };
    const core = new Core(wasm, doc, camera);
    const e = await gpu();
    const stats = [];
    for (const stage of ['globe', 'geographic', 'pitched', 'rotatedPitch', 'rotated', 'level', 'return']) {
      const rotated = stage === 'rotated' || stage === 'rotatedPitch';
      const view = { ...camera, bearing: rotated ? 24 : 0, pixelRatio: rotated ? 2 : 1,
        pitch: stage === 'pitched' ? 60 : stage === 'rotatedPitch' ? 35 : 0 };
      if (stage !== 'globe' && stage !== 'return') core.setProjectedView(geographic, [-60, 30, 60, 90], view);
      else core.setView(view);
      core.supply().provide(() => ({ width: 8, height: 8, rgba: new Uint8Array(256).fill(255) }));
      const cpu = core.render();
      e.prepare(core.gpuFrame());
      e.present();
      const data = await e.pixels();
      let changed = 0, far = 0, circle = 0, fill = 0, road = 0, text = 0;
      for (let i = 0; i < data.length; i += 4) {
        const [r, g, b] = [data[i]!, data[i + 1]!, data[i + 2]!];
        if (r > 230 && g < 10) circle++;
        if (b > 230 && r < 100) fill++;
        if (g > 230 && r < 20) road++;
        if (r > 200 && g > 200 && b > 200) text++;
        const alpha = cpu.bytes[i + 3]! / 255;
        const error = Math.max(...[0, 1, 2, 3].map(k => Math.abs(data[i + k]! - cpu.bytes[i + k]! * (k === 3 ? 1 : alpha))));
        if (error > 6) changed++;
        if (error > 32) far++;
      }
      const probes = [[192, 96], [192, 104], [192, 109], [112, 96], [192, 115]];
      const hits = probes.map(([x, y]) => [cpu.hits.at(x!, y!), e.hits(x!, y!)]);
      stats.push({ stage, changed, far, circle, fill, road, text, hits, skipped: e.skipped, length: data.length });
      cpu.hits.free();
    }
    core.free();
    e.destroy();
    return stats;
  },

  /** Check reuse against a new renderer, including a write only received in a skipped frame. */
  async heatCache() {
    const line = (id: number, x: number) => ({ type: 'Feature', id, properties: {},
      geometry: { type: 'LineString', coordinates: [toLngLat(x, 130), toLngLat(x, 370)] } });
    const data = { type: 'FeatureCollection', features: [middle(), line(3, 545), line(4, 100)] };
    const doc = { version: 8, sources: { s: { type: 'geojson', data } },
      layers: ['polygon', 'point'].map(mode => ({
        id: mode, type: 'heatmap', source: 's', layout: { 'heatmap-geometry-mode': mode },
        paint: { 'heatmap-radius': 18, 'heatmap-opacity': 0.7 } as Record<string, unknown>,
      })) };
    let camera = view();
    const core = new Core(wasm, doc, camera);
    const executor = await gpu(), reference = await gpu();
    const states: { name: string; passes: number; uploaded: number; max: number }[] = [];
    const edit = (id: string, property: string, value: unknown) => {
      doc.layers.find(l => l.id === id)!.paint[property] = value;
      core.edit([{ type: 'paint', id, property, value }]);
    };
    const capture = async (name: string) => {
      const before = executor.densityPasses;
      executor.prepare(core.gpuFrame());
      executor.present();
      executor.redraw();
      const actual = await executor.pixels();
      reference.reset();
      const fresh = new Core(wasm, doc, camera);
      reference.prepare(fresh.gpuFrame());
      reference.present();
      const expected = await reference.pixels();
      let max = 0;
      for (let i = 0; i < actual.length; i++) max = Math.max(max, Math.abs(actual[i]! - expected[i]!));
      states.push({ name, passes: executor.densityPasses - before, uploaded: executor.uploaded, max });
      fresh.free();
    };
    await capture('first');
    edit('polygon', 'heatmap-opacity', 0.5);
    edit('point', 'heatmap-color', ['interpolate', ['linear'], ['heatmap-density'], 0, 'transparent', 1, '#f00']);
    await capture('color');
    edit('polygon', 'heatmap-radius', 20);
    executor.prepare(core.gpuFrame());
    await capture('skipped span write');
    edit('point', 'heatmap-weight', 0.4);
    executor.prepare(core.gpuFrame());
    await capture('skipped point write');
    edit('point', 'heatmap-intensity', 2);
    await capture('uniform');
    for (const dx of [2, 30, -20, 48, 49]) {
      core.setView(camera = view(dx));
      await capture('pan ' + dx);
    }
    data.features[0] = middle(368, 345);
    core.edit([{ type: 'update-geojson', id: 's', upsert: [data.features[0]], remove: [] }]);
    await capture('geometry');
    core.setView(camera = { ...camera, width: 513 });
    await capture('resize');
    await capture('still');
    executor.destroy();
    reference.destroy();
    core.free();
    return states;
  },

  /** Change a layer between two others, and compare each state with the CPU. */
  async layer(name: keyof typeof CASES, count?: number) {
    const [layer, data, steps] = CASES[name] as unknown as [{ paint?: Record<string, unknown>; layout?: Record<string, unknown> }, object | null, Step[]];
    const doc = {
      version: 8,
      sources: { ...(data && { data }), areas: { type: 'geojson', data: { type: 'FeatureCollection', features: features(20) } } },
      layers: [
        { id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } },
        { id: 'below', type: 'fill', source: 'areas', paint: { 'fill-antialias': false, 'fill-color': '#fc8', 'fill-opacity': 0.5 } },
        { paint: {}, layout: {}, ...structuredClone(layer), id: 'layer', ...(data && { source: 'data' }) },
        // The CPU draws thin lines with approximate edges, but not with such miters.
        { id: 'above', type: 'line', source: 'areas', layout: { 'line-miter-limit': 100 }, paint: { 'line-color': '#8cf', 'line-width': 5 } },
      ],
    };
    if (name === 'see through') doc.layers.shift();
    const own = doc.layers.find(l => l.id === 'layer') as unknown as Record<'paint' | 'layout', Record<string, unknown>>;
    let camera = view(), missing: Parameters<typeof answer>[0] = NONE;
    const start = (layers = doc.layers) => new Core(wasm, { ...doc, layers }, camera).supply().provide(answer(missing));
    let core = start();
    const executor = await gpu();
    const out: (Difference & { name: string; uploaded: number; shown: number; skipped: string; changed?: number })[] = [];
    const checkPaint = ['hillshade', 'raster', 'color relief', 'heatmap'].includes(name);
    let previous: Uint8Array | undefined;
    for (const step of [{ name: 'first' }, ...steps, { name: 'again' }].slice(0, count) as Step[]) {
      const kind = step.paint ? 'paint' : 'layout';
      const change = step[kind];
      if (step.missing) {
        missing = step.missing;
        core.free();
        core = start();
        executor.reset();
      }
      executor.change(core, () => {
        if (change) core.edit([{ type: kind, id: 'layer', property: change[0], value: change[1] ?? null }]);
        if (step.view) core.setView(camera = { ...camera, ...step.view });
        core.supply().provide(answer(missing));
      });
      if (change?.[1] === undefined) delete own[kind][change?.[0] ?? ''];
      else own[kind][change[0]] = change[1];
      const { uploaded, skipped } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = start(), without = start(doc.layers.filter(l => l.id !== 'layer'));
      const result = difference(actual, executor, fresh.render());
      const { pixels: shown } = difference(actual, executor, without.render());
      fresh.free();
      without.free();
      const changed = step.paint && previous ? changedPixels(actual, previous) : undefined;
      if (checkPaint) previous = actual;
      out.push({ name: step.name ?? JSON.stringify(step), uploaded, ...result, shown, changed, skipped: JSON.stringify(skipped) });
    }
    core.free();
    executor.destroy();
    return out;
  },

  /** Compare a layer on a globe with the CPU, also at a pitch in degrees. Their edges can differ by a pixel, since each has its own approximation. */
  async globe(name: keyof typeof GLOBES, show = false, projection: unknown = 'globe', pitch = 0) {
    const [layers, data, steps] = GLOBES[name] as unknown as [{ paint?: Record<string, unknown>; layout?: Record<string, unknown> }[], object, Step[]];
    const own = layers.map(layer => ({ paint: {}, layout: {}, ...structuredClone(layer), id: 'layer', source: 'data' }));
    const background = { id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } as Record<string, unknown>, layout: {} as Record<string, unknown> };
    const doc = { version: 8, glyphs: '/{fontstack}/{range}', projection: { type: projection }, ...(name === 'atmosphere' && { sky: { 'atmosphere-blend': 1 }, light: { position: [1.5, 60, 70] } }), sources: own.length ? { data } : {}, layers: [background, ...own] };
    const target = own[0] ?? background;
    let camera: View = { ...view(), center: [10, 20], zoom: 2, pitch };
    const start = (layers: object[] = doc.layers) => new Core(wasm, { ...doc, layers }, camera).supply().provide(answer(NONE));
    const core = start();
    const executor = await gpu();
    const out: (Difference & { name: string; uploaded: number; lost: number; missed: number; shown: number; wrong: number; skipped: string; images: string[] })[] = [];
    for (const step of [{ name: 'first' }, ...steps, { name: 'again' }, { name: 'a turn', view: { bearing: 31 } }] as Step[]) {
      executor.change(core, () => {
        const kind = step.paint ? 'paint' : 'layout';
        const [property, value] = step[kind] ?? [];
        if (property) {
          core.edit([{ type: kind, id: target.id, property, value: value ?? null }]);
          target[kind]![property] = value;
        }
        if (step.view) core.setView(camera = { ...camera, ...step.view });
        core.supply().provide(answer(NONE));
      });
      const { uploaded, skipped } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const width = camera.width * (camera.pixelRatio ?? 1);
      const fresh = start(), without = start(own.length ? [background] : []);
      const frame = fresh.render(), bare = without.render();
      const wrong = misses(executor, frame);
      const cpu = premultiplied(frame.bytes);
      // The CPU goes on beyond the edge of a map in transition.
      const both = projection !== 'globe';
      out.push({ name: step.name ?? JSON.stringify(step), uploaded, wrong, lost: lost(actual, cpu, width, 1, both), missed: lost(cpu, actual, width, 1, both), shown: lost(actual, premultiplied(bare.bytes), width, 0),
        ...difference(actual, executor, frame), skipped: JSON.stringify(skipped), images: show ? [url(actual, width), url(cpu, width)] : [] });
      bare.hits.free();
      fresh.free();
      without.free();
    }
    core.free();
    executor.destroy();
    return out;
  },

  /** Shapes that the host builds, compared with the CPU. */
  async customLayer(projection: 'mercator' | 'globe', show = false) {
    const type = 'com.example:wind-barbs';
    const globe = projection === 'globe';
    let camera: View = { ...view(), center: [10, 20], zoom: globe ? 2 : 5 };
    const step = globe ? 9 : 1.1;
    const features = Array.from({ length: 169 }, (_, i) => ({ type: 'Feature', id: i, properties: { from: i * 37 % 360, knots: i * 5 % 130 },
      geometry: { type: 'Point', coordinates: [10 + (i % 13 - 6) * step, 20 + (Math.floor(i / 13) - 6) * step] } }));
    const doc = { version: 8, projection: { type: projection }, sources: { wind: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
      'ml2drender:custom-layers': { [type]: { paint: [
        { name: 'com.example:from', type: 'number', default: 0 }, { name: 'com.example:knots', type: 'number', default: 0 },
        { name: 'com.example:width', type: 'number', default: 1.5 }, { name: 'com.example:color', type: 'color', default: 'rgba(20,40,160,0.8)' }] } },
      layers: [{ id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } },
        { id: 'barbs', type, source: 'wind', paint: { 'com.example:from': ['get', 'from'], 'com.example:knots': ['get', 'knots'] } }] };
    const supply = (core: Core) => core.provide(url => ({ bytes: windBarbs(core.layerInput(url)) }));
    const core = supply(new Core(wasm, doc, camera));
    const executor = await gpu();
    const out = [];
    for (const change of [{}, { center: [11, 20.5] }, { bearing: 40 }, { zoom: camera.zoom + 0.4 }, { pixelRatio: 2 }, { pitch: 50 }] as Partial<View>[]) {
      executor.change(core, () => {
        core.setView(camera = { ...camera, ...change });
        supply(core);
      });
      const skipped = executor.skipped.map(({ layer, reason }) => `${layer}: ${reason}`);
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = supply(new Core(wasm, doc, camera));
      const frame = fresh.render();
      const cpu = premultiplied(frame.bytes);
      let shown = 0, differ = 0, max = 0;
      for (let i = 0; i < cpu.length; i += 4) {
        const d = Math.max(...[0, 1, 2, 3].map(k => Math.abs(actual[i + k]! - cpu[i + k]!)));
        if (d > 2) differ++;
        max = Math.max(max, d);
        if (cpu[i]! < 200 && cpu[i + 3] === 255) shown++;
      }
      frame.hits.free();
      fresh.free();
      const width = camera.width * (camera.pixelRatio ?? 1);
      out.push({ name: JSON.stringify(change), shown, differ, max, skipped, images: show ? [url(actual, width), url(cpu, width)] : [] });
    }
    core.free();
    executor.destroy();
    return out;
  },

  /** A flat map with hardly any pitch, which goes through the shaders of a globe, compared with the same without one. */
  async barelyTilted(name: keyof typeof GLOBES, show = false) {
    const [layers, data, steps] = GLOBES[name] as unknown as [{ paint?: object; layout?: object }[], object, Step[]];
    const own = layers.map(layer => ({ paint: {}, layout: {}, ...structuredClone(layer), id: 'layer', source: 'data' }));
    // Unit-size viewport icons switch from nearest to linear at any nonzero pitch.
    // Keep the sampler fixed here so the comparison measures only the change of camera.
    if (name === 'label') Object.assign(own[0]!.layout, { 'icon-size': 1.25 });
    const doc = { version: 8, glyphs: '/{fontstack}/{range}', ...(name === 'town' && { light: { position: [1.5, 200, 40], 'shadow-intensity': 0.6 } }), sources: own.length ? { data } : {}, layers: [
      { id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } }, ...own] };
    let camera: View = { ...view(), center: [10, 20], zoom: 2 };
    const core = new Core(wasm, doc, camera).supply().provide(answer(NONE));
    const executor = await gpu();
    const out: { name: string; lost: number; missed: number; wrong: number; first: number; uploaded: number; skipped: string; images: string[] }[] = [];
    for (const step of [{ name: 'first' }, ...steps, { name: 'a turn', view: { bearing: 31 } }] as Step[]) {
      const shot = async (pitch: number) => {
        executor.change(core, () => {
          if (pitch === 0) {
            for (const kind of ['paint', 'layout'] as const) {
              const [property, value] = step[kind] ?? [];
              if (property) core.edit([{ type: kind, id: own.length ? 'layer' : 'background', property, value: value ?? null }]);
            }
            camera = { ...camera, ...step.view };
          }
          core.setView({ ...camera, pitch });
          core.supply().provide(answer(NONE));
        });
        const { uploaded, skipped } = executor;
        const ids: string[] = [];
        for (let y = 4; y < 512; y += 8) for (let x = 4; x < 512; x += 8) ids.push(executor.hits(x + 0.5, y + 0.5).join());
        return { pixels: await executor.pixels(), ids, uploaded, skipped: JSON.stringify(skipped) };
      };
      const flat = await shot(0), tilted = await shot(1e-3);
      const width = camera.width * (camera.pixelRatio ?? 1);
      out.push({ name: step.name ?? JSON.stringify(step), lost: lost(tilted.pixels, flat.pixels, width), missed: lost(flat.pixels, tilted.pixels, width),
        wrong: tilted.ids.filter((ids, i) => ids !== flat.ids[i]).length, first: flat.uploaded, uploaded: tilted.uploaded, skipped: tilted.skipped,
        images: show ? [url(tilted.pixels, width), url(flat.pixels, width)] : [] });
    }
    core.free();
    executor.destroy();
    return out;
  },

  /** The `terrain` of a style, compared with a grid of the same hills that the host sets. */
  async styleTerrain(show = false) {
    const block = (id: number, x: number, y: number, size: number) => ({ type: 'Feature', id, properties: {}, geometry: { type: 'Polygon',
      coordinates: [[[x, y], [x + size, y], [x + size, y + size], [x, y + size], [x, y]].map(([x, y]) => toLngLat(x!, y!))] } });
    const doc = (terrain: object | undefined, more = {}) => ({ version: 8, ...(terrain && { terrain }), state: { lift: { default: 3 } }, ...more,
      sources: { hills: source('hills', 'raster-dem', { tileSize: 256, maxzoom: 13 }),
        land: { type: 'geojson', data: { type: 'FeatureCollection', features: features(400) } },
        town: { type: 'geojson', data: { type: 'FeatureCollection', features: [block(7001, 150, 330, 40), block(7002, 300, 200, 50), block(7003, 230, 90, 30)] } } },
      layers: [{ id: 'sky', type: 'background', paint: { 'background-color': 'rgb(202, 219, 184)' } },
        { id: 'land', type: 'fill', source: 'land', paint: { 'fill-color': ['match', ['%', ['id'], 3], 0, '#70a060', 1, '#c0b070', '#908070'], 'fill-antialias': false } },
        { id: 'edges', type: 'line', source: 'land', paint: { 'line-color': '#fff', 'line-width': 2 } },
        { id: 'town', type: 'fill-extrusion', source: 'town', paint: { 'fill-extrusion-height': 700, 'fill-extrusion-color': '#c04040' } }] });
    const shot = async (core: Core, executor: Executor, change: () => void, missing: Step['missing'] = NONE) => {
      const asked = new Set<string>();
      executor.change(core, () => {
        change();
        core.supply().provide(url => { asked.add(url); return answer(missing)(url); });
      });
      const pixels = await executor.pixels();
      const ids: string[] = [];
      for (let y = 4; y < 512; y += 8) for (let x = 4; x < 512; x += 8) ids.push(String(executor.hits(x + 0.5, y + 0.5)));
      return { pixels, ids, uploaded: executor.uploaded, skipped: JSON.stringify(executor.skipped), asked: asked.size, image: show ? url(pixels, 512) : '' };
    };
    const apart = (a: Awaited<ReturnType<typeof shot>>, b: Awaited<ReturnType<typeof shot>>) => {
      let far = 0;
      for (let i = 0; i < a.pixels.length; i += 4) far += +([0, 1, 2, 3].some(k => Math.abs(a.pixels[i + k]! - b.pixels[i + k]!) > 24));
      return { far, wrong: a.ids.filter((ids, i) => ids !== b.ids[i]).length };
    };
    /** The points at which the core reads elevations, with their true heights. */
    const grid = ({ center, zoom, bearing = 0, pitch = 0 }: View, lift: number) => {
      const count = 64 * 2 ** Math.round(zoom);
      const middle = [center[0] / 360 + 0.5, 0.5 - Math.asinh(Math.tan(center[1] * Math.PI / 180)) / (2 * Math.PI)];
      // A tilted view shows more ahead than behind, and more yet if the ground sinks.
      const turn = bearing * Math.PI / 180, far = pitch ? 1.3 : 0.55;
      const shown = [[-far, pitch ? -2.1 : -0.55], [far, pitch ? -2.1 : -0.55], [0.55, 0.75], [-0.55, 0.75]].map(([x, y]) =>
        [x! * Math.cos(turn) - y! * Math.sin(turn), x! * Math.sin(turn) + y! * Math.cos(turn)].map((v, i) => (middle[i]! + v / 2 ** zoom) * count));
      const [x0, y0] = [0, 1].map(i => Math.floor((Math.min(...shown.map(p => p[i]!)) - 4) / 8) * 8), [x1, y1] = [0, 1].map(i => Math.ceil((Math.max(...shown.map(p => p[i]!)) + 4) / 8) * 8);
      const [columns, rows] = [x1! - x0! + 1, y1! - y0! + 1];
      const lat = (y: number) => Math.atan(Math.sinh(Math.PI * (1 - 2 * y / count))) * 180 / Math.PI;
      return { columns, rows, bounds: [(x0! / count - 0.5) * 360, lat(y1!), (x1! / count - 0.5) * 360, lat(y0!)] as [number, number, number, number],
        elevations: Float32Array.from({ length: columns * rows }, (_, i) => lift * hillAt((x0! + i % columns) / count, (y0! + Math.floor(i / columns)) / count)) };
    };
    let camera: View = { ...view(), pitch: 55 };
    const lifted = { source: 'hills', exaggeration: 3 };
    const [core, host, flat] = [doc(lifted), doc(undefined), doc(undefined)].map(style => new Core(wasm, style, camera));
    const executors = [await gpu(), await gpu(), await gpu()] as const;
    const states = [];
    for (const step of [{ name: 'first' }, { name: 'a small pan', view: { center: toLngLat(262, 250) } }, { name: 'another', view: { center: toLngLat(268, 262) } }, { name: 'a pan back', view: { center: toLngLat(262, 250) } }, { name: 'a turn', view: { bearing: 15 } }, { name: 'again' },
      { name: 'from above', view: { pitch: 0 } }, { name: 'closer', view: { zoom: 12.8, bearing: 90, pitch: 55 } }, { name: 'far', view: { zoom: 10.7, bearing: 0 } }] as Step[]) {
      camera = { ...camera, ...step.view };
      const move = (core: Core) => () => core.setView(camera);
      const got = await shot(core!, executors[0], move(core!));
      const right = await shot(host!, executors[1], () => { host!.setView(camera); host!.setTerrain(grid(camera, 3)); });
      const plain = await shot(flat!, executors[2], move(flat!));
      states.push({ name: step.name!, ...apart(got, right), relief: apart(got, plain).far, buildings: got.ids.filter(ids => /700/.test(ids)).length,
        uploaded: got.uploaded, asked: got.asked, unasked: plain.asked, skipped: got.skipped, images: [got.image, right.image] });
    }
    const others: { name: string; colors: number; skipped: string; asked: number; image: string }[] = [];
    const start = async (name: string, style: object, camera: View, missing?: Step['missing'], change = (_: Core) => {}) => {
      const [core, executor] = [new Core(wasm, style, camera), await gpu()];
      const got = await shot(core, executor, () => change(core), missing);
      others.push({ name, colors: new Set(new Uint32Array(got.pixels.buffer)).size, skipped: got.skipped, asked: got.asked, image: got.image });
      core.free();
      executor.destroy();
      return got;
    };
    const near = { ...view(), pitch: 55 };
    const whole = await start('whole', doc(lifted), near);
    const parents = await start('parents', doc(lifted), near, z => z > 11);
    const none = await start('nothing', doc(lifted), near, () => true);
    const ground = await start('level ground', doc(undefined), near, undefined, core => core.setTerrain(grid(near, 0)));
    const level = await start('level', doc(undefined), near);
    const zero = await start('no exaggeration', doc({ source: 'hills', exaggeration: 0 }), near);
    await start('a globe', doc(lifted, { projection: { type: 'vertical-perspective' } }), near);
    for (const each of [core, host, flat]) each!.free();
    for (const each of executors) each.destroy();
    return { states, others, parents: apart(whole, parents), nothing: apart(ground, none), zero: apart(level, zero) };
  },

  /** A tilted view of terrain up to its far edge. Terrain without height shows the same as a map without terrain. */
  async farTerrain(show = false) {
    const area = (id: number, x: number, y: number) => ({ type: 'Feature', id, properties: {}, geometry: { type: 'Polygon',
      coordinates: [[[x, y], [x + 80, y], [x + 80, y + 80], [x, y + 80], [x, y]].map(([x, y]) => toLngLat(x!, y!))] } });
    const areas = Array.from({ length: 400 }, (_, i) => area(i, (i % 20) * 160 - 1344 + 80 * (Math.floor(i / 20) % 2), Math.floor(i / 20) * 160 - 1344));
    const roads = Array.from({ length: 17 }, (_, i) => ({ type: 'Feature', id: 1000 + i, properties: {}, geometry: { type: 'LineString',
      coordinates: [toLngLat(-1400, i * 200 - 1344), toLngLat(1900, i * 200 - 1300)] } }));
    const doc = (kind: string, exaggeration: number) => ({ version: 8, ...(exaggeration && { terrain: { source: 'hills', exaggeration } }),
      sources: { hills: source('hills', 'raster-dem', { tileSize: 256, maxzoom: 13 }), photo: source('photo', 'raster', { tileSize: 256 }),
        land: { type: 'geojson', data: { type: 'FeatureCollection', features: areas } }, roads: { type: 'geojson', data: { type: 'FeatureCollection', features: roads } } },
      layers: [{ id: 'sky', type: 'background', paint: { 'background-color': '#f4f0e0' } },
        ...(kind === 'photo' ? [{ id: 'photo', type: 'raster', source: 'photo', paint: { 'raster-fade-duration': 0 } }] : []),
        ...(kind === 'land' ? [{ id: 'land', type: 'fill', source: 'land', paint: { 'fill-color': ['match', ['%', ['id'], 3], 0, '#3060c0', 1, '#c04030', '#208040'], 'fill-antialias': false } },
          { id: 'roads', type: 'line', source: 'roads', paint: { 'line-color': '#000', 'line-width': 6 } }] : []),
        ...(kind === 'heat' ? [{ id: 'heat', type: 'heatmap', source: 'land', paint: { 'heatmap-radius': 60 } }] : []),
        ...(kind === 'heat of lines' ? [{ id: 'heat', type: 'heatmap', source: 'roads', layout: { 'heatmap-geometry-mode': 'line' }, paint: { 'heatmap-radius': 60, 'heatmap-weight': 0.6 } }] : []),
        ...(kind === 'dots' ? [{ id: 'dots', type: 'circle', source: 'land', ...(exaggeration && { layout: { 'circle-sort-key': ['id'] } }), paint: { 'circle-radius': 14, 'circle-color': '#c04030', 'circle-pitch-alignment': 'map', 'circle-pitch-scale': 'map' } }] : []),
      ] });
    const out = [];
    for (const kind of ['land', 'photo', 'heat', 'heat of lines', 'dots']) for (const exaggeration of kind === 'land' ? [1e-9, 3] : [1e-9]) {
      const cameras = [{ pitch: 60 }, { pitch: 60, bearing: 45 }, { pitch: 40, bearing: -100 }, { pitch: 0, bearing: 0 }].map(c => ({ ...view(), ...c }));
      // Without terrain, the core gives lines the same width near and far.
      const cores = [doc(kind, exaggeration), doc(kind, 0)].map(style => new Core(wasm, style, cameras[0]!));
      const executors = [await gpu(), await gpu()];
      for (const camera of cameras) {
        const shots = [];
        for (const [i, core] of cores.entries()) {
          let asked = 0;
          const start = performance.now();
          executors[i]!.change(core, () => {
            core.setView(camera);
            core.supply().provide(url => { asked++; return answer(NONE)(url); });
          });
          const time = performance.now() - start;
          const pixels = await executors[i]!.pixels();
          const ids: string[] = [];
          for (let y = 4; y < 512; y += 8) for (let x = 4; x < 512; x += 8) ids.push(String(executors[i]!.hits(x + 0.5, y + 0.5)));
          // Whether the hits are those of what shows, as far as the color says it.
          const unlike = ids.filter((ids, k) => {
            const at = ((k >> 6) * 8 + 4) * 512 + (k & 63) * 8 + 4 << 2;
            const color = [...pixels.slice(at, at + 3)];
            const top = ids.split(',')[0];
            if (kind === 'land') {
              if (color.every(v => v === 0)) return !(Number(top) >= 1000);
              const fill = [[0x30, 0x60, 0xc0], [0xc0, 0x40, 0x30], [0x20, 0x80, 0x40]].findIndex(c => c.every((v, i) => v === color[i]));
              if (fill >= 0) return top === '' || Number(top) >= 1000 || Number(top) % 3 !== fill;
            }
            if (kind === 'dots' && [0xc0, 0x40, 0x30].every((v, i) => v === color[i])) return top === '';
            return [0xf4, 0xf0, 0xe0].every((v, i) => v === color[i]) && top !== '';
          }).length;
          shots.push({ unlike, pixels, ids, asked, time, uploaded: executors[i]!.uploaded, image: show ? url(pixels, 512) : '' });
        }
        const [got, right] = shots as [typeof shots[0], typeof shots[0]];
        const rows = [0, 0, 0, 0];
        let bare = 0;
        // The CPU's view of the same terrain.
        const cpu = { rows: [0, 0, 0, 0], bare: 0, wrong: 0, time: performance.now() };
        const frame = cores[0]!.render();
        cpu.time = Math.round(performance.now() - cpu.time);
        cpu.wrong = got.ids.filter((id, k) => id !== String(frame.hits.at((k & 63) * 8 + 4.5, (k >> 6) * 8 + 4.5))).length;
        frame.hits.free();
        for (let i = 0; i < got.pixels.length; i += 4) {
          if ([0, 1, 2].some(k => Math.abs(got.pixels[i + k]! - frame.bytes[i + k]!) > 40)) cpu.rows[Math.floor(i / 4 / 512 / 128)]!++;
          cpu.bare += +(frame.bytes[i + 3]! < 255);
          if ([0, 1, 2].some(k => Math.abs(got.pixels[i + k]! - right.pixels[i + k]!) > 40)) rows[Math.floor(i / 4 / 512 / 128)]!++;
          bare += +([0xf4, 0xf0, 0xe0].every((v, k) => got.pixels[i + k] === v) && [0xf4, 0xf0, 0xe0].some((v, k) => right.pixels[i + k] !== v));
        }
        out.push({ kind, exaggeration, camera: JSON.stringify({ pitch: camera.pitch, bearing: camera.bearing }), rows, bare, cpu,
          unlike: [got.unlike, right.unlike], wrong: got.ids.filter((id, i) => id !== right.ids[i]).length, asked: [got.asked, right.asked], uploaded: got.uploaded, time: Math.round(got.time), images: [got.image, right.image, show ? url(frame.bytes, 512) : ''] });
      }
      cores.forEach(core => core.free());
      executors.forEach(executor => executor.destroy());
    }
    return out;
  },

  /** Shadows and occlusion on tilted ground, as both renderers show them. */
  async groundShadows(show = false) {
    const features = Array.from({ length: 49 }, (_, id) => {
      const [x, y] = [-180 + id % 7 * 130, -250 + Math.floor(id / 7) * 130];
      const ring = [[x, y], [x + 40, y], [x + 40, y + 30], [x, y + 30], [x, y]].map(([x, y]) => toLngLat(x!, y!));
      return { type: 'Feature', id, properties: {}, geometry: { type: 'Polygon', coordinates: [ring] } };
    });
    const land = { type: 'Feature', properties: {}, geometry: { type: 'Polygon',
      coordinates: [[[-5000, -7000], [5500, -7000], [5500, 5000], [-5000, 5000], [-5000, -7000]].map(([x, y]) => toLngLat(x!, y!))] } };
    const doc = (shaded: boolean) => ({ version: 8, light: { anchor: 'map', position: [1.15, 210, 50], 'shadow-intensity': shaded ? 0.6 : 0 },
      sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features } }, land: { type: 'geojson', data: land } },
      layers: [{ id: 'land', type: 'fill', source: 'land', paint: { 'fill-color': '#eee' } },
        { id: 'b', type: 'fill-extrusion', source: 's', paint: { 'fill-extrusion-height': 700, 'fill-extrusion-color': '#c84',
          'fill-extrusion-ambient-occlusion-ground-intensity': shaded ? 0.6 : 0, 'fill-extrusion-ambient-occlusion-ground-radius': 300 } }] });
    const out = [];
    const edge = [...toLngLat(-4000, 4000), ...toLngLat(4500, -6000)] as [number, number, number, number];
    for (const pitch of [0, 40, 60]) for (const bearing of [0, 130]) {
      const camera: View = { ...view(), pitch, bearing };
      const executor = await gpu();
      const frames = [];
      for (const shaded of [true, false]) {
        const core = new Core(wasm, doc(shaded), camera);
        executor.reset();
        executor.change(core, () => core.setTerrain({ bounds: edge, columns: 2, rows: 2, elevations: new Float32Array(4) }));
        const pixels = await executor.pixels();
        const cpu = core.render();
        cpu.hits.free();
        core.free();
        frames.push({ pixels, cpu: cpu.bytes });
      }
      const [{ pixels, cpu }, bare] = frames as [typeof frames[0], typeof frames[0]];
      let far = 0, shaded = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        // Only the GPU shades buildings by others.
        if (bare.cpu[i] !== 0xee || bare.cpu[i + 2] !== 0xee) continue;
        shaded += +(cpu[i]! < 0xe0);
        far += +(Math.abs(cpu[i]! - pixels[i]!) > 24);
      }
      executor.destroy();
      out.push({ pitch, bearing, far, shaded, images: show ? [url(pixels, 512), url(cpu, 512)] : [] });
    }
    return out;
  },

  /** Heatmaps of lines and areas on a tilted map without terrain, next to level terrain, and after small pans. */
  async tiltedHeat(show = false) {
    const roads = Array.from({ length: 17 }, (_, i) => ({ type: 'Feature', id: 100 + i, properties: {}, geometry: { type: 'LineString',
      coordinates: [toLngLat(-1400, i * 200 - 1344), toLngLat(1900, i * 200 - 1300)] } }));
    const fields = Array.from({ length: 100 }, (_, i) => {
      const [x, y] = [(i % 10) * 320 - 1344, Math.floor(i / 10) * 320 - 1344];
      return { type: 'Feature', id: i, properties: {}, geometry: { type: 'Polygon', coordinates: [[[x, y], [x + 150, y + 20], [x + 130, y + 170], [x - 20, y + 140], [x, y]].map(([x, y]) => toLngLat(x!, y!))] } };
    });
    // Around the world, and across the antimeridian.
    const parallels = Array.from({ length: 9 }, (_, i) => ({ type: 'Feature', id: i, properties: {}, geometry: { type: 'LineString',
      coordinates: Array.from({ length: 25 }, (_, k) => [k * 15 - 180, i * 18 - 72 + (k % 24 < 12 ? k % 24 : 24 - k % 24)]) } }));
    const boxes = Array.from({ length: 24 }, (_, i) => {
      const [x, y] = [(i % 6) * 60 - 195, Math.floor(i / 6) * 32 - 60];
      return { type: 'Feature', id: i, properties: {}, geometry: { type: 'Polygon', coordinates: [[[x, y], [x + 30, y], [x + 30, y + 16], [x, y + 16], [x, y]]] } };
    });
    const doc = (mode: string, terrain: boolean, world: boolean) => ({ version: 8, ...(terrain && { terrain: { source: 'hills', exaggeration: 1e-9 } }),
      sources: { hills: source('hills', 'raster-dem', { tileSize: 256, maxzoom: 13 }),
        shapes: { type: 'geojson', data: { type: 'FeatureCollection', features: mode === 'line' ? world ? parallels : roads : world ? boxes : fields } } },
      layers: [{ id: 'sky', type: 'background', paint: { 'background-color': '#f4f0e0' } },
        { id: 'heat', type: 'heatmap', source: 'shapes', layout: { 'heatmap-geometry-mode': mode }, paint: { 'heatmap-radius': world ? 25 : 60, 'heatmap-weight': 0.6 } }] });
    const out = [];
    for (const world of [false, true]) for (const mode of ['line', 'polygon']) {
      const cameras = (world ? [{ center: [170, 10] as Point, zoom: 1, pitch: 60, pixelRatio: 2 }, { center: [172, 9] as Point, zoom: 1, pitch: 60, pixelRatio: 2 }, { center: [-100, 30] as Point, zoom: 0.5, pitch: 60, bearing: 80, pixelRatio: 2 }]
        : [{ pitch: 60 }, { pitch: 60, center: toLngLat(266, 250) }, { pitch: 60, center: toLngLat(272, 243) }, { pitch: 60, bearing: 45 }, { pitch: 35, bearing: -100, pixelRatio: 2 }, { pitch: 60, pixelRatio: 2 }, { pitch: 60, pixelRatio: 4 }])
        .map(c => ({ ...view(), ...c }));
      const cores = [doc(mode, false, world), doc(mode, true, world)].map(style => new Core(wasm, style, cameras[0]!));
      const executors = [await gpu(), await gpu(), await gpu()];
      for (const [nth, camera] of cameras.entries()) {
        const size = 512 * (camera.pixelRatio ?? 1);
        const fresh = new Core(wasm, doc(mode, false, world), camera);
        const [got, right, again] = await Promise.all([...cores, fresh].map(async (core, i) => {
          executors[i]!.change(core, () => {
            core.setView(camera);
            core.supply().provide(answer(NONE));
          });
          const { uploaded, skipped } = executors[i]!;
          const pixels = await executors[i]!.pixels();
          return { uploaded, skipped: JSON.stringify(skipped), pixels, image: show ? url(pixels, size) : '' };
        }));
        const off = (a: Uint8Array, b: Uint8Array, most: number) => {
          const quarters = [0, 0, 0, 0];
          for (let i = 0; i < a.length; i += 4) {
            if ([0, 1, 2].some(k => Math.abs(a[i + k]! - b[i + k]!) > most)) quarters[Math.floor(i / a.length * 4)]! += 4 / a.length;
          }
          return quarters.map(part => Number((part * 4).toFixed(4)));
        };
        out.push({ world, mode, nth, ratio: size / 512, rows: off(got!.pixels, right!.pixels, 40), again: off(got!.pixels, again!.pixels, 3),
          uploaded: got!.uploaded, whole: again!.uploaded, skipped: got!.skipped, images: [got!.image, right!.image] });
        fresh.free();
        executors[2]!.reset();
      }
      cores.forEach(core => core.free());
      executors.forEach(executor => executor.destroy());
    }
    return out;
  },

  /** Backgrounds of level terrain, next to those of the same map without terrain. */
  async terrainBackgrounds(show = false) {
    const pictures = labelStyle([]);
    const land = { type: 'geojson', data: { type: 'Feature', properties: {}, geometry: { type: 'Polygon', coordinates: [[[-170, -60], [170, -60], [170, 60], [-170, 60], [-170, -60]]] } } };
    const fill = { id: 'land', type: 'fill', source: 'land', paint: { 'fill-color': '#40a060' } };
    const bg = (paint: object, id = 'bg') => ({ id, type: 'background', paint });
    const cases = { 'only land': [fill], solid: [bg({ 'background-color': '#f4f0e0' })], 'below land': [bg({ 'background-color': '#f4f0e0' }), fill],
      translucent: [bg({ 'background-color': '#c04030', 'background-opacity': 0.5 })], pattern: [bg({ 'background-pattern': 'dot' })],
      'above land': [bg({ 'background-color': '#f4f0e0' }), fill, bg({ 'background-color': '#2040c0', 'background-opacity': 0.4 }, 'tint')] };
    const cameras = [{ center: [20, 10] as Point, zoom: 1, pitch: 60 }, { center: [20, 10] as Point, zoom: 2, pitch: 60, bearing: 40 }, { center: [20, 70] as Point, zoom: 2, pitch: 0 }, { center: [20, 58] as Point, zoom: 5, pitch: 50, bearing: 200, pixelRatio: 2 }];
    const out = [];
    for (const projection of ['mercator', 'vertical-perspective']) for (const [name, layers] of Object.entries(cases)) for (const [nth, camera] of cameras.entries()) {
      const full = { ...view(), pixelRatio: 1, ...camera }, size = 512 * full.pixelRatio;
      const shots = await Promise.all([1e-9, 0].map(async exaggeration => {
        const core = new Core(wasm, { ...pictures, projection: { type: projection }, ...(exaggeration && { terrain: { source: 'hills', exaggeration } }),
          sources: { hills: source('hills', 'raster-dem', { tileSize: 256, maxzoom: 13 }), land }, layers }, full);
        const executor = await gpu();
        executor.change(core, () => core.supply().provide(answer(NONE)));
        const pixels = await executor.pixels(), skipped = JSON.stringify(executor.skipped);
        core.free();
        executor.destroy();
        return { pixels, skipped };
      }));
      const [got, right] = shots as [typeof shots[0], typeof shots[0]];
      let far = 0, shown = 0;
      for (let k = 0; k < got.pixels.length; k += 4) {
        far += +[0, 1, 2, 3].some(c => Math.abs(got.pixels[k + c]! - right.pixels[k + c]!) > 24);
        shown += +(right.pixels[k + 3]! > 0);
      }
      out.push({ projection, name, nth, far: far / size / size, shown: shown / size / size, skipped: got.skipped,
        images: show ? [got, right].map(({ pixels }) => url(pixels, size)) : [] });
    }
    return out;
  },

  /**
   * Labels and circles that stand on terrain. Without heights they are as on a tilted map without terrain, and circles
   * that the GPU puts on the hills are where the CPU puts sorted ones. A road stays below them wherever its layer is.
   */
  async standing(show = false) {
    const spots = Array.from({ length: 900 }, (_, i) => label(i + 1, (i % 30) * 40 - 324 + (i * 7) % 11, Math.floor(i / 30) * 40 - 640 + (i * 5) % 13, i % 9 ? '' : `Hill ${i}`));
    const roads = Array.from({ length: 9 }, (_, i) => ({ type: 'Feature', id: 2000 + i, properties: { name: `Long Road ${i}`, kind: 1 }, geometry: { type: 'LineString',
      coordinates: [toLngLat(-400, i * 90 - 300), toLngLat(200, i * 90 - 240), toLngLat(900, i * 90 - 330)] } }));
    // It is put on the ground as a whole.
    const way = { id: 'way', type: 'line', source: 'roads', paint: { 'line-color': '#2060c0', 'line-width': 12, 'line-layer-opacity': 0.5 } };
    const doc = (exaggeration: number, sorted: boolean, labels: boolean, lying?: 'point' | 'line', road?: 'below' | 'above') => {
      const flat = { 'text-pitch-alignment': 'map', 'icon-pitch-alignment': 'map', 'text-rotation-alignment': 'map', 'symbol-placement': lying };
      const marks = labelStyle(lying === 'line' ? roads as never : spots, lying && flat);
      return { ...marks, ...(exaggeration && { terrain: { source: 'hills', exaggeration } }),
        sources: { ...marks.sources, hills: source('hills', 'raster-dem', { tileSize: 256, maxzoom: 13 }), ...(road && { roads: { type: 'geojson', data: { type: 'FeatureCollection', features: roads } } }) },
        layers: [{ id: 'sky', type: 'background', paint: { 'background-color': '#f4f0e0' } }, ...(road === 'below' ? [way] : []),
          ...(lying ? [] : [{ id: 'dots', type: 'circle', source: 'points', ...(sorted && { layout: { 'circle-sort-key': ['*', 0, ['id']] } }),
            paint: { 'circle-radius': 7, 'circle-color': '#c04030', 'circle-stroke-width': 1, 'circle-stroke-color': '#fff' } }]),
          ...(road === 'above' ? [way] : []), ...(labels ? [marks.layers[2]] : [])] };
    };
    const out = [];
    for (const [name, first, second, samples] of [
      ['level', doc(1e-9, false, true), doc(0, false, true), 1], ['hills', doc(3, false, false), doc(3, true, false), 1],
      ['hills with a road', doc(3, false, true, undefined, 'below'), doc(3, false, true, undefined, 'above'), 1],
      ['smooth hills', doc(3, false, true), doc(3, true, true), 4],
      ['lying', doc(1e-9, false, true, 'point'), doc(0, false, true, 'point'), 1], ['along roads', doc(1e-9, false, true, 'line'), doc(0, false, true, 'line'), 1]] as const) {
      const cameras = [{ pitch: 60 }, { pitch: 60, center: toLngLat(262, 250) }, { pitch: 55, bearing: 40, zoom: 12.4 }, { pitch: 30, bearing: -100, zoom: 11.5, pixelRatio: 2 }, { pitch: 0, bearing: 0, zoom: 12, pixelRatio: 1 }]
        .map(c => ({ ...view(), pixelRatio: 1, ...c }));
      const cores = [first, second].map(style => new Core(wasm, style, cameras[0]!));
      const executors = [await gpu(), await gpu()];
      executors.forEach(executor => executor.setSceneSamples(samples));
      for (const camera of cameras) {
        const size = 512 * camera.pixelRatio;
        const shots = [];
        for (const [i, core] of cores.entries()) {
          executors[i]!.change(core, () => {
            core.setView(camera);
            core.supply().provide(answer(NONE));
            core.supply();
          });
          const pixels = await executors[i]!.pixels();
          let unlike = 0;
          const ids: string[] = [];
          for (let y = 4; y < 512; y += 8) for (let x = 4; x < 512; x += 8) {
            const at = (Math.floor((y + 0.5) * camera.pixelRatio) * size + Math.floor((x + 0.5) * camera.pixelRatio)) * 4;
            ids.push(String(executors[i]!.hits(x + 0.5, y + 0.5)));
            const is = (color: number[]) => color.every((v, k) => pixels[at + k] === v);
            unlike += +(is([0xc0, 0x40, 0x30]) && ids.at(-1) === '');
            // A label's box has room around the letters.
            unlike += +(name === 'hills' && is([0xf4, 0xf0, 0xe0]) && ids.at(-1) !== '');
          }
          let marks = 0;
          for (let k = 0; k < pixels.length; k += 4) marks += +(pixels[k] === 0xc0 && pixels[k + 1] === 0x40);
          shots.push({ pixels, ids, unlike, marks, uploaded: executors[i]!.uploaded, image: show ? url(pixels, size) : '' });
        }
        const [got, right] = shots as [typeof shots[0], typeof shots[0]];
        const cpu = { far: 0, wrong: 0 };
        const frame = cores[0]!.render();
        cpu.wrong = got.ids.filter((id, k) => id !== String(frame.hits.at((k & 63) * 8 + 4.5, (k >> 6) * 8 + 4.5))).length;
        frame.hits.free();
        for (let k = 0; k < got.pixels.length; k += 4) cpu.far += +[0, 1, 2].some(c => Math.abs(got.pixels[k + c]! - frame.bytes[k + c]!) > 24);
        let far = 0;
        for (let k = 0; k < got.pixels.length; k += 4) far += +[0, 1, 2].some(c => Math.abs(got.pixels[k + c]! - right.pixels[k + c]!) > 24);
        out.push({ name, camera: JSON.stringify({ pitch: camera.pitch, bearing: camera.bearing, zoom: camera.zoom }), far, cpu, marks: [got.marks, right.marks], wrong: got.ids.filter((id, i) => id !== right.ids[i]).length,
          unlike: [got.unlike, right.unlike], uploaded: [got.uploaded, right.uploaded], passes: executors[0]!.groundPasses, skipped: executors[0]!.skipped, images: [got.image, right.image, show ? url(frame.bytes, size) : ''] });
      }
      cores.forEach(core => core.free());
      executors.forEach(executor => executor.destroy());
    }
    return out;
  },

  /** Marks that buildings hide. The color of a mark tells its id, and rays to the camera tell which ones have to be hidden. */
  async hiddenMarks(show = false) {
    const HEIGHT = 1500;
    const mercator = ([lng, lat]: Point) => [lng / 360 + 0.5, 0.5 - Math.asinh(Math.tan(lat * Math.PI / 180)) / 2 / Math.PI] as const;
    const spots = Array.from({ length: 625 }, (_, i) => [i + 1, (i % 25) * 37 - 188 + (i * 7) % 11, Math.floor(i / 25) * 37 - 188 + (i * 5) % 13] as const);
    const towers = Array.from({ length: 36 }, (_, i) => [2000 + i, (i % 6) * 130 - 70, Math.floor(i / 6) * 130 - 70, 14 + (i * 5) % 17] as const);
    const corners = (x: number, y: number, r: number) => [[x - r, y - r], [x + r, y - r], [x + r, y + r], [x - r, y + r], [x - r, y - r]].map(([x, y]) => toLngLat(x!, y!));
    const color = ['rgb', ['*', 5, ['%', ['id'], 50]], ['*', 5, ['floor', ['/', ['id'], 50]]], 255];
    const doc = (kind: string, projection: string, exaggeration: number) => {
      // The color encodes the id. Leave enough solid pixels to read it
      // even when perspective softens the edges of letters lying on the ground.
      const marks = labelStyle(spots.map(([id, x, y]) => label(id, x, y, 'I')));
      const circle = { type: 'circle', layout: kind === 'sorted' ? { 'circle-sort-key': ['*', 0, ['id']] } : {},
        paint: { 'circle-radius': 5, 'circle-color': color, ...(kind === 'flat dots' && { 'circle-pitch-alignment': 'map', 'circle-pitch-scale': 'map' }) } };
      const text = { type: 'symbol', layout: { 'text-field': ['get', 'name'], 'text-font': ['Shapes'], 'text-size': kind === 'lying labels' ? 32 : 26, 'text-allow-overlap': true, 'text-pitch-alignment': kind === 'lying labels' ? 'map' : 'viewport' },
        paint: { 'text-color': color } };
      return { version: 8, glyphs: marks.glyphs, projection: { type: projection }, ...(exaggeration && { terrain: { source: 'hills', exaggeration } }),
        sources: { points: marks.sources['points'], hills: source('hills', 'raster-dem', { tileSize: 256, maxzoom: 13 }),
          towers: { type: 'geojson', data: { type: 'FeatureCollection', features: towers.map(([id, x, y, r]) => ({ type: 'Feature', id, properties: {}, geometry: { type: 'Polygon', coordinates: [corners(x, y, r)] } })) } } },
        layers: [{ id: 'sky', type: 'background', paint: { 'background-color': '#f4f0e0' } },
          { id: 'towers', type: 'fill-extrusion', source: 'towers', paint: { 'fill-extrusion-color': '#b06040', 'fill-extrusion-height': HEIGHT } },
          { id: 'marks', source: 'points', ...(kind.endsWith('labels') ? text : circle) }] };
    };
    const out = [];
    const tilted = [{ pitch: 0 }, { pitch: 55, bearing: 30 }, { pitch: 40, bearing: -100, zoom: 11.6, pixelRatio: 2 }];
    for (const [name, projection, exaggeration, samples, cameras] of [
      ['flat', 'mercator', 0, 1, tilted], ['level terrain', 'mercator', 1e-9, 1, tilted], ['hills', 'mercator', 2, 4, tilted.slice(1)],
      ['globe', 'vertical-perspective', 0, 1, tilted], ['hills on a globe', 'vertical-perspective', 2, 1, tilted.slice(1, 2)],
    ] as const) for (const kind of ['dots', 'sorted', 'flat dots', 'labels', 'lying labels']) {
      const views = cameras.map(c => ({ ...view(), bearing: 0, pixelRatio: 1, ...c }));
      const core = new Core(wasm, doc(kind, projection, exaggeration), views[0]!);
      const executor = await gpu();
      executor.setSceneSamples(samples);
      for (const camera of views) {
        const side = 512 * camera.pixelRatio;
        const shoot = async (hide: boolean) => {
          executor.change(core, () => {
            core.hideMarksBehindBuildings(hide);
            core.setView(camera);
            core.supply().provide(answer(NONE));
            core.supply();
          });
          const pixels = await executor.pixels();
          const seen = new Map<number, [number, number]>(), sizes = new Map<number, number>();
          for (let k = 0; k < pixels.length; k += 4) if (pixels[k + 2] === 255 && !(pixels[k]! % 5) && !(pixels[k + 1]! % 5)) {
            const id = pixels[k]! / 5 + pixels[k + 1]! * 10;
            sizes.set(id, (sizes.get(id) ?? 0) + 1);
            if (!seen.has(id)) seen.set(id, [k / 4 % side, Math.floor(k / 4 / side)].map(v => (v + 0.5) / camera.pixelRatio) as [number, number]);
          }
          // The edges of marks that overlap look like other ids.
          for (const [id, size] of sizes) if (size < 8) seen.delete(id);
          return { pixels, seen, hits: ([x, y]: [number, number]) => String(executor.hits(x, y)).split(',').map(Number) };
        };
        const before = await shoot(false);
        const shown = [...before.seen].filter(([id, at]) => !before.hits(at).includes(id)).length;
        const after = await shoot(true);
        // A mark that shows can be hit, and one that does not cannot.
        const unlike = [shown, [...after.seen].filter(([id, at]) => !after.hits(at).includes(id)).length,
          [...before.seen].filter(([id, at]) => !after.seen.has(id) && after.hits(at).includes(id)).length];
        const again = await shoot(false);
        const world = 512 * 2 ** camera.zoom, [cx, cy] = mercator(camera.center as Point);
        const [sin, cos] = [Math.sin, Math.cos].map(f => f(camera.pitch * Math.PI / 180)) as [number, number];
        const turn = camera.bearing * Math.PI / 180;
        const eye = [-Math.sin(turn) * sin * 768, Math.cos(turn) * sin * 768, cos * 768] as const;
        const local = (p: Point) => mercator(p).map((v, k) => (v - [cx, cy][k]!) * world) as [number, number];
        const high = HEIGHT / 40075016.68 / Math.cos(camera.center[1]! * Math.PI / 180) * world;
        /** Marks whose place is out of the view always show. */
        const inside = (p: Point) => {
          const [x, y] = local(p), v = [x - eye[0], y - eye[1], -eye[2]] as const, [s, c] = [Math.sin(turn), Math.cos(turn)];
          const ahead = v[0] * s - v[1] * c, depth = ahead * sin - v[2] * cos;
          return Math.abs(v[0] * c + v[1] * s) < depth / 3 && Math.abs(ahead * cos + v[2] * sin) < depth / 3;
        };
        /** Whether the ray to the camera passes through a tower whose walls are `more` pixels farther out. */
        const behind = (p: Point, more: number) => towers.some(([, x, y, r]) => {
          const at = local(p), [a, b] = [corners(x, y, r)[0]!, corners(x, y, r)[2]!].map(local) as [[number, number], [number, number]];
          let [from, to] = [0, Math.min(1, (high + more) / eye[2])];
          for (const k of [0, 1] as const) {
            const [low, top] = [a[k] - more, b[k] + more], d = (eye[k] - at[k]) || 1e-9;
            const [t, u] = [(low - at[k]) / d, (top - at[k]) / d].sort((a, b) => a - b) as [number, number];
            from = Math.max(from, t); to = Math.min(to, u);
          }
          return from > 0 && to > from;
        });
        let wrong = 0, hidden = 0;
        // What lies on terrain is painted over instead.
        if (!exaggeration || exaggeration < 1 && !/flat|lying/.test(kind)) for (const [id, x, y] of spots) if (before.seen.has(id) && inside(toLngLat(x, y))) {
          const least = behind(toLngLat(x, y), 0);
          if ([-2, 2].some(more => behind(toLngLat(x, y), more) !== least)) continue;
          hidden += +least;
          wrong += +(after.seen.has(id) === least);
        }
        out.push({ name, kind, camera: JSON.stringify({ pitch: camera.pitch, bearing: camera.bearing, zoom: camera.zoom }), seen: [before.seen.size, after.seen.size], hidden, wrong, unlike,
          restored: again.pixels.every((v, k) => v === before.pixels[k]), images: show ? [before, after].map(s => url(s.pixels, side)) : [] });
      }
      core.free();
      executor.destroy();
    }
    return out;
  },

  /** The `terrain` of a style on a globe: close to the ground as on a flat map, and without heights as a globe without it. */
  async globeTerrain(show = false) {
    const names = ['land', 'edges', 'town', 'dots', 'disks'];
    /** Areas, roads and towers around a place, `step` degrees apart. */
    const doc = (projection: unknown, exaggeration: number, [lng, lat]: [number, number], step: number, only = names, photo = false, pattern = false) => {
      const at = Array.from({ length: 441 }, (_, i) => [i, lng + (i % 21 - 10) * step, Math.max(-89, Math.min(89, lat + (10 - Math.floor(i / 21)) * step * 0.8))] as const);
      const square = (x: number, y: number, size: number) => [[[x - size, y - size], [x + size, y - size], [x + size, y + size], [x - size, y + size], [x - size, y - size]]];
      const data = (list: (readonly [number, number, number])[], size: number, from: number) => ({ type: 'geojson', data: { type: 'FeatureCollection',
        features: list.map(([i, x, y]) => ({ type: 'Feature', id: from + i, properties: {}, geometry: size ? { type: 'Polygon', coordinates: square(x, y, size) } : { type: 'Point', coordinates: [x, y] } })) } });
      const layers = [{ id: 'land', type: 'fill', source: 'land', paint: { 'fill-color': ['match', ['%', ['id'], 3], 0, '#3060c0', 1, '#c0a030', '#208040'], 'fill-antialias': false } },
        { id: 'edges', type: 'line', source: 'land', paint: { 'line-color': '#fff', 'line-width': 3 } },
        { id: 'town', type: 'fill-extrusion', source: 'town', paint: { 'fill-extrusion-height': step * 20000, 'fill-extrusion-color': '#a04080', ...(pattern ? { 'fill-extrusion-pattern': 'dot' } : {}) } },
        { id: 'disks', type: 'circle', source: 'spots', filter: ['==', ['%', ['id'], 2], 0], paint: { 'circle-radius': 12, 'circle-color': '#000', 'circle-pitch-alignment': 'map', 'circle-pitch-scale': 'map' } },
        { id: 'dots', type: 'circle', source: 'spots', filter: ['==', ['%', ['id'], 2], 1], paint: { 'circle-radius': 6, 'circle-color': '#e02020' } }];
      return { version: 8, projection: { type: projection }, ...(exaggeration && { terrain: { source: 'hills', exaggeration } }),
        sources: { hills: source('hills', 'raster-dem', { tileSize: 256, maxzoom: 13 }), photo: source('photo', 'raster', { tileSize: 256 }), land: data(at, step * 0.35, 1000),
          town: data(at.filter(([i]) => i % 21 % 4 === 1 && i % 5 === 1), step * 0.12, 2000), spots: data(at.map(([i, x, y]) => [i, x + step * 0.2, y + step * 0.2]), 0, 3000) },
        layers: [{ id: 'sky', type: 'background', paint: { 'background-color': '#f4f0e0' } }, ...(photo ? [{ id: 'photo', type: 'raster', source: 'photo', paint: { 'raster-fade-duration': 0 } }] : []),
          ...layers.filter(l => only.includes(l.id))] };
    };
    const HALF = ['interpolate', ['linear'], ['zoom'], 2, 'vertical-perspective', 22, 'mercator'];
    const tokyo: [number, number] = [139.7, 35.6];
    const out = [];
    for (const [name, projection, exaggeration, other, otherExaggeration, center, step, photo, cameras] of [
      ['close', 'vertical-perspective', 3, 'mercator', 3, tokyo, 0.02, false, [{ zoom: 13, pitch: 55 }, { zoom: 13, pitch: 55, center: [139.703, 35.602] }, { zoom: 13.4, pitch: 40, bearing: 70 }, { zoom: 13, pitch: 0, bearing: 0 }]],
      ['close with patterns', 'vertical-perspective', 3, 'mercator', 3, tokyo, 0.02, false, [{ zoom: 13, pitch: 55 }, { zoom: 13.4, pitch: 40, bearing: 70 }]],
      ['close in a transition', HALF, 3, 'mercator', 3, tokyo, 0.02, false, [{ zoom: 13, pitch: 55 }, { zoom: 13, pitch: 30, bearing: -120 }]],
      ['level', 'vertical-perspective', 1e-9, 'vertical-perspective', 0, tokyo, 8, false, [{ zoom: 1, pitch: 0 }, { zoom: 2.4, pitch: 0, bearing: 30 }, { zoom: 5, pitch: 50 }, { zoom: 3, pitch: 40, center: [100, 72] }]],
      ['level in a transition', HALF, 1e-9, HALF, 0, tokyo, 8, false, [{ zoom: 2.6, pitch: 0 }, { zoom: 4.5, pitch: 45, bearing: 100 }]],
      ['a level photo', 'vertical-perspective', 1e-9, 'vertical-perspective', 0, tokyo, 8, true, [{ zoom: 1, pitch: 0 }, { zoom: 5, pitch: 50 }, { zoom: 2.4, center: [139, 80], pitch: 20 }]],
      ['high', 'vertical-perspective', 200, 'vertical-perspective', 0, tokyo, 4, false, [{ zoom: 4.6, pitch: 55 }, { zoom: 4.6, pitch: 55, center: [141, 35] }, { zoom: 2.5, pitch: 0 }, { zoom: 4, pitch: 45, center: [135, 66] }]],
      ['far away', 'vertical-perspective', 3, 'vertical-perspective', 0, tokyo, 8, false, [{ zoom: 0.5, pitch: 60 }]],
    ] as [string, unknown, number, unknown, number, [number, number], number, boolean, Partial<View>[]][]) {
      const views = cameras.map(camera => ({ ...view(), center, pixelRatio: 1, ...camera }));
      const only = photo ? [] : names, pattern = name.includes('patterns');
      const cores = [doc(projection, exaggeration, center, step, only, photo, pattern), doc(other, otherExaggeration, center, step, only, photo, pattern)].map(style => new Core(wasm, style, views[0]!));
      const executors = [await gpu(), await gpu()];
      for (const camera of views) {
        const shots = [];
        for (const [i, core] of cores.entries()) {
          const start = performance.now();
          const move = () => {
            core.setView(camera);
            core.supply().provide(answer(NONE));
            core.supply().provide(answer(NONE));
          };
          executors[i]!.change(core, move);
          const time = performance.now() - start;
          const pixels = await executors[i]!.pixels();
          const uploaded = executors[i]!.uploaded;
          const ids: string[] = [];
          let unlike = 0;
          for (let y = 4; y < 512; y += 8) for (let x = 4; x < 512; x += 8) {
            const at = (y * 512 + x) * 4;
            const hits = String(executors[i]!.hits(x + 0.5, y + 0.5)), top = Math.floor(Number(hits.split(',')[0]) / 1000);
            ids.push(hits);
            const is = (...color: number[]) => color.every((v, k) => pixels[at + k] === v);
            if (is(0xe0, 0x20, 0x20)) unlike += +(top !== 3);
            if (is(0, 0, 0, 255) && !photo) unlike += +(top !== 3);
            if (is(0x30, 0x60, 0xc0) || is(0xc0, 0xa0, 0x30) || is(0x20, 0x80, 0x40)) unlike += +(top !== 1);
            if (is(0xf4, 0xf0, 0xe0)) unlike += +(hits !== '');
          }
          executors[i]!.change(core, () => {});
          shots.push({ pixels, ids, unlike, uploaded, again: executors[i]!.uploaded, time: Math.round(time), skipped: JSON.stringify(executors[i]!.skipped), image: show ? url(pixels, 512) : '' });
        }
        const [got, right] = shots as [typeof shots[0], typeof shots[0]];
        let far = 0, covered = 0;
        for (let k = 0; k < got.pixels.length; k += 4) {
          far += +[0, 1, 2, 3].some(c => Math.abs(got.pixels[k + c]! - right.pixels[k + c]!) > 40);
          covered += +((got.pixels[k + 3]! > 0) !== (right.pixels[k + 3]! > 0));
        }
        out.push({ name, camera: JSON.stringify({ zoom: camera.zoom, pitch: camera.pitch, bearing: camera.bearing, center: camera.center }), far, covered, wrong: got.ids.filter((id, i) => id !== right.ids[i]).length,
          unlike: [got.unlike, right.unlike], uploaded: got.uploaded, again: got.again, time: [got.time, right.time], skipped: got.skipped, images: [got.image, right.image] });
      }
      cores.forEach(core => core.free());
      executors.forEach(executor => executor.destroy());
    }
    return out;
  },

  /** Tilted views of images and elevations. A source that begins at the zoom of the middle has no coarser tiles. */
  async distantTiles() {
    const doc = (type: string, lifted: boolean, minzoom: number) => ({ version: 8, ...(lifted && { terrain: { source: 'hills', exaggeration: 3 } }),
      sources: { hills: source('hills', 'raster-dem', { tileSize: 256, minzoom }), ground: source('ground', 'raster', { tileSize: 256, minzoom }) },
      layers: [{ id: 'sky', type: 'background', paint: { 'background-color': '#f0f' } }, { id: 'land', type, source: type === 'raster' ? 'ground' : 'hills',
        paint: type === 'color-relief' ? { 'color-relief-color': ['interpolate', ['linear'], ['elevation'], 0, '#208040', 800, '#f0e0c0'] } : {} }] });
    const out = [];
    for (const type of ['raster', 'hillshade', 'color-relief']) for (const lifted of [false, true]) {
      const cameras = [{ pitch: 60 }, { pitch: 60, bearing: 30, zoom: 12.4 }, { pitch: 0, bearing: 0, zoom: 12 }].map(c => ({ ...view(), ...c }));
      for (const camera of cameras) {
        const cores = [0, 13].map(minzoom => new Core(wasm, doc(type, lifted, minzoom), camera));
        const executors = [await gpu(), await gpu()];
        const shots = [];
        for (const [i, core] of cores.entries()) {
          const asked = new Set<string>();
          executors[i]!.change(core, () => {
            core.setView(camera);
            core.supply().provide(url => { asked.add(url); return answer(NONE)(url); });
          });
          shots.push({ asked, pixels: await executors[i]!.pixels() });
        }
        const [got, right] = shots as [typeof shots[0], typeof shots[0]];
        let far = 0;
        for (let i = 0; i < got.pixels.length; i += 4) far += +([0, 1, 2].some(k => Math.abs(got.pixels[i + k]! - right.pixels[i + k]!) > 16));
        out.push({ type, lifted, camera: JSON.stringify({ pitch: camera.pitch, bearing: camera.bearing }), far, asked: [got.asked.size, right.asked.size],
          coarser: [...got.asked].filter(url => url.split('/').at(-3) === '12').length });
        cores.forEach(core => core.free());
        executors.forEach(executor => executor.destroy());
      }
    }
    return out;
  },

  /** Buildings on a globe. Close to the ground it is flat, so the flat map shows what is right. */
  async globeBuildings(show = false) {
    const at = [139.76, 35.68] as const;
    const roofs = ['flat', 'gabled', 'hipped', 'pyramidal', 'dome', 'skillion', 'round', 'mansard', 'flat'];
    const city = (size: number, height: number) => ({ type: 'FeatureCollection', features: roofs.map((roof, i) => {
      const [x, y] = [at[0] + (i % 3 - 1) * size * 1.6, at[1] + (Math.floor(i / 3) - 1) * size * 1.3];
      const [a, b] = [size / 2, size / 2.5];
      const ring = [[x - a, y - b], [x + a, y - b], [x + a, y + b], [x - a, y + b], [x - a, y - b]];
      return { type: 'Feature', id: i + 1, properties: { roof, height: height * (1 + i % 4), base: i === 8 ? height : 0 },
        geometry: { type: 'Polygon', coordinates: [ring] } };
    }) });
    const style = (projection: unknown, size: number, height: number, light?: object, pattern = false) => ({ version: 8, projection: { type: projection }, ...(light ? { light } : {}),
      sources: { s: { type: 'geojson', data: city(size, height) } },
      layers: [{ id: 'sky', type: 'background', paint: { 'background-color': 'white' } },
        { id: 'b', type: 'fill-extrusion', source: 's', layout: { 'fill-extrusion-roof-shape': ['get', 'roof'] }, paint: {
          'fill-extrusion-color': ['match', ['%', ['id'], 3], 0, '#10a080', 1, '#d77f40', '#4060d0'], 'fill-extrusion-opacity': 0.8,
          'fill-extrusion-height': ['get', 'height'], 'fill-extrusion-base': ['get', 'base'], 'fill-extrusion-roof-height': height / 2,
          'fill-extrusion-ambient-occlusion-wall-intensity': 0.7, 'fill-extrusion-ambient-occlusion-wall-radius': height / 3,
          ...(pattern ? { 'fill-extrusion-pattern': ['match', ['%', ['id'], 3], 0, 'dot', 'mark'] } : {}),
        } }] });
    const base = { center: at as unknown as [number, number], width: 512, height: 512 };
    const shot = async (core: Core, executor: Executor, change: () => void) => {
      executor.change(core, change);
      const pixels = await executor.pixels();
      const ids = [];
      for (let y = 4; y < 512; y += 8) for (let x = 4; x < 512; x += 8) ids.push(executor.hits(x + 0.5, y + 0.5));
      const image = show ? url(pixels, 512) : '';
      return { pixels, ids, image, uploaded: executor.uploaded, skipped: JSON.stringify(executor.skipped) };
    };
    const states = [];
    const TRANSITION = ['interpolate', ['linear'], ['zoom'], 10, 'vertical-perspective', 22, 'mercator'];
    const map = { anchor: 'map', position: [1.2, 90, 50], color: '#ffe0c0', intensity: 0.6 };
    for (const [name, projection, light, pattern] of [['globe', 'vertical-perspective'], ['light', 'vertical-perspective', map], ['transition', TRANSITION, { ...map, anchor: 'viewport' }],
      ['pattern', 'vertical-perspective', map, true], ['pattern in a transition', TRANSITION, { ...map, anchor: 'viewport' }, true]] as [string, unknown, object?, boolean?][]) {
      const cameras = [{ pitch: 50, bearing: 0 }, { pitch: 60, bearing: 130 }, { pitch: 0, bearing: 0 }, { pitch: 30, bearing: -70, center: [at[0] + 0.0004, at[1] - 0.0003] as [number, number] }];
      const [round, flat] = [projection, 'mercator'].map(p => new Core(wasm, style(p, 0.0009, 25, light, pattern), { ...base, ...cameras[0]!, zoom: 16.3 }).supply());
      const [left, plain] = [await gpu(), await gpu()];
      for (const camera of cameras) {
        const move = (core: Core) => () => core.setView({ ...base, zoom: 16.3, ...camera });
        const right = await shot(flat!, plain, move(flat!));
        const got = await shot(round!, left, move(round!));
        const again = await shot(round!, left, () => {});
        const cpu = round!.render();
        let shown = 0, far = 0, cpuFar = 0;
        const cpuWrong = got.ids.filter((ids, i) => {
          const x = (i & 63) * 8 + 4.5, y = (i >> 6) * 8 + 4.5;
          return String(ids) !== String(cpu.hits.at(x, y));
        }).length;
        cpu.hits.free();
        for (let i = 0; i < got.pixels.length; i += 4) {
          const d = Math.max(...[0, 1, 2, 3].map(k => Math.abs(got.pixels[i + k]! - right.pixels[i + k]!)));
          if ([0, 1, 2, 3].some(k => Math.abs(got.pixels[i + k]! - cpu.bytes[i + k]!) > 8)) cpuFar++;
          if (Math.min(right.pixels[i]!, right.pixels[i + 1]!, right.pixels[i + 2]!) < 250) shown++;
          if (d > 6) far++;
        }
        const wrong = got.ids.filter((ids, i) => String(ids) !== String(right.ids[i])).length;
        states.push({ name, camera: JSON.stringify(camera), shown, far, wrong, cpuFar, cpuWrong, again: again.uploaded, skipped: got.skipped, images: [got.image, right.image] });
      }
      left.destroy();
      plain.destroy();
      round!.free();
      flat!.free();
    }
    // Towers that rise above the horizon: what shows is what is hit.
    const core = new Core(wasm, style('vertical-perspective', 9, 400000), { ...base, pitch: 0, zoom: 2 }).supply();
    const executor = await gpu();
    const low = [];
    for (const camera of [{ pitch: 0 }, { pitch: 50 }, { center: [at[0] + 60, 10] }, { center: [at[0] - 75, 20], pitch: 40 }, { center: [at[0] + 180, -35] }] as { pitch?: number; center?: [number, number] }[]) {
      const got = await shot(core, executor, () => core.setView({ ...base, zoom: 2, ...camera }));
      const cpu = core.render();
      let shown = 0, wrong = 0, cpuWrong = 0;
      got.ids.forEach((ids, i) => {
        const p = ((i >> 6) * 8 + 4) * 512 + (i & 63) * 8 + 4 << 2;
        const seen = Math.min(got.pixels[p]!, got.pixels[p + 1]!, got.pixels[p + 2]!) < 250 && got.pixels[p + 3]! > 0;
        const cpuSeen = Math.min(cpu.bytes[p]!, cpu.bytes[p + 1]!, cpu.bytes[p + 2]!) < 250 && cpu.bytes[p + 3]! > 0;
        cpuWrong += +(cpuSeen !== seen);
        shown += +seen;
        wrong += +(seen !== ids.length > 0);
      });
      cpu.hits.free();
      low.push({ camera: JSON.stringify(camera), shown, wrong, cpuWrong, uploaded: got.uploaded, image: got.image });
    }
    // One building changes, which the others do not notice.
    const [height, value] = ['fill-extrusion-height', ['case', ['==', ['id'], 5], 900000, ['get', 'height']]] as const;
    const whole = await shot(core, executor, () => core.setView({ ...base, zoom: 2, pitch: 50 }));
    const edited = await shot(core, executor, () => core.edit([{ type: 'paint', id: 'b', property: height, value }]));
    const doc = style('vertical-perspective', 9, 400000);
    Object.assign(doc.layers[1]!.paint, { [height]: value });
    const [fresh, other] = [new Core(wasm, doc, { ...base, zoom: 2, pitch: 50 }).supply(), await gpu()];
    const right = await shot(fresh, other, () => {});
    const count = (a: Uint8Array, b: Uint8Array) => a.reduce((n, v, i) => n + +(v !== b[i]), 0);
    const edit = { changed: count(edited.pixels, whole.pixels), differ: count(edited.pixels, right.pixels),
      wrong: edited.ids.filter((ids, i) => String(ids) !== String(right.ids[i])).length, uploaded: edited.uploaded, whole: right.uploaded };
    for (const each of [core, fresh]) each.free();
    for (const each of [executor, other]) each.destroy();
    return { states, low, edit };
  },

  /** Move one of many polygons on a globe, and then the globe. */
  async globeEdit(count: number, kind: 'fill' | 'line' | 'circle') {
    const shape = (id: number, dx = 0) => {
      const side = Math.ceil(Math.sqrt(count));
      const [x, y] = [(id % side) / side * 340 - 170 + dx, Math.floor(id / side) / side * 150 - 75];
      const [w, h] = [250 / side, 110 / side];
      const ring = [[x, y], [x + w, y], [x + w * 0.8, y + h], [x + w * 0.1, y + h * 0.7], [x, y]];
      return { type: 'Feature', id, properties: { kind: id % 3 }, geometry: kind === 'circle' ? { type: 'Point', coordinates: ring[0] } : { type: 'Polygon', coordinates: [ring] } };
    };
    const list = Array.from({ length: count }, (_, i) => shape(i));
    const doc = () => ({ version: 8, projection: { type: 'globe' }, sources: { data: { type: 'geojson', data: { type: 'FeatureCollection', features: list } } }, layers: [
      { id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } },
      { id: 'layer', type: kind, source: 'data', paint: { [`${kind}-color`]: by('#f00', '#00f'), ...(kind === 'line' && { 'line-width': 4 }) } }] });
    let camera: View = { ...view(), center: [10, 10], zoom: 1.5 };
    const core = new Core(wasm, doc(), camera);
    const executor = await gpu();
    const out: { name: string; uploaded: number; lost: number; missed: number; wrong: number }[] = [];
    const changed = Math.floor(count / 2) + Math.floor(Math.sqrt(count) / 2);
    for (const name of ['first', 'edit', 'edit again', 'a turn', 'a zoom'] as const) {
      executor.change(core, () => {
        if (name.startsWith('edit')) {
          list[changed] = shape(changed, name === 'edit' ? 3 : -4);
          core.edit([{ type: 'update-geojson', id: 'data', upsert: [list[changed]!], remove: [] }]);
        } else if (name !== 'first') core.setView(camera = { ...camera, ...(name === 'a turn' ? { center: [13, 7], bearing: 12 } : { zoom: 1.8 }) });
      });
      const { uploaded } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc(), camera);
      const frame = fresh.render();
      const cpu = premultiplied(frame.bytes);
      out.push({ name, uploaded, lost: lost(actual, cpu, 512), missed: lost(cpu, actual, 512), wrong: misses(executor, frame) });
      frame.hits.free();
      fresh.free();
    }
    core.free();
    executor.destroy();
    return out;
  },

  /** Two renderers follow the same steps in time, one on each side. */
  async animation(name: keyof typeof ANIMATIONS) {
    const [layers, sources, steps] = ANIMATIONS[name] as unknown as [{ id: string }[], object, (Step & { at: number; late?: boolean })[]];
    const doc = { ...labelStyle(points(1), {}, {}), sources, layers: [{ id: 'background', type: 'background', paint: { 'background-color': '#f8f4f0' } }, ...layers] };
    let camera = view();
    const cores = [0, 1].map(() => new Core(wasm, doc, camera).supply().provide(answer(NONE))) as [Core, Core];
    const executor = await gpu();
    const out: (Difference & { name: string; uploaded: number; moved: number; pending: boolean; skipped: string })[] = [];
    let last: Frame | undefined;
    for (const step of [{ at: 0 }, ...steps] as (Step & { at: number; late?: boolean })[]) {
      if (step.view) camera = { ...camera, ...step.view };
      for (const core of cores) {
        if (step.paint) core.edit([{ type: 'paint', id: layers.at(-1)!.id, property: step.paint[0], value: step.paint[1] ?? null }]);
        if (step.view) core.setView(camera);
        if (!step.late) core.supply().provide(answer(NONE));
      }
      executor.prepare(cores[0].gpuFrameAt(step.at));
      executor.present();
      const { uploaded, skipped, pending } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const frame = cores[1].renderAt(step.at);
      const moved = last ? difference(frame.bytes, executor, { bytes: last.bytes, hits: new Hits(wasm, 0) }, []).pixels : 0;
      last = { bytes: frame.bytes, hits: new Hits(wasm, 0) };
      out.push({ name: JSON.stringify(step), uploaded, ...difference(actual, executor, frame), moved, pending, skipped: JSON.stringify(skipped) });
    }
    cores.forEach(core => core.free());
    executor.destroy();
    return out;
  },

  async adapter() {
    const { vendor, architecture } = (await gpu()).info;
    return `${vendor} ${architecture}`;
  },

  async drag(count: number, sorted: boolean, layers: Layers) {
    const scene = features(count, layers);
    const core = new Core(wasm, style(scene, sorted, layers), view());
    const executor = await gpu();
    const steps: (Difference & { uploaded: number; stale: Difference; top: number[]; corner: number[] })[] = [];
    let last = scene.slice(0, -3);
    const show = async (parcels: Shape[], x = 330, y = 300) => {
      executor.prepare(core.gpuFrame());
      executor.present();
      const { uploaded } = executor;
      const now = await compare(executor, parcels, view(), layers);
      // A control: the previous scene must be told apart.
      steps.push({ ...now, uploaded, stale: await compare(executor, last, view(), layers), top: executor.hits(325, 295),
        corner: executor.hits(x, y) });
      last = parcels;
    };
    await show(scene);
    for (const [x, y] of [[340, 310], [355, 235], [270, 310], [330, 300]] as const) {
      const moved = middle(x, y, layers);
      core.edit([replace(moved)]);
      await show(all(scene, moved), x, y);
    }
    return steps;
  },

  /** A frame that was prepared but not shown must change neither pixels nor hits. */
  async delayed() {
    const scene = features(2000);
    const core = new Core(wasm, style(scene), view());
    const executor = await gpu();
    executor.prepare(core.gpuFrame());
    executor.present();
    // Nobody has asked for the hits of the shown frame when the edit comes.
    core.setView(view(37));
    executor.prepare(core.gpuFrame());
    executor.present();
    const before = middle(355, 235), after = middle(270, 310);
    core.edit([replace(before)]);
    executor.prepare(core.gpuFrame());
    const held = await compare(executor, scene, view(37));
    core.edit([replace(after)]);
    executor.prepare(core.gpuFrame());
    executor.present();
    return { held, shown: await compare(executor, all(scene, after), view(37)) };
  },

  async cancelAndReject() {
    const scene = features(2000);
    const core = new Core(wasm, style(scene), view());
    const executor = await gpu();
    const show = () => { executor.prepare(core.gpuFrame()); executor.present(); return executor.uploaded; };
    show();
    core.edit([replace(middle(355, 235))]);
    show();
    const kept = other(scene);
    core.edit([replace(kept)]);
    show();
    core.edit([replace(middle())]);
    show();
    const cancelled = await compare(executor, all(scene, kept), view());
    let message = '';
    try {
      core.edit([replace(middle(270, 310)), { type: 'paint', id: 'missing', property: 'fill-opacity', value: 1 }]);
    } catch (error) { message = String(error); }
    const uploaded = show();
    return { cancelled, rejected: await compare(executor, all(scene, kept), view()), message, uploaded };
  },

  /** Change the paint of fills with an outline, and drag a corner. */
  async outline(count: number) {
    const scene = features(count);
    // A hole, and a part apart from it.
    const ring = (x: number, y: number, r: number, turn = false) => {
      const points = [[x - r, y - r], [x + r, y - r * 0.8], [x + r, y + r], [x - r * 0.9, y + r], [x - r, y - r]].map(([x, y]) => toLngLat(x!, y!));
      return turn ? points.reverse() : points;
    };
    scene.push({ type: 'Feature', id: 4, properties: { key: 4 }, geometry: { type: 'MultiPolygon',
      coordinates: [[ring(110, 400, 60), ring(110, 400, 30, true)], [ring(430, 110, 40)]] } } as unknown as Shape);
    const doc = style(scene);
    const paint = doc.layers[1]!.paint as Record<string, unknown>;
    delete paint['fill-antialias'];
    let camera = view();
    const core = new Core(wasm, doc, camera);
    const executor = await gpu();
    const out: (Difference & { name: string; uploaded: number; outline: number })[] = [];
    const check = async (name: string) => {
      const { uploaded } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc, camera);
      const result = difference(actual, executor, fresh.render());
      fresh.free();
      // A control: how many pixels the outline changes.
      const plain = new Core(wasm, { ...doc, layers: doc.layers.map(l => l.type === 'fill' ? { ...l, paint: { ...l.paint, 'fill-antialias': false } } : l) }, camera);
      const without = difference(actual, executor, plain.render());
      plain.free();
      out.push({ name, uploaded, ...result, outline: without.pixels });
    };
    executor.change(core, () => {});
    await check('first');
    for (const [property, value] of [
      ['fill-antialias', false], ['fill-antialias', true], ['fill-opacity', 1], ['fill-outline-color', '#000'],
      ['fill-outline-color', ['match', ['id'], 1, '#fff', '#00f']], ['fill-opacity', 0.4], ['fill-outline-color', null],
      ['fill-color', '#377eb8'], ['fill-opacity', 1], ['fill-translate', [3.3, 1.7]], ['fill-opacity', 0.5],
    ] as const) {
      executor.change(core, () => core.edit([{ type: 'paint', id: 'parcels', property, value }]));
      if (value === null) delete paint[property];
      else paint[property] = value;
      await check(`${property} ${JSON.stringify(value)}`);
    }
    for (const [x, y] of [[340, 310], [355.4, 235.2], [330, 300]] as const) {
      executor.change(core, () => core.edit([replace(middle(x, y))]));
      (doc.sources.parcels.data as { features: Shape[] }).features = all(scene, middle(x, y));
      await check(`corner ${x} ${y}`);
    }
    for (const change of [{ center: [camera.center[0] + 0.001234, 0.0007] }, { zoom: 12.37 }, { zoom: 11.6, width: 400 }] as const) {
      camera = { ...camera, ...change } as View;
      executor.change(core, () => core.setView(camera));
      await check(JSON.stringify(change));
    }
    core.free();
    executor.destroy();
    return out;
  },

  /** Change dashed lines and the camera. */
  async dashes(count: number, cap: 'butt' | 'round' | 'square') {
    const scene = features(count, 'dash');
    const doc = style(scene, false, 'dash');
    const line = doc.layers.at(-1)! as unknown as { paint: Record<string, unknown>; layout: Record<string, unknown> };
    line.layout['line-cap'] = cap;
    let camera = view();
    const core = new Core(wasm, doc, camera);
    const executor = await gpu();
    const out: (Difference & { name: string; uploaded: number; dashes: number })[] = [];
    const check = async (name: string) => {
      const { uploaded } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc, camera);
      const result = difference(actual, executor, fresh.render());
      fresh.free();
      // A control: how many pixels the dashes change.
      const solid = new Core(wasm, { ...doc, layers: doc.layers.map(l => l.type === 'line' ? { ...l, paint: { ...l.paint, 'line-dasharray': null } } : l) }, camera);
      const without = difference(actual, executor, solid.render());
      solid.free();
      out.push({ name, uploaded, ...result, dashes: without.pixels });
    };
    executor.change(core, () => {});
    await check('first');
    for (const [property, value] of [
      ['line-dasharray', [1, 0.5, 3]], ['line-width', 9], ['line-offset', 4], ['line-gap-width', 5], ['line-gap-width', 0], ['line-offset', 0],
      ['line-blur', 2], ['line-blur', 0], ['line-width', ['match', ['id'], 1, 2, 2, 14, 6]], ['line-dasharray', [2, 0]],
      ['line-dasharray', null], ['line-dasharray', ['step', ['zoom'], ['literal', [4, 2]], 13, ['literal', [1, 1]]]],
      ['line-width', ['interpolate', ['linear'], ['zoom'], 12, 5, 13, 12]],
    ] as const) {
      executor.change(core, () => core.edit([{ type: 'paint', id: 'lines', property, value }]));
      line.paint[property] = value;
      await check(`${property} ${JSON.stringify(value)}`);
    }
    for (const zoom of [12.37, 13.1, 11.6]) {
      camera = { ...camera, zoom };
      executor.change(core, () => core.setView(camera));
      await check(`zoom ${zoom}`);
    }
    core.free();
    executor.destroy();
    return out;
  },

  async terrainBlocks() {
    const core = new Core(wasm, { version: 8, sources: {}, layers: [] }, view());
    const executor = await gpu();
    executor.setGroundLighting(1);
    const columns = 76, rows = 67;
    const [w, n] = toLngLat(-768, -768), [e, s] = toLngLat(1280, 1280);
    const elevations = Float32Array.from({ length: columns * rows }, (_, k) =>
      750 * Math.sin(k % columns) + (Math.floor(k / columns) === 40 ? 9500 : 0));
    core.setTerrain({ bounds: [w, s, e, n], columns, rows, elevations });
    const total = (columns - 1) * (rows - 1) * 6;
    const cases = [];
    for (const samples of [1, 4] as const) {
      executor.setSceneSamples(samples);
      for (const [pitch, bearing, pan] of [[0, 0, 0], [42, 27, 0], [60, 95, 280], [60, -135, 0], [0, 0, 2000]] as const) {
        core.setView({ ...view(pan), pitch, bearing });
        executor.prepare(core.gpuFrame());
        executor.present();
        const culled = await executor.pixels();
        // Replay the identical index buffer without culling. A repeat
        // frame contains only the header, so no payload needs to move.
        const frame = core.gpuFrame();
        const header = JSON.parse(new TextDecoder().decode(frame.bytes.subarray(4)));
        const grid = header.draws[0];
        const drawn = grid.pieces.reduce((sum: number, pair: number[]) => sum + pair[1]!, 0);
        grid.pieces = [[0, total]];
        const json = new TextEncoder().encode(JSON.stringify(header));
        const bytes = new Uint8Array(4 + json.length);
        new DataView(bytes.buffer).setUint32(0, json.length, true);
        bytes.set(json, 4);
        executor.prepare({ bytes, hits: frame.hits });
        executor.present();
        const all = await executor.pixels();
        let max = 0, alpha = 0;
        for (let i = 0; i < all.length; i++) {
          const delta = Math.abs(all[i]! - culled[i]!);
          if (i % 4 === 3) alpha = Math.max(alpha, delta);
          else max = Math.max(max, delta);
        }
        cases.push({ pitch, bearing, pan, samples, drawn, total, max, alpha });
      }
    }
    executor.destroy();
    core.free();
    return cases;
  },

  async residentGrid() {
    const [west, north] = toLngLat(0, 0), [east, south] = toLngLat(512, 512);
    const core = new Core(wasm, { version: 8, sources: {}, layers: [] }, view());
    const executor = await gpu();
    executor.setGroundLighting(1);
    const grid = (columns: number, rows: number, peak: number) => {
      const elevations = new Float32Array(columns * rows);
      elevations[Math.floor(elevations.length / 2)] = peak;
      core.setTerrain({ bounds: [west, south, east, north], columns, rows, elevations });
    };
    const states = [];
    for (const stage of ['first', 'pitch', 'turn', 'pan', 'zoom', 'edit', 'resize', 'clear', 'restore']) {
      if (stage === 'first' || stage === 'restore') grid(5, 3, 500);
      if (stage === 'pitch') core.setView({ ...view(), pitch: 40 });
      if (stage === 'turn') core.setView({ ...view(), pitch: 40, bearing: 33 });
      if (stage === 'pan') core.setView({ ...view(25), pitch: 40, bearing: 33 });
      if (stage === 'zoom') core.setView({ ...view(25), pitch: 40, bearing: 33, zoom: 12.25 });
      if (stage === 'edit') grid(5, 3, 1500);
      if (stage === 'resize') grid(3, 5, 1500);
      if (stage === 'clear') {
        core.setView(view());
        core.setTerrain();
      }
      executor.prepare(core.gpuFrame());
      executor.present();
      const pixels = await executor.pixels();
      states.push({ stage, uploaded: executor.uploaded, hash: pixels.reduce((a, b) => Math.imul(a, 31) + b | 0, 0) });
    }
    executor.destroy();
    core.free();
    return states;
  },

  async groundLighting(draped: boolean) {
    // One ridge. The west slope faces the light, the east slope faces away.
    const [west, north] = toLngLat(0, 0), [east, south] = toLngLat(512, 512);
    const core = new Core(wasm, { version: 8, sources: {
      road: { type: 'geojson', data: { type: 'Feature', id: 7, properties: {},
        geometry: { type: 'LineString', coordinates: [toLngLat(30, 256), toLngLat(482, 256)] } } },
    }, layers: [
      { id: 'sky', type: 'background', paint: { 'background-color': 'white' } },
      ...(draped ? [{ id: 'road', type: 'line', source: 'road',
        paint: { 'line-color': '#808080', 'line-width': 40 } }] : []),
    ] }, { ...view(), pitch: 25 });
    const executor = await gpu();
    core.setTerrain({ columns: 3, rows: 2, bounds: [west, south, east, north],
      elevations: new Float32Array([0, 2500, 0, 0, 2500, 0]) });
    executor.prepare(core.gpuFrame());
    executor.present();
    const sample = async () => {
      const pixels = await executor.pixels();
      const red = (x: number, y: number) => pixels[(y * 512 + x) * 4]!;
      return { ground: [128, 192, 256, 320, 384].map(x => red(x, 196)),
        east: red(320, 270), center: red(256, 256), passes: executor.groundPasses, hits: executor.hits(256, 256) };
    };
    const states = [await sample()];
    for (const mix of [1, 0.5, 0]) {
      executor.setGroundLighting(mix);
      executor.redraw();
      states.push(await sample());
    }
    const invalid = [-0.1, 1.01, NaN].every(value => {
      try { executor.setGroundLighting(value); } catch (e) { return e instanceof RangeError; }
      return false;
    });
    executor.destroy();
    core.free();
    return { states, invalid };
  },

  async tiltedMarks() {
    // Looking east, points east of the center are up the screen. The tower
    // covers one pin, even though its layer comes first in the style.
    const doc = labelStyle([label(11, 336, 160, 'Park'), label(12, 336, 336, 'Hidden')], {
      'text-allow-overlap': true, 'icon-allow-overlap': true,
    });
    const core = new Core(wasm, { ...doc, sources: { ...doc.sources,
      tower: { type: 'geojson', data: { type: 'Feature', id: 13, properties: {}, geometry: {
        type: 'Polygon', coordinates: [[[304,304],[368,304],[368,368],[304,368],[304,304]].map(([x,y]) => toLngLat(x!,y!))],
      } } },
    }, layers: [doc.layers[0],
      { id: 'tower', type: 'fill-extrusion', source: 'tower',
        paint: { 'fill-extrusion-color': '#0000ff', 'fill-extrusion-height': 600 } },
      { id: 'marks', type: 'circle', source: 'points',
        paint: { 'circle-color': '#ff0000', 'circle-radius': 14 } },
      doc.layers[2],
    ] }, view()).supply();
    const executor = await gpu();
    const [w,n] = toLngLat(0,0), [e,s] = toLngLat(512,512);
    const out = [];
    for (const stage of ['plane', 'turn', 'retina', 'paint', 'ridge', 'reset']) {
      const ratio = stage === 'plane' || stage === 'turn' ? 1 : 2;
      if (stage === 'plane' || stage === 'retina') core.setView({ ...view(), pitch: 45, bearing: 90, pixelRatio: ratio });
      if (stage === 'paint') core.edit([{ type: 'paint', id: 'marks', property: 'circle-color', value: '#00ff00' }]);
      if (['turn', 'ridge', 'reset'].includes(stage)) core.setTerrain({
        columns: 5, rows: 2, bounds: [w,s,e,n],
        elevations: new Float32Array([0,1,0,0,0,0,1,0,0,0]).map(v => stage === 'ridge' ? v * 5000 : 0),
      });
      executor.prepare(core.gpuFrame());
      executor.present();
      const rgba = await executor.pixels();
      const at = (x: number, y: number) => {
        const i = (512 * y * ratio + x) * ratio * 4;
        return { color: [...rgba.slice(i, i + 4)], hits: executor.hits(x + 0.5 / ratio, y + 0.5 / ratio) };
      };
      out.push({ stage, skipped: executor.skipped, pin: at(167,203), ring: at(177,203), tower: at(331,203), text: at(167,212) });
    }
    executor.destroy();
    core.free();
    return out;
  },

  async drape(composite = false, projected = false) {
    const area = (id: number, x: number, y: number, w: number, h: number) => ({
      type: 'Feature', id, properties: {}, geometry: { type: 'Polygon', coordinates: [[
        toLngLat(x,y), toLngLat(x+w,y), toLngLat(x+w,y+h), toLngLat(x,y+h), toLngLat(x,y)]] },
    });
    const source = (feature: object) => ({ type: 'geojson', data: feature });
    const core = new Core(wasm, { version: 8, sources: {
      park: source(area(1, 88, 118, 320, 116)),
      road: source({ type: 'Feature', id: 2, properties: {}, geometry: {
        type: 'LineString', coordinates: [toLngLat(90,176), toLngLat(405,176)] } }),
      tower: source(area(3, 292, 168, 64, 68)),
      ...(projected && { bridge: { type: 'geojson', heightMode: 'ground', data: {
        type: 'Feature', id: 4, properties: {}, geometry: { type: 'LineString',
          coordinates: [[...toLngLat(100, 256), 1000], [...toLngLat(240, 256), 1000]] },
      } } }),
    }, layers: [
      { id: 'sky', type: 'background', paint: { 'background-color': 'white' } },
      { id: 'park', type: 'fill', source: 'park', paint: { 'fill-color': '#00ff00' } },
      { id: 'road', type: 'line', source: 'road', paint: { 'line-color': '#ff0000', 'line-width': 14, 'line-layer-opacity': composite ? 0.5 : 1 } },
      { id: 'tower', type: 'fill-extrusion', source: 'tower',
        paint: { 'fill-extrusion-color': '#0000ff', 'fill-extrusion-height': 1000 } },
      ...(projected ? [{ id: 'bridge', type: 'line', source: 'bridge',
        paint: { 'line-color': '#00ffff', 'line-width': 10 } }] : []),
    ] }, view());
    const executor = await gpu();
    if (composite) executor.setSceneSamples(4);
    const [w,n] = toLngLat(0,0), [e,s] = toLngLat(512,512);
    const out = [];
    for (const stage of ['flat', 'tilt', 'slope', 'still', 'ridge', 'clear', 'paint', 'retina', 'reset']) {
      const ratio = stage === 'retina' ? 2 : 1;
      if (stage === 'paint') {
        // Skip the frame carrying the color change. Its successor has no writes.
        core.edit([{ type: 'paint', id: 'road', property: 'line-color', value: '#ff00ff' }]);
        executor.prepare(core.gpuFrame());
      }
      if (projected && stage !== 'reset') {
        core.setProjectedView(geographic, [w,s,e,n], { ...view(), pitch: stage === 'flat' ? 0 : 45, pixelRatio: ratio });
      } else if (stage === 'tilt' || stage === 'retina') core.setView({ ...view(), pitch: 45, pixelRatio: ratio });
      if (stage === 'slope' || stage === 'ridge') {
        const h = stage === 'ridge' ? 5000 : 0;
        core.setTerrain({ columns: 2, rows: 5, bounds: [w,s,e,n],
          elevations: new Float32Array([0,0,1200,1200,0,0,h,h,0,0]) });
      }
      // Level, but still a surface with a picture of the map.
      if (stage === 'clear') core.setTerrain({ columns: 2, rows: 2, bounds: [w,s,e,n], elevations: new Float32Array(4) });
      if (stage === 'reset') { core.setTerrain(); core.setView(view()); }
      executor.prepare(core.gpuFrame());
      executor.present();
      const rgba = await executor.pixels();
      const at = (x: number, y: number) => {
        const pos = (512 * y * ratio + x) * ratio * 4;
        return { color: [...rgba.slice(pos, pos + 4)], hits: executor.hits(x + 0.5 / ratio, y + 0.5 / ratio) };
      };
      out.push({ stage, passes: executor.groundPasses, road: at(150, 203), north: at(150, 176), park: at(150, 221),
        seam: at(256, 203), tower: at(320, 203), uploaded: executor.uploaded,
        bridge: at(150, 217), wall: at(320, 226), skipped: executor.skipped });
    }
    executor.destroy();
    core.free();
    return out;
  },

  async skippedWallColors(ao: boolean) {
    const property = ao ? 'fill-extrusion-ambient-occlusion-wall-intensity' : 'fill-extrusion-color';
    const before = ao ? 0.2 : '#cc8844', after = ao ? 0.9 : '#44cc88';
    const camera = { ...view(), pitch: 48 };
    const features = Array.from({ length: 64 }, (_, id) => {
      const x = 16 + id % 8 * 29, y = 16 + Math.floor(id / 8) * 29;
      const ring = [toLngLat(x, y), toLngLat(x + 18, y), toLngLat(x + 18, y + 16), toLngLat(x, y + 16)];
      return { type: 'Feature', id, properties: {}, geometry: { type: 'Polygon', coordinates: [[...ring, ring[0]]] } };
    });
    const scene = (value: number | string) => ({
      version: 8,
      sources: { city: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
      layers: [{ id: 'blocks', type: 'fill-extrusion', source: 'city', paint: {
        // Leave the six roof rows between consecutive walls unchanged
        // so the uploader keeps separate ranges for the scatter pass.
        'fill-extrusion-height': 360, 'fill-extrusion-color': '#cc8844', 'fill-extrusion-roof-color': '#cc8844',
        'fill-extrusion-ambient-occlusion-wall-radius': 180, [property]: value,
      } }],
    });
    const live = await gpu(), fresh = await gpu();
    const core = new Core(wasm, scene(before), camera), reference = new Core(wasm, scene(after), camera);
    live.prepare(core.gpuFrame());
    live.present();
    const initial = await live.pixels();
    core.edit([{ type: 'paint', id: 'blocks', property, value: after }]);
    const frame = core.gpuFrame();
    const length = new DataView(frame.bytes.buffer, frame.bytes.byteOffset).getUint32(0, true);
    const { writes } = JSON.parse(new TextDecoder().decode(frame.bytes.subarray(4, 4 + length)));
    live.prepare(frame);
    live.prepare(core.gpuFrame());
    live.present();
    fresh.prepare(reference.gpuFrame());
    fresh.present();
    const [actual, expected] = await Promise.all([live.pixels(), fresh.pixels()]);
    const changed = actual.some((v, i) => v !== initial[i]);
    const equal = actual.every((v, i) => v === expected[i]);
    core.free();
    reference.free();
    live.destroy();
    fresh.destroy();
    return { changed, equal, uploaded: writes.length > 0, scattered: writes.some((w: { scatterEnd?: number }) => w.scatterEnd !== undefined) };
  },

  async effectEdits() {
    const tower = (id: number, x: number, height: number) => ({
      type: 'Feature', id, properties: { height }, geometry: { type: 'Polygon', coordinates: [[
        toLngLat(x, 112), toLngLat(x + 54, 112), toLngLat(x + 54, 184), toLngLat(x, 184), toLngLat(x, 112),
      ]] },
    });
    const features = [tower(1, 96, 600), tower(2, 182, 500)];
    const style = {
      version: 8, light: { position: [1, 270, 55], 'shadow-intensity': 0.75 },
      sources: { city: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
      layers: [
        { id: 'sky', type: 'background', paint: { 'background-color': 'white' } },
        { id: 'homes', type: 'fill-extrusion', source: 'city', paint: {
          'fill-extrusion-color': '#456', 'fill-extrusion-height': ['get', 'height'],
          'fill-extrusion-ambient-occlusion-ground-radius': 400,
          'fill-extrusion-ambient-occlusion-ground-intensity': 0.6,
        } },
      ],
    };
    const live = await gpu(), fresh = await gpu();
    const core = new Core(wasm, style, view());
    const states = [];
    for (const [stage, x, height, pitch, bearing] of [
      ['first', 96, 600, 32, 0], ['grow', 96, 900, 32, 0], ['shrink', 96, 240, 32, 0],
      ['tilt', 96, 240, 45, 0], ['still', 96, 240, 45, 0], ['skip', 108, 650, 45, 0], ['turn', 108, 650, 45, 24],
      ['flat', 108, 650, 0, 24], ['zero', 108, 0, 0, 24], ['back', 96, 600, 32, 0],
    ] as const) {
      const camera = { ...view(), pitch, bearing };
      core.setView(camera);
      features[0] = tower(1, x, height);
      core.edit([{ type: 'update-geojson', id: 'city', upsert: [features[0]], remove: [] }]);
      if (stage === 'skip') live.prepare(core.gpuFrame());
      live.prepare(core.gpuFrame());
      live.present();
      const reference = new Core(wasm, style, camera);
      fresh.reset();
      fresh.prepare(reference.gpuFrame());
      fresh.present();
      const [a, b] = await Promise.all([live.pixels(), fresh.pixels()]);
      const equal = a.every((v, i) => v === b[i]);
      const hits = [120, 160, 210].every(x => live.hits(x, 140).join() === fresh.hits(x, 140).join());
      states.push({ stage, equal, hits, passes: live.effectPasses, restores: live.effectRestores });
      reference.free();
    }
    core.free();
    live.destroy();
    fresh.destroy();
    return states;
  },

  async buildingPan(ao = false) {
    const style = { version: 8, sources: { city: { type: 'geojson', data: polygon() } }, layers: [
      { id: 'tower', type: 'fill-extrusion', source: 'city',
        paint: { 'fill-extrusion-height': 900, 'fill-extrusion-color': '#f00',
          ...(ao && { 'fill-extrusion-ambient-occlusion-wall-radius': 100, 'fill-extrusion-ambient-occlusion-wall-intensity': 0.75 }) } },
    ] };
    const camera = (dx: number, dy: number) => ({
      ...view(), center: toLngLat(256 + dx, 256 + dy), pitch: 38, bearing: 21, pixelRatio: 1.5,
    });
    const core = new Core(wasm, style, camera(0, 0));
    const live = await gpu();
    const fresh = await gpu();
    const results = [];
    for (const samples of [1, 4] as const) {
      live.setSceneSamples(samples);
      fresh.setSceneSamples(samples);
      for (const v of [camera(0, 0), camera(96.5, 0), camera(96.5, -80), camera(0, 0)]) {
        core.setView(v);
        live.prepare(core.gpuFrame());
        live.present();
        const reference = new Core(wasm, style, v);
        fresh.reset();
        fresh.prepare(reference.gpuFrame());
        fresh.present();
        // Start both readbacks before the browser presents either canvas.
        const [a, b] = await Promise.all([live.pixels(), fresh.pixels()]);
        let probes = 0, mismatches = 0;
        for (let y = 8; y < 512; y += 16) for (let x = 8; x < 512; x += 16) {
          const hits = live.hits(x, y);
          if (hits.length) probes++;
          if (hits.join() !== fresh.hits(x, y).join()) mismatches++;
        }
        results.push({ uploaded: live.uploaded, equal: a.every((v, i) => v === b[i]), probes, mismatches,
          center: live.hits(256, 256), red: a[4 * (384 * 768 + 384)] });
        reference.free();
      }
    }
    live.destroy();
    fresh.destroy();
    core.free();
    return results;
  },

  async ridge() {
    const features = [1, 2].map(id => ({ type: 'Feature', id, properties: {},
      geometry: { type: 'Polygon', coordinates: [[toLngLat(160,178), toLngLat(280,178),
        toLngLat(280,260), toLngLat(160,260), toLngLat(160,178)]] } }));
    const layer = (id: number, color: string, height: number) => ({
      id: String(id), type: 'fill-extrusion', source: 'city', filter: ['==', ['id'], id],
      paint: { 'fill-extrusion-height': height, 'fill-extrusion-opacity': 0.5, 'fill-extrusion-color': color },
    });
    const core = new Core(wasm, { version: 8, sources: { city: { type: 'geojson',
      data: { type: 'FeatureCollection', features } } }, layers: [
        { id: 'sky', type: 'background', paint: { 'background-color': 'white' } },
        layer(1, '#f00', 1000), layer(2, '#00f', 400)] }, view());
    const executor = await gpu();
    const [west, north] = toLngLat(0,0), [east, south] = toLngLat(512,512);
    const out = [];
    for (const stage of ['flat', 'pitch', 'ridge', 'repeat', 'lower', 'clear', 'swap']) {
      executor.change(core, () => {
        if (stage === 'pitch') core.setView({ ...view(), pitch: 45 });
        if (stage === 'ridge' || stage === 'lower') {
          const h = stage === 'ridge' ? 4100 : 0;
          core.setTerrain({ columns: 2, rows: 5, bounds: [west, south, east, north],
            elevations: new Float32Array([0,0, 0,0, 0,0, h,h, 0,0]) });
        }
        if (stage === 'clear') core.setTerrain();
        if (stage === 'swap') core.edit([{ type: 'paint', id: '1', property: 'fill-extrusion-height', value: 100 }]);
      });
      const rgba = await executor.pixels();
      const at = (x: number, y: number) => {
        const pos = (512 * y + x) * 4;
        return { color: [...rgba.slice(pos, pos + 4)], hits: executor.hits(x+0.5, y+0.5) };
      };
      out.push({ stage, overlap: at(230,200), south: at(230,254), uploaded: executor.uploaded });
    }
    executor.destroy();
    core.free();
    return out;
  },

  async sharedGroundMask() {
    const points = [[90,110],[190,110],[190,210],[90,210],[90,110]].map(([x,y]) => toLngLat(x!,y!));
    const layer = (id: string, ao: number, radius: number) => ({
      id, type: 'fill-extrusion', source: 's', paint: {
        'fill-extrusion-height': 800, 'fill-extrusion-ambient-occlusion-ground-intensity': ao,
        'fill-extrusion-ambient-occlusion-ground-radius': radius,
      },
    });
    const core = new Core(wasm, { version: 8, sources: { s: { type: 'geojson',
      data: { type: 'Feature', properties: {}, geometry: { type: 'Polygon', coordinates: [points] } } } },
      layers: [{ id: 'sky', type: 'background', paint: { 'background-color': 'white' } },
        layer('short', 0.9, 300), layer('long', 0.35, 650)] }, view());
    const e = await gpu();
    const frames = [];
    for (const [short, long] of [[0.9,0.35], [0.9,0], [0,0.35]]) {
      e.change(core, () => core.edit(['short','long'].map(id => ({ type: 'paint', id,
        property: 'fill-extrusion-ambient-occlusion-ground-intensity', value: id === 'short' ? short : long }))));
      const pixels = await e.pixels();
      frames.push([194, 213].map(x => pixels[(160 * 512 + x) * 4]!));
    }
    e.destroy();
    core.free();
    return frames;
  },

  async roofShadows() {
    const block = (id: number, left: number, right: number, h: number) => ({
      type: 'Feature', id, properties: { h }, geometry: { type: 'Polygon', coordinates: [[
        toLngLat(left, 120), toLngLat(right, 120), toLngLat(right, 200),
        toLngLat(left, 200), toLngLat(left, 120),
      ]] },
    });
    const core = new Core(wasm, { version: 8, state: { darkness: { default: 0 } },
      light: { position: [1, 270, 45], 'shadow-intensity': ['global-state', 'darkness'],
        intensity: 0.7, 'ambient-intensity': 0.3 },
      sources: { s: { type: 'geojson', data: { type: 'FeatureCollection',
        features: [block(1, 90, 150, 1000), block(2, 160, 242, 100)] } } },
      layers: [{ type: 'fill-extrusion', id: 'b', source: 's', paint: {
        'fill-extrusion-height': ['get', 'h'], 'fill-extrusion-color': '#eeeeee',
      } }],
    }, view());
    const executor = await gpu();
    const out = [];
    for (const [darkness, height] of [[0], [1], [1], [1, 100], [1, 1000], [0]] as const) {
      executor.change(core, () => {
        core.setGlobalState({ darkness });
        if (height) core.edit([{ type: 'update-geojson', id: 's', upsert: [block(1, 90, 150, height)], remove: [] }]);
      });
      const rgba = await executor.pixels();
      const cpu = core.render();
      const colors = (bytes: Uint8Array | Uint8ClampedArray) =>
        [120, 175, 226].map(x => bytes[(160 * 512 + x) * 4]!);
      out.push({ gpu: colors(rgba), cpu: colors(cpu.bytes), hits: executor.hits(175, 160) });
      cpu.hits.free();
    }
    executor.destroy();
    core.free();
    return out;
  },

  /** Towers next to lower roofs on a tilted map, in the middle and beyond what shows from above. */
  async tiltedRoofShadows() {
    const rows = [160, -150], pitch = 55;
    const block = (id: number, left: number, right: number, y: number, h: number) => ({
      type: 'Feature', id, properties: { h }, geometry: { type: 'Polygon', coordinates: [[
        toLngLat(left, y - 40), toLngLat(right, y - 40), toLngLat(right, y + 40), toLngLat(left, y + 40), toLngLat(left, y - 40),
      ]] },
    });
    const features = rows.flatMap((y, i) => [block(10 * i + 1, 90, 150, y, 1000), block(10 * i + 2, 160, 242, y, 100)]);
    const core = new Core(wasm, { version: 8, state: { darkness: { default: 0 } },
      light: { position: [1, 270, 45], 'shadow-intensity': ['global-state', 'darkness'], intensity: 0.7, 'ambient-intensity': 0.3 },
      sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
      layers: [{ type: 'fill-extrusion', id: 'b', source: 's', paint: { 'fill-extrusion-height': ['get', 'h'], 'fill-extrusion-color': '#eeeeee' } }],
    }, { ...view(), pitch }).supply();
    const executor = await gpu();
    const [sin, cos] = [Math.sin(pitch * Math.PI / 180), Math.cos(pitch * Math.PI / 180)];
    // Where a point of a low roof shows. A pixel is about 19.1 m.
    const on = (x: number, y: number, ratio: number) => {
      const [dx, dy, h, focal] = [x - 256, y - 256, 100 / 19.1, 1.5 * 512];
      const w = 1 - (dy * sin + h * cos) / focal;
      return [256 + dx / w, 256 + (dy * cos - h * sin) / w].map(v => Math.round(v * ratio)) as [number, number];
    };
    const frames = [];
    for (const [darkness, ratio] of [[0, 1], [1, 1], [1, 2]] as const) {
      executor.change(core, () => {
        core.setView({ ...view(), pitch, pixelRatio: ratio });
        core.setGlobalState({ darkness });
      });
      const rgba = await executor.pixels();
      frames.push(rows.map(y => [175, 226].map(x => {
        const [px, py] = on(x, y, ratio);
        return { color: rgba[(py * 512 * ratio + px) * 4]!, hits: executor.hits(px / ratio, py / ratio) };
      })));
    }
    executor.destroy();
    core.free();
    return frames;
  },

  async roofStyles() {
    // One block inside one tile. At z12 near the equator, 19.1 m is about a pixel.
    // A square has a zero-length hip ridge, identical to a pyramid.
    const polygon = { type: 'Polygon', coordinates: [[toLngLat(90, 110), toLngLat(190, 110),
      toLngLat(190, 220), toLngLat(90, 220), toLngLat(90, 110)]] };
    const core = new Core(wasm, { version: 8,
      state: { darkness: { default: 0 }, sunPosition: { default: [1, 270, 45] },
        skyTint: { default: '#ffffff' }, ambient: { default: 0.5 }, direct: { default: 0.5 } },
      light: { position: ['global-state', 'sunPosition'], 'shadow-intensity': ['global-state', 'darkness'],
        intensity: ['global-state', 'direct'], 'ambient-color': ['global-state', 'skyTint'],
        'ambient-intensity': ['global-state', 'ambient'] },
      sources: { s: { type: 'geojson', data: { type: 'Feature', id: 42, properties: {}, geometry: polygon } } },
      layers: [
        { id: 'sky', type: 'background', paint: { 'background-color': 'white' } },
        { id: 'b', type: 'fill-extrusion', source: 's', paint: {
          'fill-extrusion-color': '#10a080', 'fill-extrusion-height': 800,
          'fill-extrusion-roof-color': '#d77f40', 'fill-extrusion-roof-height': 430,
          'fill-extrusion-ambient-occlusion-wall-radius': 300,
          'fill-extrusion-ambient-occlusion-ground-radius': 300,
        } },
      ] }, view());
    const executor = await gpu();
    const edit = (property: string, value: unknown, type = 'paint') =>
      core.edit([{ type, id: 'b', property: 'fill-extrusion-' + property, value }]);
    const probes: { stage: string; hash: number; near: number; far: number; west: number; corner: number[]; center: number[]; east: number[]; rise: number[]; shades: number; bytes: number }[] = [];
    const capture = async (stage: string, change: () => void) => {
      executor.change(core, change);
      const pixels = await executor.pixels();
      const at = (x: number, y: number) => pixels[(y * 512 + x) * 4]!;
      let hash = 0;
      for (const v of pixels) hash = Math.imul(hash ^ v, 16777619);
      // Sample well inside the footprint across both possible ridge directions.
      const shades = (dx: number, dy: number) => new Set(Array.from({ length: 73 }, (_, i) =>
        at(135 + dx * (i - 36), 156 + dy * (i - 36)))).size;
      probes.push({ stage, hash, shades: Math.max(shades(1, 0), shades(0, 1)), near: at(194, 160), far: at(213, 160), west: at(70, 160),
        corner: executor.hits(84, 104), center: executor.hits(140, 160), east: executor.hits(213, 160),
        rise: [at(112, 150), at(166, 150)], bytes: executor.uploaded });
    };
    await capture('flat', () => {});
    await capture('shadow', () => core.setGlobalState({ darkness: 0.6 }));
    await capture('repeat', () => {});
    await capture('contact', () => {
      core.setGlobalState({ darkness: 0 });
      edit('ambient-occlusion-ground-intensity', 0.8);
    });
    await capture('weaker', () => edit('ambient-occlusion-ground-intensity', 0.4));
    await capture('wider', () => edit('ambient-occlusion-ground-radius', 650));
    await capture('clear', () => edit('ambient-occlusion-ground-intensity', 0));
    await capture('corners', () => edit('rounded-corner-distance', 650, 'layout'));
    for (const shape of ['skillion', 'gabled', 'hipped', 'half_hipped', 'pyramidal', 'mansard', 'gambrel', 'saltbox', 'round', 'dome']) {
      await capture(shape, () => {
        // Align curved roofs across the west light so the sampled ramp
        // spans the lit and shaded sides even for a square footprint.
        if (shape === 'round' || shape === 'dome') edit('roof-direction', 90, 'layout');
        edit('roof-shape', shape, 'layout');
      });
    }
    await capture('gableAgain', () => {
      edit('rounded-corner-distance', 0, 'layout');
      edit('roof-direction', null, 'layout');
      edit('roof-shape', 'gabled', 'layout');
    });
    await capture('rotated', () => edit('roof-direction', 37, 'layout'));
    await capture('noRise', () => edit('roof-height', 0));
    await capture('pitch', () => core.setView({ ...view(), pitch: 45 }));
    await capture('wall', () => edit('ambient-occlusion-wall-intensity', 1));
    await capture('wallHalf', () => edit('ambient-occlusion-wall-intensity', 0.5));
    await capture('wallAgain', () => edit('ambient-occlusion-wall-intensity', 1));
    await capture('wallOff', () => edit('ambient-occlusion-wall-intensity', 0));
    await capture('wallOn', () => edit('ambient-occlusion-wall-intensity', 1));
    await capture('wallNarrow', () => edit('ambient-occlusion-wall-radius', 100));
    await capture('wallZeroRadius', () => edit('ambient-occlusion-wall-radius', 0));
    await capture('wallRestored', () => edit('ambient-occlusion-wall-radius', 300));
    await capture('draped', () => core.setGlobalState({ darkness: 0.6 }));
    await capture('noShadow', () => core.setGlobalState({ darkness: 0 }));
    await capture('hidden', () => edit('opacity', ['case', ['==', ['id'], 42], 0, 1]));
    await capture('shown', () => edit('opacity', ['case', ['==', ['id'], 42], 1, 0]));
    await capture('eastLight', () => {
      core.setView(view());
      core.setGlobalState({ darkness: 0.6, sunPosition: [1, 90, 45] });
    });
    await capture('ambient', () => core.setGlobalState({ direct: 0, ambient: 1, darkness: 0.6 }));
    await capture('tinted', () => core.setGlobalState({ direct: 0, ambient: 1, skyTint: '#00ffff' }));
    executor.destroy();
    core.free();
    return probes;
  },

  async sceneSamples() {
    const polygon = (id: number, xy: number[][]) => ({ type: 'Feature', id, properties: {}, geometry: {
      type: 'Polygon', coordinates: [[...xy, xy[0]!].map(([x, y]) => toLngLat(x!, y!))],
    } });
    const data = { type: 'FeatureCollection', features: [
      polygon(1, [[78, 108], [412, 177], [153, 412]]),
      polygon(2, [[15, 15], [497, 15], [497, 497], [15, 497]]),
    ] };
    const layer = (id: string, height: number, color: string) => ({
      type: 'fill-extrusion', id, source: 's', filter: ['==', ['id'], 1],
      // Only the higher layer has wall AO in the shared depth prepass.
      paint: { 'fill-extrusion-height': height, 'fill-extrusion-color': color, 'fill-extrusion-opacity': 0.5,
        'fill-extrusion-ambient-occlusion-wall-radius': 20,
        'fill-extrusion-ambient-occlusion-wall-intensity': id === 'high' ? 0.6 : 0 },
    });
    // Use white ambient light to isolate one blend of the lit red roof over white.
    const core = new Core(wasm, { version: 8, light: { intensity: 0 }, sources: { s: { type: 'geojson', data } }, layers: [
      { id: 'sky', type: 'background', paint: { 'background-color': '#000' } },
      { id: 'land', type: 'fill', source: 's', filter: ['==', ['id'], 2], paint: { 'fill-color': '#fff' } },
      layer('high', 100, '#f00'),
      // A transparent 2D layer forces a pass boundary without changing the expected color.
      { id: 'between', type: 'background', layout: { visibility: 'none' }, paint: { 'background-color': 'transparent' } },
      layer('low', 40, '#00f'),
    ] }, view());
    const e = await gpu();
    const out = [];
    for (const [pitch, ratio, split] of [[0, 1, false], [0, 1, true], [0, 1, false], [36, 1, false], [36, 2, false], [0, 1, false]] as const) {
      e.change(core, () => {
        core.edit([{ type: 'layout', id: 'between', property: 'visibility', value: split ? 'visible' : 'none' }]);
        core.setView({ ...view(), pitch, pixelRatio: ratio });
      });
      const states = [];
      for (const samples of [1, 4, 1] as const) {
        e.setSceneSamples(samples);
        e.redraw();
        const pixels = await e.pixels();
        const w = 512 * ratio;
        const center = 4 * (w * 216 + 203) * ratio;
        let partial = 0, hash = 0;
        for (let y = 100 * ratio; y < 360 * ratio; y++) {
          for (let x = 80 * ratio; x < 395 * ratio; x++) {
            const i = 4 * (w * y + x);
            const g = pixels[i + 1]!;
            if (g > 135 && g < 250 && pixels[i]! > 245) partial++;
            hash = Math.imul(hash ^ g, 16777619);
          }
        }
        states.push({ partial, hash, ground: e.groundPasses, hits: e.hits(203, 216), color: [...pixels.slice(center, center + 4)] });
      }
      out.push({ pitch, ratio, split, states });
    }
    e.destroy();
    core.free();
    return out;
  },

  async buildings() {
    const rect = (l: number, t: number, r: number, b: number) =>
      [toLngLat(l,t), toLngLat(r,t), toLngLat(r,b), toLngLat(l,b), toLngLat(l,t)];
    const building = (id: number, height: number, base: number, color: string, ...coordinates: ReturnType<typeof rect>[]) =>
      ({ type: 'Feature', id, properties: { height, base, color }, geometry: { type: 'Polygon', coordinates } });
    // The tall, red roof must win against the blue one despite coming first.
    const red = building(1, 3000, 0, '#f00', rect(100, 200, 200, 300));
    const blue = building(2, 500, 0, '#00f', rect(100, 200, 200, 300));
    const block = (base: number) => building(3, 3000, base, '#0f0', rect(348, 190, 440, 310), rect(370, 215, 420, 290).reverse());
    const doc = { version: 8, sources: { parcels: { type: 'geojson', data: { type: 'FeatureCollection', features: [red, blue, block(0)] } } },
      layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#fff' } },
        { id: 'buildings', type: 'fill-extrusion', source: 'parcels', paint: {
          'fill-extrusion-color': ['get', 'color'], 'fill-extrusion-opacity': 0.5,
          'fill-extrusion-height': ['get', 'height'], 'fill-extrusion-base': ['get', 'base'],
        } }] };
    const core = new Core(wasm, doc, view());
    const executor = await gpu();
    const out = [];
    for (const stage of ['start', 'still', 'raised', 'shorter', 'hid', 'restore']) {
      executor.change(core, () => {
        if (stage === 'raised' || stage === 'shorter') {
          const feature = stage === 'raised' ? block(2400) : building(1, 120, 0, '#f00', rect(100, 200, 200, 300));
          core.edit([{ type: 'update-geojson', id: 'parcels', upsert: [feature], remove: [] }]);
        }
        if (stage === 'hid' || stage === 'restore') core.edit([{ type: 'paint', id: 'buildings', property: 'fill-extrusion-opacity', value: stage === 'hid' ? 0 : 0.5 }]);
      });
      const rgba = await executor.pixels();
      const at = (x: number, y: number) => {
        const offset = (512 * y + x) * 4;
        return { color: [...rgba.slice(offset, offset + 4)], hits: executor.hits(x + 0.5, y + 0.5) };
      };
      // The same Wasm instance can switch back to orthographic rendering
      // between GPU frames. Check roof lighting and order after each edit.
      const cpu = core.render();
      const offset = (512 * 250 + 140) * 4;
      const cpuRoof = [...cpu.bytes.slice(offset, offset + 3)];
      const cpuHits = [140, 385, 352, 410].map(x => cpu.hits.at(x + 0.5, 250.5));
      cpu.hits.free();
      out.push({ stage, cpuRoof, cpuHits, uploaded: executor.uploaded, overlap: at(140, 250), roof: at(385, 250), wall: at(352, 250),
        hole: at(410, 250), seam: at(385, 256), outer: at(470, 250) });
    }
    executor.destroy();
    core.free();
    return out;
  },

  /** Buildings with patterns through edits and cameras, next to the CPU, a new core and the same view on level terrain. */
  async patternedBuildings(show = false) {
    const block = (id: number, x: number, y: number, w: number, h: number, properties: object, hole = false) => {
      const ring = ([x, y, w, h]: number[]) => [[x!, y!], [x! + w!, y!], [x! + w!, y! + h!], [x!, y! + h!], [x!, y!]].map(([x, y]) => toLngLat(x!, y!));
      return { type: 'Feature', id, properties, geometry: { type: 'Polygon',
        coordinates: [ring([x, y, w, h]), ...(hole ? [ring([x + w / 4, y + h / 4, w / 2, h / 2]).reverse()] : [])] } };
    };
    // The tiles of this view meet in its middle.
    const features = [
      block(1, 60, 60, 110, 90, { image: 'dot', height: 900, base: 0 }), block(2, 330, 70, 100, 100, { image: 'dot', height: 1500, base: 500 }),
      block(3, 190, 200, 140, 120, { image: 'dot', height: 700, base: 0 }, true), block(4, 70, 340, 110, 100, { image: 'dot', height: 800, base: 0, roof: 'gabled' }),
      block(5, 340, 360, 100, 100, { image: 'dot', height: 900, base: 0, roof: 'dome' }), block(6, 220, 400, 60, 60, { image: 'nothing', height: 900, base: 0 }),
      // Whole in the buffers of two tiles.
      block(7, 245, 90, 21, 50, { image: 'dot', height: 1100, base: 0 }),
    ];
    const doc = { version: 8, light: { anchor: 'map', color: '#fff4e0', intensity: 0.4, position: [1.15, 210, 40] },
      sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features } },
        land: { type: 'geojson', data: block(0, -2000, -3000, 5000, 5000, {}) } },
      layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#eee' } },
        // The ground of a host has a color of its own.
        { id: 'land', type: 'fill', source: 'land', paint: { 'fill-color': '#eee', 'fill-antialias': false } },
        { id: 'b', type: 'fill-extrusion', source: 's',
          layout: { 'fill-extrusion-roof-shape': ['coalesce', ['get', 'roof'], 'flat'] } as Record<string, unknown>, paint: {
          'fill-extrusion-pattern': ['get', 'image'], 'fill-extrusion-height': ['get', 'height'], 'fill-extrusion-base': ['get', 'base'],
          'fill-extrusion-color': '#00f', 'fill-extrusion-vertical-gradient': false } as Record<string, unknown> }] };
    type Step = [string, { view?: Partial<View>; paint?: [string, unknown]; feature?: typeof features[0]; skip?: boolean; light?: object }];
    const steps: Step[] = [
      ['start', {}], ['again', {}], ['a pan', { view: { center: toLngLat(262, 250) } }],
      ['a tilt', { view: { pitch: 50, bearing: 30 } }], ['a turn', { view: { pitch: 50, bearing: 200 } }],
      ['a zoom', { view: { pitch: 50, bearing: 200, zoom: view().zoom + 0.4 } }], ['a whole zoom', { view: { pitch: 35, bearing: -40, zoom: view().zoom + 1.2 } }],
      ['dense pixels', { view: { pitch: 35, bearing: -40, pixelRatio: 2 } }], ['back', { view: { pitch: 50, bearing: 30 } }],
      ['an image', { feature: block(1, 60, 60, 110, 90, { image: 'mark', height: 900, base: 0 }) }],
      ['a height', { feature: block(2, 330, 70, 100, 100, { image: 'dot', height: 1200, base: 500 }) }],
      ['a missing image', { feature: block(1, 60, 60, 110, 90, { image: 'nothing', height: 900, base: 0 }) }],
      ['an image again', { feature: block(1, 60, 60, 110, 90, { image: 'dot', height: 900, base: 0 }) }],
      ['a translation', { paint: ['fill-extrusion-translate', [25, -15]] }], ['an opacity', { paint: ['fill-extrusion-opacity', 0.6] }],
      ['no pattern', { paint: ['fill-extrusion-pattern', undefined] }], ['a pattern', { paint: ['fill-extrusion-pattern', 'dot'] }],
      ['wall shade', { paint: ['fill-extrusion-ambient-occlusion-wall-intensity', 0.7] }], ['walls in the dark', { paint: ['fill-extrusion-ambient-occlusion-wall-radius', 400] }],
      ['a gradient', { paint: ['fill-extrusion-vertical-gradient', true] }],
    ];
    const apart = (a: Uint8Array, b: Uint8Array, limit: number) => {
      let n = 0;
      for (let i = 0; i < a.length; i += 4) n += +[0, 1, 2].some(k => Math.abs(a[i + k]! - b[i + k]!) > limit);
      return n;
    };
    let camera: View = view();
    const core = new Core(wasm, doc, camera);
    core.supply();
    const [held, other, bare] = [await gpu(), await gpu(), await gpu()];
    const out = [];
    let last: Uint8Array | undefined;
    const b = doc.layers[2]! as { paint: Record<string, unknown> };
    for (const [name, step] of steps) {
      held.change(core, () => {
        if (step.view) core.setView(camera = { ...view(), ...step.view });
        if (step.feature) {
          features[features.findIndex(f => f.id === step.feature!.id)] = step.feature;
          core.edit([{ type: 'update-geojson', id: 's', upsert: [step.feature], remove: [] }]);
        }
        if (step.paint) {
          const [property, value] = step.paint;
          b.paint[property] = value;
          core.edit([{ type: 'paint', id: 'b', property, value }]);
        }
      });
      const uploaded = held.uploaded, skipped = JSON.stringify(held.skipped);
      const pixels = await held.pixels();
      const width = camera.width * (camera.pixelRatio ?? 1);
      const at = (i: number) => [(i % 32 + 0.5) * width / 32, (Math.floor(i / 32) + 0.5) * width / 32] as const;
      const found = (hits: { at(x: number, y: number): unknown[] }) => Array.from({ length: 1024 }, (_, i) => hits.at(...at(i)).join());
      const ids = found({ at: (x, y) => held.hits(x, y) });
      other.reset();
      bare.reset();
      const fresh = new Core(wasm, doc, camera);
      fresh.supply();
      const cpu = fresh.render();
      const right = found(cpu.hits);
      cpu.hits.free();
      const again = async () => {
        other.change(fresh, () => {});
        return other.pixels();
      };
      const anew = await again();
      const whole = other.uploaded;
      const plain = new Core(wasm, { ...doc, layers: [...doc.layers.slice(0, 2), { ...b, paint: { ...b.paint, 'fill-extrusion-pattern': undefined } }] }, camera);
      bare.change(plain, () => {});
      const without = await bare.pixels();
      plain.free();
      const edge = [toLngLat(-1900, 1900), toLngLat(2400, -2900)];
      fresh.setTerrain({ bounds: [...edge[0]!, ...edge[1]!] as [number, number, number, number], columns: 2, rows: 2, elevations: new Float32Array(4) });
      const ground = await again();
      // The CPU on level ground, and on a slope. Its picture of the ground does not reach the edges of a tilted view.
      const empty = new Core(wasm, { ...doc, layers: doc.layers.slice(0, 2) }, camera);
      empty.supply();
      const software = (gpu: Uint8Array, elevations: number[]) => {
        empty.setTerrain({ bounds: [...edge[0]!, ...edge[1]!] as [number, number, number, number], columns: 2, rows: 2, elevations: new Float32Array(elevations) });
        const frame = fresh.render(), land = empty.render();
        const covered = (i: number) => land.bytes[4 * i] === 0xee && land.bytes[4 * i + 2] === 0xee;
        const hits = found(frame.hits), right = found({ at: (x, y) => other.hits(x, y) });
        frame.hits.free();
        land.hits.free();
        let pixels = 0, compared = 0;
        for (let i = 0; i < width * width; i++) {
          if (!covered(i)) continue;
          compared++;
          pixels += +[0, 1, 2].some(k => Math.abs(gpu[4 * i + k]! - frame.bytes[4 * i + k]!) > 24);
        }
        const wrong = hits.filter((id, i) => { const [x, y] = at(i); return covered(Math.floor(y) * width + Math.floor(x)) && id !== right[i]; }).length;
        return { pixels, compared, wrong, bytes: frame.bytes };
      };
      const level = software(ground, [0, 0, 0, 0]);
      const heights = [0, 3000, 1500, 0];
      fresh.setTerrain({ bounds: [...edge[0]!, ...edge[1]!] as [number, number, number, number], columns: 2, rows: 2, elevations: new Float32Array(heights) });
      const slope = software(await again(), heights);
      fresh.free();
      empty.free();
      out.push({ name, uploaded, whole, skipped, level: level.pixels, slope: slope.pixels, compared: Math.min(level.compared, slope.compared), wrongOnTerrain: level.wrong + slope.wrong, cpu: apart(pixels, cpu.bytes, 24), anew: apart(pixels, anew, 1), onGround: apart(pixels, ground, 24),
        textured: apart(pixels, without, 24), changed: last?.length === pixels.length ? apart(pixels, last, 8) : 0,
        wrong: ids.filter((id, i) => id !== right[i]).length, hit: ids.filter(id => /[1-9]/.test(id)).length,
        images: show ? [url(pixels, width), url(cpu.bytes, width), url(ground, width), url(level.bytes, width), url(slope.bytes, width)] : [] });
      last = pixels;
    }
    for (const executor of [held, other, bare]) executor.destroy();
    core.free();
    return out;
  },

  /** Move the view over held buildings, and compare each frame with that of a new core. */
  async heldBuildings() {
    const features = Array.from({ length: 900 }, (_, id) => {
      const [x, y] = [-200 + id % 30 * 32, -200 + Math.floor(id / 30) * 32];
      const ring = [[x, y], [x + 20, y], [x + 20, y + 18], [x, y + 18], [x, y]].map(([x, y]) => toLngLat(x!, y!));
      return { type: 'Feature', id, properties: { height: 80 + id * 37 % 300 }, geometry: { type: 'Polygon', coordinates: [ring] } };
    });
    const doc = { version: 8, light: { anchor: 'map', position: [1.15, 210, 40], 'shadow-intensity': 0.4 },
      sources: { s: { type: 'geojson', data: { type: 'FeatureCollection', features } } },
      layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#eee' } },
        { id: 'houses', type: 'fill-extrusion', source: 's', paint: {
          'fill-extrusion-height': ['get', 'height'], 'fill-extrusion-opacity': 0.7,
          'fill-extrusion-color': ['case', ['==', ['%', ['id'], 2], 0], '#c84', '#48c'],
          'fill-extrusion-ambient-occlusion-ground-intensity': 0.5, 'fill-extrusion-ambient-occlusion-ground-radius': 20,
        } }] };
    const home = view();
    const [x, y] = home.center;
    const steps: [string, View][] = [
      ['start', home], ['pan', { ...home, center: [x + 0.0031, y - 0.0017] }],
      ['zoom', { ...home, zoom: home.zoom + 0.37 }],
      ['tilt', { ...home, center: [x - 0.002, y + 0.001], zoom: home.zoom + 0.2, bearing: 33, pitch: 45 }],
      ['back', home],
    ];
    const probes = Array.from({ length: 400 }, (_, i) => [i % 20 * 25 + 13.3, Math.floor(i / 20) * 25 + 11.7] as const);
    // Read the pixels right after the draw, before the browser presents the canvas.
    const draw = async (executor: Executor, core: Core, camera: View) => {
      executor.change(core, () => core.setView(camera));
      return { uploaded: executor.uploaded, rgba: await executor.pixels(), hits: probes.map(at => JSON.stringify(executor.hits(...at))) };
    };
    const core = new Core(wasm, doc, home);
    const held = await gpu();
    const kept = [];
    for (const [, camera] of steps) kept.push(await draw(held, core, camera));
    held.destroy();
    core.free();
    const out = [];
    for (const [i, [step, camera]] of steps.entries()) {
      const [fresh, executor] = [new Core(wasm, doc, camera), await gpu()];
      const [a, b] = [kept[i]!, await draw(executor, fresh, camera)];
      let pixels = 0;
      for (let k = 0; k < b.rgba.length; k += 4) pixels += +[0, 1, 2].some(c => Math.abs(a.rgba[k + c]! - b.rgba[k + c]!) > 1);
      out.push({ step, uploaded: a.uploaded, whole: b.uploaded, pixels, hits: b.hits.filter((hit, k) => hit !== a.hits[k]).length,
        // The scene shows buildings, not only the background.
        found: b.hits.filter(hit => hit !== '[]').length });
      executor.destroy();
      fresh.free();
    }
    return out;
  },

  async circles(sorted: boolean) {
    const list = points(1200);
    list[1] = label(2, 252, 260);
    const doc = labelStyle(list);
    Object.assign(doc.layers[2]!, {
      id: 'dots', type: 'circle', layout: sorted ? { 'circle-sort-key': ['get', 'kind'] } : {},
      paint: {
        'circle-color': ['match', ['get', 'kind'], 0, '#f30', 1, '#43f', '#294'],
        'circle-opacity': 0.7, 'circle-blur': 0.18,
        'circle-radius': ['match', ['get', 'kind'], 1, 10, 6],
        'circle-stroke-width': 2, 'circle-stroke-color': '#654', 'circle-stroke-opacity': 0.85,
        'circle-translate': [1.5, -2],
      },
    });
    doc.layers.splice(3, 0, { id: 'tint', type: 'background', paint: { 'background-color': 'rgba(80,140,70,0.25)' } });
    const executor = await gpu();
    const core = new Core(wasm, doc, view());
    const out = [];
    const paint = doc.layers[2]!.paint as Record<string, unknown>;
    const paints: Record<string, [string, unknown]> = {
      color: ['circle-color', ['match', ['get', 'kind'], 0, '#0af', 1, '#43f', '#294']],
      size: ['circle-radius', ['match', ['get', 'kind'], 1, 4, 11]],
      faint: ['circle-opacity', ['match', ['get', 'kind'], 1, 0.006, 0.9]],
      plain: ['circle-stroke-width', 0],
      hard: ['circle-blur', 0],
    };
    for (const action of ['initial', 'still', 'move', 'cross', 'pan', 'zoom', 'dense', ...Object.keys(paints)]) {
      const camera = action === 'zoom' ? { ...view(21), zoom: 12.37 } : action === 'pan' ? view(7)
        : action === 'dense' ? { ...view(), pixelRatio: 1.5 } : view();
      executor.change(core, () => {
        if (action === 'move' || action === 'cross') {
          list[0] = action === 'move' ? label(1, 248, 263) : label(1, 262, 251);
          core.edit([{ type: 'update-geojson', id: 'points', upsert: [list[0]], remove: [] }]);
        }
        const edit = paints[action];
        if (edit) {
          const [property, value] = edit;
          paint[property] = value;
          core.edit([{ type: 'paint', id: 'dots', property, value }]);
        }
        core.setView(camera);
      });
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc, camera);
      out.push({ ...difference(actual, executor, fresh.render(), LABEL_PROBES), action, uploaded: executor.uploaded });
      fresh.free();
    }
    executor.destroy();
    core.free();
    return out;
  },

  async roadLabels() {
    const roads = Array.from({length: 7}, (_, i) => {
      const y = 50 + 65 * i;
      return { ...label(i + 1, 0, 0, 'Road ' + i), geometry: {
        type: 'LineString', coordinates: [toLngLat(-25, y), toLngLat(200, y - 37), toLngLat(520, y + 60)],
      }};
    });
    const doc = labelStyle([], { 'symbol-placement': 'line', 'symbol-spacing': 120, 'text-size': 18 });
    Object.assign(doc.sources.points.data, { features: roads });
    const executor = await gpu();
    const core = new Core(wasm, doc, view()).supply();
    const out = [];
    for (const camera of [view(), view(17), { ...view(), zoom:12.37 }]) {
      executor.change(core, () => { core.setView(camera); core.supply(); });
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc, camera).supply();
      out.push({ ...difference(actual, executor, fresh.render(), LABEL_PROBES), quads: executor.quads });
      fresh.free();
    }
    executor.destroy();
    core.free();
    return out;
  },

  async labels(count: number, layout: object, paint: object) {
    const list = points(count);
    const doc = labelStyle(list, layout, paint);
    let camera = view();
    const core = new Core(wasm, doc, camera).supply();
    const executor = await gpu();
    const out: (Difference & { name: string; uploaded: number; labels: number; changed?: number })[] = [];
    let previous: Uint8Array | undefined;
    const check = async (name: string, paintEdit = false) => {
      const { uploaded } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc, camera).supply();
      const result = difference(actual, executor, fresh.render(), LABEL_PROBES);
      fresh.free();
      // A control: how many pixels the labels change.
      const bare = new Core(wasm, { ...doc, layers: doc.layers.filter(l => l.id !== 'labels') }, camera);
      const without = difference(actual, executor, bare.render(), []);
      bare.free();
      const changed = paintEdit && previous ? changedPixels(actual, previous) : undefined;
      previous = actual;
      out.push({ name, uploaded, ...result, labels: without.pixels, changed });
    };
    const symbols = doc.layers[2] as unknown as { paint: Record<string, unknown>; layout: Record<string, unknown> };
    const edit = async (type: 'paint' | 'layout', property: string, value: unknown) => {
      executor.change(core, () => core.edit([{ type, id: 'labels', property, value }]));
      symbols[type][property] = value;
      await check(`${property} ${JSON.stringify(value)}`, type === 'paint');
    };
    executor.change(core, () => {});
    await check('first');
    await edit('paint', 'text-color', ['match', ['get', 'kind'], 0, '#a0a', 1, '#070', '#00a']);
    await edit('paint', 'text-halo-width', 2.5);
    await edit('paint', 'text-halo-blur', 1);
    await edit('paint', 'text-opacity', 0.6);
    await edit('paint', 'icon-opacity', 0.5);
    if (symbols.layout['icon-image'] === 'mark') await edit('paint', 'icon-halo-blur', 1);
    await edit('layout', 'text-size', 19);
    for (const [x, y, name] of [[262, 251, 'No 1'], [262.4, 251.7, 'Renamed 1']] as const) {
      const moved = label(1, x, y, name);
      executor.change(core, () => { core.edit([{ type: 'update-geojson', id: 'points', upsert: [moved], remove: [] }]); core.supply(); });
      list[0] = moved;
      await check(`moved ${x} ${y} ${name}`);
    }
    const [lng, lat] = camera.center;
    for (const change of [{ center: [lng + 0.01, lat] }, { center: [lng + 0.0123456, lat + 0.0034567] }, { zoom: 12.37 }, { zoom: 11.6 }, { width: 400, zoom: 12.8 }, { pixelRatio: 2 }, { pixelRatio: 1.5, width: 401 }, { bearing: 27 }] as const) {
      camera = { ...camera, ...change } as View;
      // Images and glyphs are laid out again for another pixel ratio.
      executor.change(core, () => { core.setView(camera); core.supply(); });
      await check(JSON.stringify(change));
    }
    core.free();
    executor.destroy();
    return out;
  },

  /** Milliseconds of each stage of a change of labels, and what it uploads. Means of all changes. */
  async labelStages(count: number, kind: LabelKind, repeats: number, wide = false) {
    const at = (dx = 0) => ({ ...view(dx), ...(wide ? { width: 1440, height: 900 } : {}) });
    // The label that changes comes first, so that it always finds room.
    const layout = kind === 'move' || kind === 'rename' ? { 'symbol-sort-key': ['min', ['id'], 2] } : {};
    const core = new Core(wasm, labelStyle(points(count), layout), at()).supply();
    const executor = await gpu();
    const start = performance.now();
    executor.change(core, () => {});
    const whole = +(performance.now() - start).toFixed(1);
    const first = executor.uploaded;
    const paint = (property: string, value: unknown) => core.edit([{ type: 'paint', id: 'labels', property, value }]);
    const point = (i: number, name?: string) =>
      core.edit([{ type: 'update-geojson', id: 'points', upsert: [label(1, 250 + i % 2 * 3, 260, name)], remove: [] }]);
    const change = {
      still: () => {},
      pan: (i: number) => core.setView(at(i)),
      drag: (i: number) => core.setView(at(i * 7)),
      zoom: (i: number) => core.setView({ ...at(), zoom: 12 + i * 0.01 }),
      move: (i: number) => point(i),
      rename: (i: number) => point(0, `No ${i % 9 + 1}`),
      color: (i: number) => paint('text-color', ['match', ['get', 'kind'], 0, i % 2 ? '#a00' : '#b00', 1, '#070', '#00a']),
      opacity: (i: number) => paint('text-opacity', 0.5 + i % 2 * 0.1),
    }[kind] as (i: number) => void;
    const sums = [0, 0, 0, 0];
    let uploaded = 0, most = 0;
    for (let i = 1; i <= repeats + 3; i++) {
      const t = [performance.now()];
      const mark = () => t.push(performance.now());
      executor.change({ gpuFrame() { const frame = core.gpuFrame(); mark(); return frame; } }, () => { change(i); mark(); });
      mark();
      await executor.idle();
      mark();
      if (i <= 3) continue;
      t.slice(1).forEach((v, k) => { sums[k]! += v - t[k]!; });
      uploaded += executor.uploaded;
      most = Math.max(most, executor.uploaded);
    }
    const drawn = executor.quads;
    // The same changes, drawn by the CPU renderer.
    let cpu = 0;
    for (let i = 1; i <= repeats + 3; i++) {
      const start = performance.now();
      change(i);
      core.render().hits.free();
      if (i > 3) cpu += (performance.now() - start) / repeats;
    }
    core.free();
    executor.destroy();
    const [edit, prepare, submit, idle] = sums.map(v => +(v / repeats).toFixed(2));
    return { edit, prepare, submit, gpu: idle, cpu: +cpu.toFixed(2), uploaded: Math.round(uploaded / repeats), most, whole, first, quads: drawn };
  },

  async circleStages(count: number, kind: 'still' | 'pan' | 'drag' | 'zoom' | 'move' | 'color' | 'size' | 'hover', repeats: number) {
    const doc = labelStyle(points(count));
    const paint: Record<string, unknown> = {
      'circle-color': ['match', ['get', 'kind'], 0, '#a00', 1, '#070', '#00a'], 'circle-radius': 5, 'circle-stroke-width': 1, 'circle-stroke-color': '#fff',
    };
    if (kind === 'hover') paint['circle-radius'] = ['case', ['boolean', ['feature-state', 'on'], false], 9, 5];
    Object.assign(doc.layers[2]!, { type: 'circle', layout: {}, paint });
    const core = new Core(wasm, doc, view());
    const executor = await gpu();
    executor.change(core, () => {});
    const first = executor.uploaded;
    const edit = (property: string, value: unknown) => core.edit([{ type: 'paint', id: 'labels', property, value }]);
    const change = {
      still: () => {},
      pan: (i: number) => core.setView(view(i)),
      drag: (i: number) => core.setView(view(i * 7)),
      zoom: (i: number) => core.setView({ ...view(), zoom: 12 + i * 0.01 }),
      move: (i: number) => core.edit([{ type: 'update-geojson', id: 'points', upsert: [label(1, 250 + i % 2 * 3, 260)], remove: [] }]),
      color: (i: number) => edit('circle-color', ['match', ['get', 'kind'], 0, i % 2 ? '#a00' : '#b00', 1, '#070', '#00a']),
      size: (i: number) => edit('circle-radius', 5 + i % 2),
      hover: (i: number) => core.setStates(i % 2 ? [{ source: 'points', id: 1, state: { on: true } }] : []),
    }[kind] as (i: number) => void;
    const sums = [0, 0];
    let uploaded = 0, most = 0, edited = 0;
    for (let i = 1; i <= repeats + 3; i++) {
      const start = performance.now();
      let prepared = 0;
      executor.change({ gpuFrame() { const frame = core.gpuFrame(); prepared = performance.now(); return frame; } }, () => { change(i); if (i > 3) edited += performance.now() - start; });
      const shown = performance.now();
      await executor.idle();
      if (i <= 3) continue;
      sums[0]! += prepared - start;
      sums[1]! += performance.now() - shown;
      uploaded += executor.uploaded;
      most = Math.max(most, executor.uploaded);
    }
    core.free();
    executor.destroy();
    const [prepare, idle] = sums.map(v => +(v / repeats).toFixed(2));
    return { edit: +(edited / repeats).toFixed(2), prepare, gpu: idle, uploaded: Math.round(uploaded / repeats), most, first };
  },

  async failedUpload() {
    const core = new Core(wasm, style(features(500)), view());
    const executor = await gpu();
    try {
      executor.change(core, () => {});
      const bad = core.gpuFrame();
      const waiting = core.gpuFrame();
      executor.prepare({ ...bad, bytes: new Uint8Array(0) });
      executor.prepare(waiting);
      let failed = false;
      try { executor.present(); } catch { failed = true; }
      const released = [bad, waiting].map(({ hits }) => {
        try { hits.at(0, 0); } catch (error) { return String(error).includes('given up'); }
        return false;
      });
      executor.change(core, () => {});
      return { failed, released, hits: executor.hits(330, 300) };
    } finally {
      executor.destroy();
      core.free();
    }
  },

  /** Give up the hits on screen before each change. */
  async atOnce(layers: Layers) {
    const scene = features(2000, layers);
    const doc = style(scene, false, layers);
    const core = new Core(wasm, doc, view());
    const executor = await gpu();
    executor.change(core, () => {});
    const paint = doc.layers.at(-1)!.paint as Record<string, unknown>;
    const width = (value: unknown) => core.edit([{ type: 'paint', id: 'lines', property: 'line-width', value }]);
    const steps: Record<string, Difference> = {};
    let camera = view();
    const check = async (name: string) => {
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc, camera);
      steps[name] = difference(actual, executor, fresh.render());
      fresh.free();
    };
    const fails = (edit: () => void) => {
      try { executor.change(core, edit); } catch (error) { return String(error); }
      return '';
    };
    // Only the last hits are asked for.
    for (const value of [2, 20, 6, 14]) executor.change(core, () => width(value));
    paint['line-width'] = 14;
    await check('widths');
    executor.change(core, () => width(9));
    paint['line-width'] = 9;
    const rejected = fails(() => core.edit([{ type: 'paint', id: 'missing', property: 'line-width', value: 1 }]));
    const uploaded = executor.uploaded;
    await check('rejected');
    // The rejected edit comes after one that has no frame yet, and one whose frame waits.
    width(3);
    executor.prepare(core.gpuFrame());
    width(5);
    paint['line-width'] = 5;
    fails(() => core.edit([{ type: 'paint', id: 'missing', property: 'line-width', value: 1 }]));
    await check('rejected late');
    const invalidPitch = fails(() => core.setView({ ...view(), pitch: 86 }));
    let asked = '';
    try { executor.hits(330, 300); } catch (error) { asked = String(error); }
    camera = view(37);
    executor.change(core, () => core.setView(camera));
    const moved = middle(355, 235, layers);
    executor.change(core, () => core.edit([replace(moved)]));
    const source = doc.sources.parcels.data as { features: Shape[] };
    source.features = all(scene, moved);
    await check('moved');
    core.free();
    executor.destroy();
    return { steps, rejected, uploaded, invalidPitch, asked };
  },

  async panAndTurn() {
    const scene = features(2000);
    const core = new Core(wasm, style(scene), view());
    const executor = await gpu();
    const show = () => { executor.prepare(core.gpuFrame()); executor.present(); return executor.uploaded; };
    show();
    core.setView(view(37));
    const panned = { uploaded: show(), ...await compare(executor, scene, view(37)) };
    const turned = { ...view(37), bearing: 20 };
    core.setView(turned);
    const rotated = { uploaded: show(), ...await compare(executor, scene, turned) };
    core.setView(view(37));
    return { panned, turned: rotated, returned: { uploaded: show(), ...await compare(executor, scene, view(37)) } };
  },

  /** Change the paint of lines and compare every state with the CPU. */
  async restyle(count: number, layers: Layers) {
    const scene = features(count, layers);
    const doc = style(scene, false, layers);
    const core = new Core(wasm, doc, view());
    const executor = await gpu();
    executor.prepare(core.gpuFrame());
    executor.present();
    const out: (Difference & { name: string; uploaded: number })[] = [];
    const paint = doc.layers.at(-1)!.paint as Record<string, unknown>;
    for (const [property, value] of [
      ['line-width', 1], ['line-width', 12], ['line-gap-width', 6], ['line-width', 4], ['line-offset', 5],
      ['line-blur', 3], ['line-opacity', 1], ['line-gap-width', 0], ['line-blur', 0],
      ['line-width', ['match', ['id'], 1, 2, 2, 20, 6]], ['line-width', 0],
    ] as const) {
      core.edit([{ type: 'paint', id: 'lines', property, value }]);
      paint[property] = value;
      executor.prepare(core.gpuFrame());
      executor.present();
      const { uploaded } = executor;
      executor.redraw();
      const actual = await executor.pixels();
      const fresh = new Core(wasm, doc, view());
      out.push({ name: `${property} ${JSON.stringify(value)}`, uploaded, ...difference(actual, executor, fresh.render()) });
      fresh.free();
    }
    return out;
  },

  /** Median milliseconds of each stage of a change, and the mean of the first two, in one tile cover with everything loaded. */
  async stages(count: number, kind: Kind, repeats: number, queries: boolean, layers: Layers, atOnce = false) {
    const core = new Core(wasm, style(features(count, layers), false, layers), view(), queries);
    const executor = await gpu();
    const edit = (property: string, value: unknown) =>
      core.edit([{ type: 'paint', id: property.startsWith('line') ? 'lines' : 'parcels', property, value }]);
    const type = layers === 'line' || layers === 'dash' ? 'line' : 'fill';
    // One color for all features, or a second one for the hovered feature.
    if (kind === 'plain') edit(`${type}-color`, '#377eb8');
    if (kind === 'hover') edit(`${type}-color`, ['case', ['boolean', ['feature-state', 'hover'], false], '#e41a1c', '#999']);
    const start = performance.now();
    executor.prepare(core.gpuFrame());
    const whole = +(performance.now() - start).toFixed(1);
    executor.present();
    const first = executor.uploaded;
    const ramp = (from: unknown, to: unknown) => ['interpolate', ['linear'], ['id'], 0, from, 100_000, to];
    const show = () => { executor.prepare(core.gpuFrame()); executor.present(); };
    const pan = (i: number) => core.setView(view(1 + i % 2));
    const move = (i: number) => core.edit([replace(middle(330 + (i % 2) * 5, 300, layers))]);
    const change: (i: number) => void = {
      move,
      // The first edit after a pan.
      grab: move,
      // A corner more on every other edit.
      vertex(i: number) {
        const parcel = middle(330 + i % 5, 300, layers);
        const { type, coordinates } = parcel.geometry;
        if (i % 2) (type === 'Polygon' ? coordinates[0]! : coordinates).splice(1, 0, toLngLat(260, 190));
        core.edit([replace(parcel)]);
      },
      pan,
      // A pan, and then a question at one point.
      look: pan,
      recolor: (i: number) => edit(`${type}-opacity`, 0.5 + (i % 2) * 0.1),
      palette: (i: number) => edit(`${type}-color`, ['match', ['id'], 1, '#e41a1c', 2, '#377eb8', 3, '#4daf4a', i % 2 ? '#aaa' : '#999']),
      ramp: (i: number) => edit(`${type}-color`, ramp(i % 2 ? '#e41a1c' : '#ff7f00', '#377eb8')),
      plain: (i: number) => edit(`${type}-opacity`, 0.5 + (i % 2) * 0.1),
      hover: (i: number) => core.setStates([{ source: 'parcels', id: 1 + i % 3, state: { hover: true } }]),
      width: (i: number) => edit('line-width', 4 + i % 2),
      widths: (i: number) => edit('line-width', ['match', ['id'], 1, 2, 2, 8, 4 + i % 2]),
      // The widths differ by feature, but only the color changes.
      apart: (i: number) => {
        if (i === 0) edit('line-width', ramp(2, 6));
        edit('line-color', ['match', ['id'], 1, '#a00', i % 2 ? '#555' : '#666']);
      },
    }[kind];
    const rows: number[][] = [];
    const asked: number[] = [];
    for (let i = 0; i < repeats + 3; i++) {
      if (kind === 'grab') { pan(i); show(); }
      const t = [performance.now()];
      const mark = () => t.push(performance.now());
      const edit = () => { change(i); mark(); };
      const gpuFrame = () => { const frame = core.gpuFrame(); mark(); return frame; };
      if (atOnce) executor.change({ gpuFrame }, edit);
      else {
        edit();
        executor.prepare(gpuFrame());
        executor.present();
      }
      mark();
      await executor.idle();
      mark();
      if (kind === 'look') {
        executor.hits(330, 300);
        if (i >= 3) asked.push(performance.now() - t.at(-1)!);
      }
      if (i >= 3) rows.push(t.slice(1).map((v, k) => v - t[k]!));
    }
    core.free();
    executor.destroy();
    const median = (k: number) => +rows.map(r => r[k]!).sort((a, b) => a - b)[rows.length >> 1]!.toFixed(2);
    // The clock ticks in steps of 0.1 ms, which a mean sees through.
    const mean = +(rows.reduce((sum, r) => sum + r[0]! + r[1]!, 0) / rows.length).toFixed(3);
    const ask = asked.length ? { ask: +(asked.reduce((a, b) => a + b) / asked.length).toFixed(3) } : {};
    return { mean, ...ask, whole, first, edit: median(0), prepare: median(1), submit: median(2), gpu: median(3), uploaded: executor.uploaded,
      memory: wasm.memory.buffer.byteLength >> 20 };
  },
};

export type Tests = typeof tests;
declare global { interface Window { tests: Tests } }
window.tests = tests;
