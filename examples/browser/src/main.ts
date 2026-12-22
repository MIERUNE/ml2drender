import { addProtocol, type GeoJSONSource, type GeoJSONSourceSpecification, importScriptInWorkers, LngLat, Map as MapLibreMap, Popup, setWorkerUrl, type StyleSpecification } from 'maplibre-gl';
import 'maplibre-gl/dist/maplibre-gl.css';
import workerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?worker&url';
import projectionHandlerUrl from './gl-projection-handler.ts?worker&url';
import projjsonPresets from './projjson-presets.json';
import type { Crs } from './projections';
import { type Crs as RendererCrs, projectedStyle } from '@ml2drender/wasm';
import { stylePresets } from './styles';
import { tileMargin } from './tile-options.ts';
import { continuousView } from './continuous';
import { crsLabel, isContinuousMode, isGlobeProjection, mapProjectionForMode, type RenderMode, workerStyleForMode } from './mode.ts';
import { TileWorker } from './worker-client';

// Match GL JS's 512px world at zoom zero. Bound per-tile memory on touch devices.
const TILE_SIZE = matchMedia('(pointer: coarse)').matches ? 256 : 512;
/** Output pixels per CSS pixel of the rendered tiles. At most 2: a render's memory grows with its pixels (at 3, 2.25 times as many). */
const PIXEL_RATIO = Math.min(devicePixelRatio, 2);
/** Sources of a Mercator map for GL JS: EPSG:3857 on GL JS's own tile grid. */
const WEB_MERCATOR: RendererCrs = {
  name: 'mercator',
  projjson: projjsonPresets.find((p) => p.projjson.conversion?.method?.name === 'Popular Visualisation Pseudo Mercator')!.projjson as object,
  tileMatrixSet: { origin: [-20037508.342789244, 20037508.342789244], extentAtZoom0: 40075016.68557849 },
};
/** The applied projection as ml2drender takes it. */
const rendererCrs = (): RendererCrs | undefined => projection && {
  name: projection.name,
  projjson: projection.definition,
  tileMatrixSet: { origin: projection.origin, extentAtZoom0: projection.extent },
};
const modeSelect = document.getElementById('mode') as HTMLSelectElement;
const styleInput = document.getElementById('style') as HTMLTextAreaElement;
const projInput = document.getElementById('projjson') as HTMLTextAreaElement;
const stylePresetSelect = document.getElementById('style-preset') as HTMLSelectElement;
const projPresetSelect = document.getElementById('projjson-preset') as HTMLSelectElement;
const geojsonInput = document.getElementById('geojson') as HTMLTextAreaElement;
const geojsonPresetSelect = document.getElementById('geojson-preset') as HTMLSelectElement;
const crsNameEl = document.getElementById('crs-name')!;
const logEl = document.getElementById('log')!;
const statusEl = document.getElementById('status')!;
const status = (message: string, error = false) => {
  statusEl.textContent = message;
  statusEl.className = error ? 'error' : '';
};
const fail = (error: unknown) => {
  const message = error instanceof Error ? error.message : String(error);
  logEl.textContent = message;
  status(`error: ${message}`, true);
};
window.addEventListener('error', (event) => fail(event.error ?? event.message));
window.addEventListener('unhandledrejection', (event) => fail(event.reason));

// Compile alongside the GL JS worker imports. Each render worker instantiates the
// same module with its own memory. A later style application can retry a failed load.
async function compileRenderer() {
  const response = await fetch(document.querySelector<HTMLLinkElement>('#renderer-wasm')!.href);
  if (!response.ok) throw new Error(`Renderer WASM: HTTP ${response.status}`);
  return response.headers.get('content-type') === 'application/wasm'
    ? WebAssembly.compileStreaming(response)
    : WebAssembly.compile(await response.arrayBuffer());
}
let modulePromise: Promise<WebAssembly.Module> | undefined;
function rendererModule() {
  if (!modulePromise) {
    modulePromise = compileRenderer().then((wasm) => {
      tileWorker.setModule(wasm);
      return wasm;
    });
    modulePromise.catch(() => { modulePromise = undefined; });
  }
  return modulePromise;
}
const tileWorker = new TileWorker();
void rendererModule();
let styleGeneration = 0;
let tileRevision = 0;
let ready = false;
/** The applied inputs: the renderer follows these. */
let appliedStyle: string | undefined;
let appliedMode: RenderMode = 'raster';
/** The applied style on the main thread, for the style GL JS draws from reprojected sources (`toStyle`). */
let styleSnapshot: StyleSpecification | undefined;
let margin = 0;
// The map starts in built-in Web Mercator, which needs no custom CRS handler.
let appliedProjJson = '';
let projectionTools: typeof import('./projections') | undefined;
let appliedGeojson: string | undefined;
const emptyCollection: GeoJSONSourceSpecification['data'] = { type: 'FeatureCollection', features: [] };
let workerGeojson: string | undefined;
let checkData: GeoJSONSourceSpecification["data"] = emptyCollection;
/** `checkData` cut to where the applied projection places it. */
const overlay = () => appliedMode !== 'globe' && projection && projectionTools ? projectionTools.clipToCrs(checkData, projection) : checkData;
/** The applied projection; undefined renders Web Mercator without reprojection. */
let projection: Crs | undefined;

const currentMode = (): RenderMode => modeSelect.value as RenderMode;
const updateCrsLabel = () => {
  const customName = projection ? String((projection.definition as { name?: string }).name ?? 'PROJJSON') : undefined;
  crsNameEl.textContent = crsLabel(appliedMode, styleSnapshot, customName);
};

// Bound the sample window so long pan/zoom sessions do not grow memory indefinitely.
const samples: { renderMs: number; roundTripMs: number }[] = [];
let completedRenders = 0;
let initMs: number | undefined;
const metric = (id: string, value: string) => { document.getElementById(id)!.textContent = value; };
const milliseconds = (value: number | undefined) => value === undefined ? '—' : `${value.toFixed(1)} ms`;
function updateStats() {
  const sorted = samples.map((sample) => sample.renderMs).sort((a, b) => a - b);
  const mean = (key: 'renderMs' | 'roundTripMs') => samples.length
    ? samples.reduce((sum, sample) => sum + sample[key], 0) / samples.length : undefined;
  metric('stat-tiles', completedRenders.toLocaleString());
  metric('stat-mean', milliseconds(mean('renderMs')));
  metric('stat-p95', milliseconds(sorted[Math.ceil(sorted.length * 0.95) - 1]));
  metric('stat-max', milliseconds(sorted.at(-1)));
  metric('stat-roundtrip', milliseconds(mean('roundTripMs')));
  metric('stat-init', milliseconds(initMs));
}
function resetStats() {
  samples.length = 0;
  completedRenders = 0;
  updateStats();
}
document.getElementById('reset-stats')!.onclick = resetStats;

/** A tile request of the current style and revision: `ml2drender[-source]://<generation>/z/x/y?revision=…`. */
function tileRequest(requestUrl: string, signal: AbortSignal) {
  const url = new URL(requestUrl);
  const generation = Number(url.hostname);
  const revision = Number(url.searchParams.get('revision'));
  const checkActive = () => {
    signal.throwIfAborted();
    if (!ready || generation !== styleGeneration || revision !== tileRevision) throw new DOMException('Style changed', 'AbortError');
  };
  checkActive();
  const [z, x, y] = url.pathname.slice(1).split('/').map(Number);
  return { url, z, x, y, checkActive };
}

function recordRender(renderMs: number, started: number) {
  samples.push({ renderMs, roundTripMs: performance.now() - started });
  if (samples.length > 200) samples.shift();
  completedRenders++;
  updateStats();
}

addProtocol('ml2drender', async (request, controller) => {
  const { z, x, y, checkActive } = tileRequest(request.url, controller.signal);
  const started = performance.now();
  const { bitmap, renderMs } = await tileWorker.render({ z, x, y, tileSize: TILE_SIZE, pixelRatio: PIXEL_RATIO, margin }, rendererCrs(), controller.signal);
  try {
    checkActive();
    recordRender(renderMs, started);
    return { data: bitmap };
  } catch (error) {
    bitmap.close();
    throw error;
  }
});

// GL JS mode: a source of the style reprojected onto the map's grid (see `ProjectedRenderer.toStyle`).
addProtocol('ml2drender-source', async (request, controller) => {
  const { url, z, x, y, checkActive } = tileRequest(request.url, controller.signal);
  const started = performance.now();
  const { data, renderMs } = await tileWorker.getTile({ source: url.searchParams.get('source')!, z, x, y }, rendererCrs() ?? WEB_MERCATOR, controller.signal);
  checkActive();
  recordRender(renderMs, started);
  return { data };
});

setWorkerUrl(workerUrl);
const emptyStyle = (): StyleSpecification => ({ version: 8, sources: {}, layers: [] });
// The URL hash (`#zoom/lat/lng`) keeps the location across reloads and links. A CRS's zoom can be
// below the Mercator one's at the same scale.
const map = new MapLibreMap({
  container: 'out',
  style: emptyStyle(),
  hash: true,
  center: [0, 0],
  zoom: 1,
  minZoom: -2,
  maxZoom: 22,
  maxPitch: 0,
  dragRotate: false,
  pitchWithRotate: false,
  attributionControl: false,
});
map.touchZoomRotate.disableRotation();
map.keyboard.disableRotation();
map.on('error', (event) => {
  if (!(event.error instanceof Error && event.error.name === 'AbortError')) fail(event.error);
});

// Hovering a feature of the check overlay, or in vector mode of the style, shows its attributes.
const popup = new Popup({ closeButton: false, closeOnClick: false, maxWidth: '320px' });
const checkLayers = ['check-fill', 'check-line', 'check'];
/** Layers whose features show on hover (set by `redraw`). */
let hoverLayers = checkLayers;
let hoverFrame: number | undefined;
const hideHover = () => {
  if (hoverFrame !== undefined) cancelAnimationFrame(hoverFrame);
  hoverFrame = undefined;
  map.getCanvas().style.cursor = '';
  popup.remove();
};
map.on('mousemove', (event) => {
  if (hoverFrame !== undefined) cancelAnimationFrame(hoverFrame);
  hoverFrame = requestAnimationFrame(() => {
    hoverFrame = undefined;
    const layers = hoverLayers.filter((id) => map.getLayer(id));
    const feature = layers.length ? map.queryRenderedFeatures(event.point, { layers })[0] : undefined;
    if (!feature) return hideHover();
    map.getCanvas().style.cursor = 'pointer';
    const pre = document.createElement('pre');
    pre.style.cssText = 'margin:0;max-height:240px;overflow:auto;font-size:11px';
    const title = `[${feature.layer.id}${feature.sourceLayer ? ` · ${feature.sourceLayer}` : ''}]`;
    const id = feature.id === undefined ? [] : [`id: ${feature.id}`];
    pre.textContent = [title, ...id, ...Object.entries(feature.properties).map(([k, v]) => `${k}: ${v}`)].join('\n');
    popup.setLngLat(event.lngLat).setDOMContent(pre).addTo(map);
  });
});
map.getCanvas().addEventListener('mouseleave', hideHover);

function withOverlay(style: StyleSpecification, data: GeoJSONSourceSpecification['data'], hitOnly = false): StyleSpecification {
  let source = 'check';
  while (Object.hasOwn(style.sources, source) ||
         style.layers.some(l => l.id === source || l.id === source + '-line' || l.id === source + '-fill')) {
    source += '-overlay';
  }
  return {
    ...style,
    sources: {
      ...style.sources,
      [source]: { type: 'geojson', data },
    },
    layers: [
      ...style.layers,
      { id: source + '-fill', type: 'fill', source, filter: ['in', ['geometry-type'], ['literal', ['Polygon', 'MultiPolygon']]], paint: { 'fill-color': '#1e6fd9', 'fill-opacity': hitOnly ? 0 : 0.2 } },
      { id: source + '-line', type: 'line', source, filter: ['!', ['in', ['geometry-type'], ['literal', ['Point', 'MultiPoint']]]], paint: { 'line-color': '#1e6fd9', 'line-width': 1.5, 'line-opacity': hitOnly ? 0 : 1 } },
      { id: source, type: 'circle', source, filter: ['in', ['geometry-type'], ['literal', ['Point', 'MultiPoint']]], paint: { 'circle-opacity': hitOnly ? 0 : 1, 'circle-stroke-opacity': hitOnly ? 0 : 1, 'circle-radius': 3, 'circle-color': '#1e6fd9', 'circle-stroke-color': '#fff', 'circle-stroke-width': 1 } },
    ],
  };
}

let stopView: (() => void) | undefined;

/** Shows the rendered tiles of the applied style and projection again. */
function redraw() {
  if (!ready) return;
  hideHover();
  stopView?.();
  stopView = undefined;
  const continuous = isContinuousMode(appliedMode);
  const globe = appliedMode === 'globe';
  resetStats();
  metric('stat-unit', continuous ? 'Frames' : 'Tiles');
  status(continuous ? 'Rendering view…' : 'Rendering tiles…');
  updateCrsLabel();
  // A new URL revision bypasses GL JS's tile cache on explicit redraw.
  const revision = `revision=${++tileRevision}${!globe && projection ? `&crs=${encodeURIComponent(projection.name)}` : ''}`;
  const mapProjection = mapProjectionForMode(appliedMode, styleSnapshot, projection?.name);
  map.getContainer().classList.toggle('globe', isGlobeProjection(mapProjection));
  const crs = projection?.name ?? 'mercator';
  const tiles: StyleSpecification = continuous
    ? { ...emptyStyle(), projection: mapProjection }
    : appliedMode === 'gl'
    ? projectedStyle(styleSnapshot!, crs, (source) => `ml2drender-source://${styleGeneration}/{z}/{x}/{y}?source=${encodeURIComponent(source)}&${revision}`)
    : {
      version: 8,
      projection: { type: crs },
      sources: { rendered: { type: 'raster', tiles: [`ml2drender://${styleGeneration}/{z}/{x}/{y}?${revision}`], tileSize: TILE_SIZE, maxzoom: TILE_SIZE === 512 ? 22 : 23 } },
      layers: [{ id: 'rendered', type: 'raster', source: 'rendered', paint: { 'raster-fade-duration': 0 } }],
    };
  hoverLayers = [...checkLayers, ...tiles.layers.filter((l) => l.type !== 'background' && l.id !== 'rendered').map((l) => l.id)];
  // Continuous frames already include the overlay. Keep transparent GL layers for hit testing.
  map.setStyle(withOverlay(tiles, overlay(), continuous), { diff: false });
  if (continuous) {
    stopView = continuousView(map, tileWorker, globe ? undefined : rendererCrs(), PIXEL_RATIO, recordRender, status, fail);
  }
}

/** Loads the style input into the render workers, if it changed. */
async function applyStyle(text = styleInput.value): Promise<boolean> {
  const mode = currentMode();
  const continuous = isContinuousMode(mode);
  const sameStyleMode = mode === appliedMode || (mode !== 'globe' && appliedMode !== 'globe' && continuous === isContinuousMode(appliedMode));
  if (ready && text === appliedStyle && sameStyleMode && (!continuous || (workerGeojson === appliedGeojson && (mode === 'globe' || projInput.value.trim() === appliedProjJson)))) {
    appliedMode = mode;
    return true;
  }
  const style: StyleSpecification = JSON.parse(text);
  if (!style || style.version !== 8 || !style.sources || typeof style.sources !== 'object' || Array.isArray(style.sources) || !Array.isArray(style.layers)) {
    throw new Error('Style JSON needs version: 8, a sources object and a layers array.');
  }
  const generation = ++styleGeneration;
  stopView?.();
  stopView = undefined;
  ready = false;
  initMs = undefined;
  resetStats();
  status('Initializing style and WASM…');
  const started = performance.now();
  await rendererModule();
  // One bitmap per camera, so even a slow worker cannot separate points from their basemap.
  const baseStyle = workerStyleForMode(style, mode);
  await tileWorker.init(continuous && checkData !== emptyCollection ? withOverlay(baseStyle, checkData) : baseStyle, continuous);
  workerGeojson = appliedGeojson;
  appliedMode = mode;
  if (generation !== styleGeneration) return false;
  initMs = performance.now() - started;
  updateStats();
  appliedStyle = text;
  styleSnapshot = style;
  margin = tileMargin(style);
  ready = true;
  return true;
}

/** Registers the PROJJSON input (empty: Web Mercator), if it changed, keeping the view's place and scale. */
async function applyProjection() {
  const text = projInput.value.trim();
  if (text === appliedProjJson) return;
  // Applies run serially. Cache only after both the page and GL workers are ready.
  if (!projectionTools) {
    const [tools] = await Promise.all([
      import('./projections'),
      // The .mjs fragment makes GL JS import the worker script as an ES module.
      importScriptInWorkers(`${projectionHandlerUrl}#.mjs`),
    ]);
    projectionTools = tools;
  }
  const { registerProjJson, zoomOffset } = projectionTools;
  const next = text ? registerProjJson(text) : undefined;
  let center = map.getCenter();
  const prevWasProjected = appliedMode !== 'globe' && Boolean(projection);
  const zoom = map.getZoom() - (prevWasProjected && projection ? zoomOffset(projection, center) : 0);
  // GL JS cannot migrate its camera to a CRS without a point for the center (e.g. the far side of a
  // geostationary view): it throws midway through loading the style. Move to the grid's center first.
  if (appliedMode !== 'globe' && next && !next.converter.forward(center.toArray()).every(Number.isFinite)) {
    const mid = next.converter.inverse([next.origin[0] + next.extent / 2, next.origin[1] - next.extent / 2]);
    if (mid.every(Number.isFinite)) {
      center = new LngLat(mid[0], mid[1]);
      map.jumpTo({ center });
    }
  }
  const nextZoom = zoom + (appliedMode !== 'globe' && next ? zoomOffset(next, center) : 0);
  projection = next;
  appliedProjJson = text;
  updateCrsLabel();
  // The projection takes effect with the style; then the same place, at about the same scale.
  if (appliedMode !== 'globe') {
    map.once('style.load', () => map.jumpTo({ center, zoom: Number.isFinite(nextZoom) ? nextZoom : map.getZoom() }));
  }
}

/** Puts the GeoJSON input (empty: nothing) on the overlay, if it changed. */
function applyGeojson() {
  const text = geojsonInput.value.trim();
  if (text === appliedGeojson) return;
  checkData = text ? JSON.parse(text) : emptyCollection;
  appliedGeojson = text;
  if (isContinuousMode(appliedMode)) return;
  const setData = () => (map.getSource('check') as GeoJSONSource | undefined)?.setData(overlay());
  // A style still loading has no sources yet.
  if (!setData()) map.once('style.load', setData);
}

/** Applies the inputs; redraws the tiles if the style or projection changed. */
async function apply() {
  logEl.textContent = '';
  // First, so that a redraw below carries the new overlay; its errors do not hold back the others.
  try {
    applyGeojson();
  } catch (error) {
    fail(error);
  }
  try {
    const mode = currentMode();
    const changed = styleInput.value !== appliedStyle || projInput.value.trim() !== appliedProjJson ||
      mode !== appliedMode || (isContinuousMode(mode) && workerGeojson !== appliedGeojson);
    if (!await applyStyle()) return;
    await applyProjection();
    if (changed) redraw();
  } catch (error) {
    fail(error);
  }
}
// One at a time, so that a slow style load cannot finish after a newer projection.
let applying = Promise.resolve();
const scheduleApply = () => { applying = applying.then(apply); };

// Typing applies the inputs once it pauses.
let debounce: ReturnType<typeof setTimeout> | undefined;
for (const input of [styleInput, projInput, geojsonInput]) {
  input.oninput = () => {
    clearTimeout(debounce);
    debounce = setTimeout(scheduleApply, 500);
  };
}
// The headings open and close their editors.
for (const button of document.querySelectorAll<HTMLButtonElement>('.editor-heading button')) {
  button.onclick = () => {
    const body = document.getElementById(button.getAttribute('aria-controls')!)!;
    body.hidden = !body.hidden;
    button.setAttribute('aria-expanded', String(!body.hidden));
  };
}
map.on('idle', () => {
  if (ready && !stopView && map.isStyleLoaded() && !statusEl.classList.contains('error')) {
    status(`Done · zoom ${map.getZoom().toFixed(2)}`);
  }
});

// Mode changes: queued behind any apply, which may be loading a style.
modeSelect.onchange = () => {
  applying = applying.then(async () => {
    const prevMode = appliedMode;
    const prevCenter = map.getCenter();
    const prevZoom = map.getZoom();
    if (appliedStyle !== undefined && await applyStyle(appliedStyle)) {
      if (projection && projectionTools && (prevMode === 'globe') !== (appliedMode === 'globe')) {
        let center = prevCenter;
        if (appliedMode !== 'globe' && !projection.converter.forward(center.toArray()).every(Number.isFinite)) {
          const mid = projection.converter.inverse([projection.origin[0] + projection.extent / 2, projection.origin[1] - projection.extent / 2]);
          if (mid.every(Number.isFinite)) {
            center = new LngLat(mid[0], mid[1]);
            map.jumpTo({ center });
          }
        }
        const delta = projectionTools.zoomOffset(projection, center);
        const nextZoom = appliedMode === 'globe' ? prevZoom - delta : prevZoom + delta;
        map.once('style.load', () => map.jumpTo({ center, zoom: Number.isFinite(nextZoom) ? nextZoom : map.getZoom() }));
      }
      redraw();
    }
  }).catch(fail);
};

// Presets fill in an input and apply it.
stylePresetSelect.append(...stylePresets.map((p, i) => new Option(p.label, String(i))));
stylePresetSelect.onchange = async () => {
  try {
    styleInput.value = await stylePresets[Number(stylePresetSelect.value)].load();
  } catch (error) {
    fail(error);
    return;
  }
  scheduleApply();
};
projPresetSelect.append(new Option('Web Mercator (no reprojection)', ''), ...projjsonPresets.map((p, i) => new Option(p.label, String(i))));
projPresetSelect.onchange = () => {
  const preset = projPresetSelect.value === '' ? undefined : projjsonPresets[Number(projPresetSelect.value)];
  projInput.value = preset ? JSON.stringify(preset.projjson, null, 2) : '';
  scheduleApply();
};
const geojsonPresets = [
  // Natural Earth 1:50m populated places (~1,250 cities).
  { label: 'Natural Earth populated places', url: 'https://raw.githubusercontent.com/nvkelso/natural-earth-vector/master/geojson/ne_50m_populated_places_simple.geojson' },
  { label: 'Natural Earth countries (polygons)', url: 'https://raw.githubusercontent.com/nvkelso/natural-earth-vector/master/geojson/ne_110m_admin_0_countries.geojson' },
  { label: 'Natural Earth rivers (lines)', url: 'https://raw.githubusercontent.com/nvkelso/natural-earth-vector/master/geojson/ne_50m_rivers_lake_centerlines.geojson' },
  { label: 'None', url: undefined },
];
geojsonPresetSelect.append(...geojsonPresets.map((p, i) => new Option(p.label, String(i))));
geojsonPresetSelect.onchange = async () => {
  const { url } = geojsonPresets[Number(geojsonPresetSelect.value)];
  try {
    geojsonInput.value = url ? await (await fetch(url)).text() : '';
  } catch (error) {
    fail(error);
    return;
  }
  scheduleApply();
};

styleInput.value = await stylePresets[0].load();
scheduleApply();
void geojsonPresetSelect.onchange(new Event('change'));
