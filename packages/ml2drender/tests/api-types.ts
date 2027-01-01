import type { StyleSpecification } from '@maplibre/maplibre-gl-style-spec';
import {
  attachMapCanvas, createCache, createCanvasPresenter, createMapSession, createMercatorMotion, createOverlayCollector,
  FeatureSet, fitMercatorBounds, MapRenderer, transformMercatorView,
  type ClusterFeature, type MapCanvasController, type CanvasPresenter, type DisplaySession, type FeatureQueryResult,
  type FeatureState, type InitOptions, type LayerEdit, type MapImage, type OverlayCollector, type OverlayRegistration,
  type RevisionToken, type SessionDiagnosticCode, type SourceQueryResult, type View, type WorkerMapSession,
} from '../src/index';
import wasm from '@ml2drender/wasm/renderer.wasm';

async function display(session: DisplaySession = createMapSession({ wasm, memoryLimit: 96 << 20 })) {
  const frame = await session.render();
  if (!frame) return;
  // @ts-expect-error Only software frames guarantee synchronous pixels.
  void frame.image;
  const image = await frame.readImage();
  // @ts-expect-error Prepare asynchronously before committing the display.
  session.presentFrame(frame, async () => {});
  const draw: () => void = () => { void image; };
  session.presentFrame(frame, draw);
}

function pick(): FeatureQueryResult | undefined {
  const session = createMapSession({ queryable: true, wasm, overlayErrorPolicy: 'retain-last-valid', retryPolicy: 'manual' });
  const retried: boolean = session.retryFailed();
  void retried;
  const displayed = session.presented.getSnapshot();
  const initial = fitMercatorBounds([170, -10, -170, 10], { width: 640, height: 480, padding: { left: 48 } });
  const moved: View = transformMercatorView(displayed?.view ?? initial, { from: [5, 8], to: [15, 9] });
  const pin: MapImage = { data: new Uint8Array([0, 0, 255, 255]), width: 1, height: 1, pixelRatio: 2 };
  const badge: MapImage = { data: new Uint8Array([1, 2, 3]), sdf: true };
  const token: RevisionToken = Symbol('v1');
  const submitted = session.submit({
    style: { version: 8, sources: {}, layers: [] },
    sourceVersions: { pts: token },
    slots: { 'below-labels': ['place_label', 'road_label'], top: 'water' },
    overlays: [{
      scope: 'pins',
      baseSources: ['openmaptiles'],
      slot: 'below-labels',
      style: { sources: {}, layers: [] },
      sourceVersions: { pts: 1 },
    }],
    view: moved,
    images: { pin, badge },
  });
  void submitted.then((outcome) => {
    if (outcome.status === 'applied' || outcome.status === 'unchanged' || outcome.status === 'rejected') {
      const codes: SessionDiagnosticCode[] = outcome.diagnostics.map(d => d.code);
      void codes;
    }
  });
  // @ts-expect-error Raw image dimensions must be supplied together.
  const incomplete: MapImage = { data: pin.data, width: 1 };
  moved.center[0] = 170;
  const motion = createMercatorMotion();
  const animation = motion.flyTo(displayed?.view ?? initial, moved, 0);
  const sample = animation.sample(16);
  if (sample?.isCurrent()) moved.center = sample.view.center;
  // @ts-expect-error A motion needs an explicit start time.
  motion.easeTo(initial, { zoom: 5 });
  // @ts-expect-error Velocity must include both axes.
  motion.panInertia(moved, [8], 0);
  // @ts-expect-error The original displayed center is immutable.
  if (displayed) displayed.view.center[0] = 170;
  // @ts-expect-error A drag needs both screen coordinates.
  transformMercatorView(initial, { to: [5] });
  const result = displayed?.queryRenderedFeatures([[0, 2], [20, 5]], {
    layers: ['places', { scope: 'search', id: 'pins' }],
    filter: ['==', ['get', 'kind'], 'site'],
  });
  const sourceResult: SourceQueryResult | undefined = displayed?.querySourceFeatures({ scope: 'search', id: 'pts' }, {
    sourceLayer: 'poi',
    filter: ['==', ['get', 'kind'], 'site'],
  });
  const zoom: number | undefined = displayed?.getClusterExpansionZoom('clusters', 42);
  const children: ClusterFeature[] | undefined = displayed?.getClusterChildren({ scope: 'search', id: 'clusters' }, 42);
  const leaves: ClusterFeature[] | undefined = displayed?.getClusterLeaves('clusters', 42, { limit: Infinity, offset: 0 });
  void [sourceResult, zoom, children, leaves];
  // @ts-expect-error A point needs both coordinates.
  displayed?.queryRenderedFeatures([0]);
  session.dispose();
  return result;
}

async function pngResponse() {
  const style: StyleSpecification = await (await fetch('https://example.com/style.json')).json();
  const renderer = await MapRenderer.init(style, { wasm });
  const image = await renderer.renderView({ center: [0, 0], zoom: 0, width: 256, height: 256 });
  const status: [boolean, boolean] = [image.isLoading, image.isFading];
  void status;
  const png: Uint8Array<ArrayBuffer> = await image.toPng();
  return new Response(png, { headers: { 'Content-Type': 'image/png' } });
}

const utm = { type: 'ProjectedCRS', name: 'WGS 84 / UTM zone 54N' /* ... */ };
// The CRS as registered with GL JS's `addProjection`, on the same tile grid.
const crs = { name: 'EPSG:32654', projjson: utm, tileMatrixSet: { origin: [-2000000, 6000000] as [number, number], extentAtZoom0: 4000000 } };

async function readonlyInputs(renderer: MapRenderer, center: readonly [number, number], featureState: readonly FeatureState[]) {
  const utmRenderer = renderer.projected(crs);
  const point = utmRenderer.project(center);
  await renderer.renderTile({ z: 0, x: 0, y: 0 }, { featureState });
  return point && utmRenderer.unproject(point);
}
void readonlyInputs;

async function projectedPngs(renderer: MapRenderer): Promise<Uint8Array<ArrayBuffer>[]> {
  const utmRenderer = renderer.projected(crs);
  const box = await utmRenderer.render({ bbox: [300000, 3900000, 400000, 4000000], size: 512 });
  await utmRenderer.render({ bbox: [300000, 3900000, 400000, 4000000], width: 512, height: 256 });
  const tile = await utmRenderer.renderTile({ z: 3, x: 4, y: 2, tileSize: 512 });
  // The same camera as `renderer.renderView`.
  const view: Parameters<MapRenderer['renderView']>[0] = { center: [139.76, 35.68], zoom: 4, width: 512, height: 512 };
  const camera = await utmRenderer.renderView(view);
  const encoded: Uint8Array<ArrayBuffer> = await utmRenderer.renderEncoded(view, { jpeg: 85 });
  void encoded;
  await renderer.renderEncoded(view, { webp: 80 });
  // @ts-expect-error JPEG requires a quality.
  await renderer.renderEncoded(view, 'jpeg');
  return Promise.all([box.toPng(), tile.toWebp(), tile.toWebp(80), tile.toJpeg(80), camera.toPng()]);
}

async function sourceTile(renderer: MapRenderer): Promise<Response> {
  const mvt = await renderer.projected(crs).getTile({ source: 'openmaptiles', z: 3, x: 4, y: 2 });
  // @ts-expect-error A source's tile is addressed by its tile index, not a box.
  await renderer.projected(crs).getTile({ source: 'openmaptiles', bbox: [300000, 3900000, 400000, 4000000], width: 512, height: 512 });
  return new Response(mvt, { headers: { 'Content-Type': 'application/vnd.mapbox-vector-tile' } });
}

function glStyle(renderer: MapRenderer): StyleSpecification {
  // The style for GL JS, from tiles a Worker serves with `getTile`.
  return renderer.projected(crs).toStyle({ tiles: (source) => `https://example.com/${source}/{z}/{x}/{y}` });
}

async function mercatorPngs(renderer: MapRenderer): Promise<Uint8Array<ArrayBuffer>[]> {
  const tile = await renderer.renderTile({ z: 3, x: 7, y: 3 }, { globalState: { theme: 'dark' } });
  const tokyo = await renderer.render(
    { bbox: [139.5, 35.5, 140, 36], size: 1024 },
    { featureState: [{ source: 'openmaptiles', sourceLayer: 'poi', id: 42, state: { selected: true } }] },
  );
  return Promise.all([tile.toPng(), tokyo.toPng()]);
}

async function wrongPath(renderer: MapRenderer) {
  // @ts-expect-error An unknown operator.
  await MapRenderer.init({ version: 8, sources: {}, layers: [] }, { sourceFilters: { roads: ['is', 'a', 1] } });
  // @ts-expect-error A CRS box renders with `projected(crs).render`.
  await renderer.renderView({ bbox: [300000, 3900000, 400000, 4000000], width: 512, height: 512 });
  // @ts-expect-error A Mercator camera renders with `renderView`.
  await renderer.projected(crs).render({ center: [0, 0], zoom: 0, width: 256, height: 256 });
  // @ts-expect-error A box is sized by either `size` or `width` and `height`.
  await renderer.projected(crs).render({ bbox: [300000, 3900000, 400000, 4000000], size: 512, width: 512, height: 512 });
  // @ts-expect-error `width` needs `height`.
  await renderer.projected(crs).render({ bbox: [300000, 3900000, 400000, 4000000], width: 512 });
  // @ts-expect-error A CRS is PROJJSON, not a PROJ string.
  renderer.projected({ ...crs, projjson: '+proj=utm +zone=54 +ellps=GRS80' });
}

async function webpBytes(renderer: MapRenderer): Promise<Uint8Array<ArrayBuffer>> {
  return (await renderer.renderView({ center: [0, 0], zoom: 0, width: 256, height: 256 })).toWebp();
}

const customResourceLoader: InitOptions = {
  loadResource: async (url, signal) => new Uint8Array(await (await fetch(url, { signal })).arrayBuffer()),
};
const missingResourceLoader: InitOptions = { loadResource: async () => null };
const bufferLoader: InitOptions = { loadResource: async (url) => (await fetch(url)).arrayBuffer() };
void bufferLoader;
const resourceErrors: InitOptions = {
  onResourceError: ({ url, kind, message }) => { const text: string = url + message; const raster: boolean = kind === 'raster'; void [text, raster]; },
};
const progressiveOptions: InitOptions = {
  wasm,
  cache: { ttlMs: Infinity, tiles: 'lru' },
  symbolFadeDuration: 300,
  onInvalidate: () => {},
  onError: (err) => { void err; },
};
void [customResourceLoader, missingResourceLoader, resourceErrors, progressiveOptions];

async function ergonomicsApi(renderer: MapRenderer, signal: AbortSignal) {
  const edits: LayerEdit[] = [
    { type: 'paint', id: 'bg', property: 'background-color', value: '#000' },
    { type: 'layout', id: 'bg', property: 'visibility', value: 'visible' },
    { type: 'filter', id: 'fill', filter: null },
    { type: 'zoom-range', id: 'fill', min: 0, max: 14 },
  ];
  await renderer.editLayers(edits);
  await renderer.setPaintProperty('bg', 'background-color', '#fff');
  await renderer.setLayoutProperty('bg', 'visibility', 'none');
  await renderer.setFilter('fill', ['==', ['get', 'k'], 1]);
  await renderer.setLayerZoomRange('fill', 2, null);
  await renderer.setStyle({ version: 8, sources: {}, layers: [] });
  const proj = renderer.projected(crs);
  const xy: [number, number] | null = proj.project([139.76, 35.68]);
  const ll: [number, number] | null = xy ? proj.unproject(xy) : null;
  void ll;
  await proj.getTile({ source: 'openmaptiles', z: 3, x: 4, y: 2 }, { signal });
  await renderer.renderView({ center: [0, 0], zoom: 0, width: 16, height: 16 }, { signal });
  renderer.dispose();
}
void ergonomicsApi;

MapRenderer.init({ version: 8, sources: {}, layers: [] }, { wasm });
// @ts-expect-error The style must be an object; fetch a style URL first.
MapRenderer.init('https://example.com/style.json', { wasm });
// @ts-expect-error Style Spec version must be 8.
MapRenderer.init({ version: 7, sources: {}, layers: [] });

async function sharedRender(style: StyleSpecification) {
  using shared = createCache({ styleBytes: 16 << 20, glyphBytes: 4 << 20 });
  const r = await MapRenderer.init(style, {wasm, memoryLimit: 96 << 20, cache: {ttlMs: 0, shared}});
  try {
    return await r.renderTile({z: 0, x: 0, y: 0});
  } finally {
    r.dispose();
  }
}

function collectedOverlays() {
  const collector: OverlayCollector = createOverlayCollector();
  const reg: OverlayRegistration = collector.register(
    { scope: 'pins', style: { sources: {}, layers: [] } },
    { order: 1, key: 'pins' },
  );
  const stop = collector.subscribe(list => { void list.length; });
  reg.set({ scope: 'pins', style: { sources: {}, layers: [] } });
  const overlays = collector.getSnapshot();
  stop();
  reg.dispose();
  collector.dispose();
  return overlays;
}
void collectedOverlays;

function browserHost(canvas: HTMLCanvasElement, worker?: WorkerMapSession) {
  const session = createMapSession({ wasm });
  const presenter: CanvasPresenter = createCanvasPresenter(canvas);
  const controller: MapCanvasController = attachMapCanvas(session, canvas, {
    pixelPan: true,
    onViewChange(next) { void next.zoom; },
    onResize(size) { void size.pixelRatio; },
  });
  if (worker) {
    const wm = worker.presented.getSnapshot();
    const s: Promise<SourceQueryResult> | undefined = wm?.querySourceFeatures('pts');
    const z: Promise<number> | undefined = wm?.getClusterExpansionZoom('clusters', 1);
    const c: Promise<ClusterFeature[]> | undefined = wm?.getClusterChildren('clusters', 1);
    const l: Promise<ClusterFeature[]> | undefined = wm?.getClusterLeaves('clusters', 1, { limit: Infinity });
    const r: Promise<boolean> = worker.retryFailed();
    void [s, z, c, l, r];
  }
  controller.scheduleDraw();
  controller.dispose();
  presenter.dispose();
  session.dispose();
}
void browserHost;

function editSites(features: FeatureSet['data']['features']) {
  const sites = FeatureSet.from(features, { key: ['line', 'code'] as const });
  const id = sites.idOf({ line: 'A', code: 1 });
  const site = sites.get(id);
  if (!site) return;
  const moved = sites.update(id, { ...site, geometry: { type: 'Point', coordinates: [139, 35] } });
  const restored: FeatureSet = moved.remove(id).insert(site);
  const source: StyleSpecification['sources'][string] = { type: 'geojson', data: restored.data };
  // @ts-expect-error Select a row by its displayed ID.
  sites.get({ line: 'A', code: 1 });
  // @ts-expect-error The session transfer format is private.
  sites.transfer(moved);
  return source;
}
