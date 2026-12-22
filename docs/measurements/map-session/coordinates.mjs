// Optional comparison with the camera used by MapLibre GL JS's project and unproject.
// Run with a local checkout of the revision in README.md and its JS dependencies.
import assert from 'node:assert/strict';
import { createRequire, registerHooks } from 'node:module';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import * as wasmApi from '../../../packages/ml2drender/src/index.ts';
import * as nodeApi from '../../../packages/ml2drender-node/src/index.ts';
import { symbolResources } from '../../../packages/ml2drender/tests/symbol-resources.ts';

if (!process.argv[2]) throw new Error('Pass a path to a MapLibre GL JS checkout');
const root = pathToFileURL(process.argv[2] + '/src/');
// Some of GL JS's TypeScript needs transformation beyond Node's type stripping.
const ts = createRequire(root)('typescript');
const hooks = registerHooks({
  load(url, context, next) {
    if (!url.startsWith(root.href) || !url.endsWith('.ts')) return next(url, context);
    const { outputText: source } = ts.transpileModule(readFileSync(new URL(url), 'utf8'), {
      fileName: url, compilerOptions: { target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext },
    });
    return { source, format: 'module', shortCircuit: true };
  },
});
const source = name => import(new URL(name + '.ts', root));
const { createCameraContext } = await source('camera/camera_context');
const { createCameraViewState } = await source('store/camera_view_state');
const { resize, setZoom, setCenter, setBearing } = await source('camera/camera_updates');
const { projectCamera } = await source('camera/project_camera');
const { getCameraMath } = await source('camera/camera_math_factory');
const { LngLat } = await source('geo/lng_lat');
const { getCameraMotions } = await source('camera/camera_motions_factory');
const { Camera } = await source('ui/camera');
const { HandlerInertia } = await source('ui/handler_inertia');
const { TaskQueue } = await source('util/task_queue');
const { createMapStore } = await source('store/map_state');
const { setNow, restoreNow } = await source('util/time_control');
const { getCameraSolver } = await source('camera/camera_solver_factory');
const { LngLatBounds } = await source('geo/lng_lat_bounds');
const { polygonIntersectsBufferedPoint, polygonIntersectsMultiPolygon, polygonIntersectsBufferedMultiLine } =
  await source('util/intersection_tests');
const { offsetLine, translate } = await source('style/query_utils');
const { CollisionIndex, viewportPadding } = await source('symbol/collision_index');
const { default: Point } = createRequire(root)('@mapbox/point-geometry');
const { GeoJSONVT } = createRequire(root)('@maplibre/geojson-vt');
hooks.deregister();

function compareControls(backend, { fitMercatorBounds, transformMercatorView }) {
  const context = createCameraContext({ projection: 'mercator' });
  const solver = getCameraSolver(context);
  const motions = getCameraMotions(context);
  const width = 720, height = 480;
  const viewport = { width, height, pixelRatio: 1.5, margin: 11 };
  const initial = createCameraViewState({ minZoom: -2, maxZoom: 22, minPitch: 0, maxPitch: 85, renderWorldCopies: true });
  const base = resize(initial, context, width, height);
  let transforms = 0, fits = 0, maxCenterError = 0, maxZoomError = 0;
  function compare(actual, expected) {
    // An unwrapped center stays in its world copy when crossing 180 degrees.
    const [lng, lat] = actual.center;
    const delta = lng - expected.center.lng;
    maxCenterError = Math.max(maxCenterError, Math.abs(delta - 360 * Math.round(delta / 360)), Math.abs(lat - expected.center.lat));
    maxZoomError = Math.max(maxZoomError, Math.abs(actual.zoom - expected.zoom));
  }
  for (const [center, zoom] of [[[0, 0], 3], [[139.75, 35.68], 5.25], [[179.75, -20], 6.5]]) {
    for (const bearing of [0, -49, 90, 163]) {
      const view = { ...viewport, center, zoom, bearing };
      const start = setBearing(setCenter(setZoom(base, context, zoom), context, new LngLat(...center)), bearing);
      const camera = projectCamera(start, context);
      for (const from of [[360, 240], [100, 110], [595.75, 269.25]]) {
        const anchor = getCameraMath(camera).screenPointToLocation(camera, context.worldCoordinateHelper, new Point(...from));
        for (const to of [from, [320.25, 192.5]]) {
          for (const [dz, db] of [[0, 0], [1.25, 0], [0, 37], [-0.5, -73]]) {
            const change = { from, to, zoom: zoom + dz, bearing: bearing + db };
            const target = setBearing(setZoom(start, context, change.zoom), change.bearing);
            compare(transformMercatorView(view, change), solver.setLocationAtPoint(target, context, anchor, new Point(...to)));
            transforms++;
          }
        }
      }
    }
  }
  const zero = { top: 0, right: 0, bottom: 0, left: 0 };
  for (const bounds of [[135, 32, 141, 37], [-20, -45, 5, 0], [170, -10, -175, 10], [120, 30, 120, 30]]) {
    const box = LngLatBounds.convert(bounds).adjustAntiMeridian();
    for (const bearing of [0, 37, 90, -122]) {
      for (const padding of [zero, { top: 12, right: 22, bottom: 64, left: 140 }]) {
        for (const maxZoom of [4, 22]) {
          const expected = motions.cameraForBoxAndBearing({ offset: [0, 0], maxZoom }, padding, zero, box, bearing, base, context);
          compare(fitMercatorBounds(bounds, { ...viewport, bearing, padding, maxZoom }), expected);
          fits++;
        }
      }
    }
  }
  console.log({ backend, transforms, fits, maxCenterError, maxZoomError });
  assert.ok(maxCenterError < 1e-7 && maxZoomError < 1e-9);
}

// Drive GL JS's own movement scheduler from a fixed clock, including its
// automatic flight duration and the pan velocity inferred at release.
function compareMotion(backend, { createMercatorMotion }) {
  const motion = createMercatorMotion();
  const queue = new TaskQueue();
  const camera = new Camera({
    store: createMapStore(), minZoom: -2, maxZoom: 22, minPitch: 0, maxPitch: 85,
    bearingSnap: 0, zoomSnap: 0, zoomSnapOffset: 0, renderWorldCopies: true,
    renderLoop: { requestRenderFrame: fn => queue.add(fn), cancelRenderFrame: id => queue.remove(id) },
  });
  const size = { width: 720, height: 480 };
  camera.resize(size.width, size.height, true);
  const degrees = d => Math.abs(d - 360 * Math.round(d / 360));
  let samples = 0, maxDegrees = 0, maxZoomError = 0;
  function compare(command, startMs) {
    for (const part of [0, 0.01, 0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 0.99, 1]) {
      const now = startMs + command.durationMs * part;
      setNow(now);
      queue.run(now);
      const { view, done } = command.sample(now);
      assert.equal(done, part === 1);
      const { lng, lat } = camera.getCenter();
      maxDegrees = Math.max(maxDegrees, degrees(view.center[0] - lng),
        Math.abs(view.center[1] - lat), degrees(view.bearing - camera.getBearing()));
      maxZoomError = Math.max(maxZoomError, Math.abs(view.zoom - camera.getZoom()));
      samples++;
    }
    camera.stop();
  }
  for (const [center, zoom, bearing, target] of [
    [[10, 20], 5, 20, { center: [139, 35], zoom: 9, bearing: -78 }],
    [[179, 1], 6.25, 171, { center: [-174, 1.7], zoom: 3.3, bearing: -169 }],
    [[139.15, 31.9], 5.25, 20, { zoom: 8.75 }],
    [[139.15, 31.9], 5.25, 20, { bearing: -95 }],
    [[-77, 34], 9.25, -163, { center: [157, -30], zoom: 4.25, bearing: 175 }],
    [[0, 0], 9.25, -163, { center: [178, 0], zoom: 4.25, bearing: 175 }],
  ]) {
    for (const method of ['easeTo', 'flyTo']) for (const durationMs of [undefined, 900]) {
      setNow(0);
      camera.jumpTo({ center, zoom, bearing });
      const duration = durationMs === undefined ? {} : { duration: durationMs };
      camera[method]({ ...target, ...duration, essential: true });
      compare(motion[method]({ ...size, center, zoom, bearing }, { ...target, durationMs }, 0), 0);
    }
  }
  for (const bearing of [0, 37]) for (const [dx, dy] of [[40, -20], [240, 32]]) {
    setNow(0);
    const start = { center: [10, 20], zoom: 5, bearing };
    camera.jumpTo(start);
    const inertia = new HandlerInertia(camera);
    inertia.record({ panDelta: new Point(0, 0) });
    setNow(40);
    inertia.record({ panDelta: new Point(dx, dy) });
    const options = inertia._onMoveEnd();
    camera.easeTo({ ...options, essential: true });
    const command = motion.panInertia({ ...size, ...start }, [dx * 25, dy * 25], 40);
    assert.ok(Math.abs(command.durationMs - options.duration) < 1e-9);
    compare(command, 40);
  }
  restoreNow();
  console.log({ backend, motionSamples: samples, maxDegrees, maxZoomError });
  assert.ok(maxDegrees < 1e-7 && maxZoomError < 1e-9);
}

const wasm = await WebAssembly.compile(readFileSync(new URL(
  '../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url,
)));
for (const [backend, api] of [['wasm', wasmApi], ['node', nodeApi]]) {
  compareControls(backend, api);
  compareMotion(backend, api);
  const create = api.createMapSession;
  const loadResource = await symbolResources(create({ wasm }));
  const session = create({ wasm, queryable: true, loadResource });
  for (const projection of ['mercator', 'globe']) {
    let maxPx = 0;
    let maxDegrees = 0;
    let points = 0;
    const style = { version: 8, sources: {}, layers: [], projection: { type: projection } };
    const context = createCameraContext({ projection });
    for (const [center, zoom, bearing] of [[[0, 0], 0, 90], [[139.75, 35.68], 5.25, 37], [[-120, -45], 9.5, -58]]) {
      const view = { center, zoom, bearing, width: 256, height: 192, margin: 5, pixelRatio: 1.5 };
      const result = await session.submit({ style, view });
      assert.equal(result.status, 'applied');
      assert.ok(session.present(await session.render(0), () => {}));
      const map = session.presented.getSnapshot();
      let state = createCameraViewState({ minZoom: -2, maxZoom: 22, minPitch: 0, maxPitch: 85, renderWorldCopies: true });
      state = resize(state, context, view.width, view.height);
      state = setZoom(state, context, zoom);
      state = setCenter(state, context, new LngLat(...center));
      state = setBearing(state, bearing);
      const camera = projectCamera(state, context);
      const math = getCameraMath(camera);
      for (const dx of [-12, 0, 12]) for (const dy of [-9, 0, 9]) {
        const ll = new LngLat(center[0] + dx / 2 ** zoom, center[1] + dy / 2 ** zoom);
        const point = math.locationToScreenPoint(camera, context.worldCoordinateHelper, ll);
        const expected = math.screenPointToLocation(camera, context.worldCoordinateHelper, point);
        const [x, y] = map.project(ll.toArray());
        const [lng, lat] = map.unproject([point.x, point.y]);
        maxPx = Math.max(maxPx, Math.hypot(x - point.x, y - point.y));
        maxDegrees = Math.max(maxDegrees, Math.abs(lng - expected.lng), Math.abs(lat - expected.lat));
        points++;
      }
    }
    console.log({ backend, projection, points, maxPx, maxDegrees });
    assert.ok(maxPx < 1e-6 && maxDegrees < 1e-7);
  }
  // Compare against GL JS's circle intersection predicate in a flat, unpitched
  // view. Include exact tangencies, stroke, box corners and reversed corners.
  const view = { center: [0, 0], zoom: 2, width: 128, height: 128, margin: 11, pixelRatio: 1.5 };
  const style = {
    version: 8, sources: { g: { type: 'geojson', data: { type: 'Point', coordinates: [0, 0] } } },
    layers: [{ id: 'dots', source: 'g', type: 'circle', paint: { 'circle-radius': 4, 'circle-stroke-width': 2 } }],
  };
  assert.equal((await session.submit({ style, view })).status, 'applied');
  assert.ok(session.present(await session.render(0), () => {}));
  const { queryRenderedFeatures } = session.presented.getSnapshot();
  let queries = 0;
  for (let x = 54; x <= 74; x++) for (let y = 54; y <= 74; y++) {
    for (const box of [false, true]) {
      const p = new Point(x, y);
      const polygon = box ? [p, new Point(x + 3, y), new Point(x + 3, y + 2), new Point(x, y + 2), p] : [p];
      const expected = polygonIntersectsBufferedPoint(polygon, new Point(64, 64), 6);
      const geometry = box ? [[x + 3, y + 2], [x, y]] : [x, y];
      assert.equal(queryRenderedFeatures(geometry).features.length, Number(expected), JSON.stringify(geometry));
      queries++;
    }
  }
  console.log({ backend, queries });
  // The vertices are exact multiples of a tile unit at zoom 0, including
  // vertices on the query grid. A hole exercises both directions of containment.
  const rings = [
    [[38, 42], [38, 86], [90, 86], [90, 42], [38, 42]],
    [[54, 56], [74, 56], [74, 72], [54, 72], [54, 56]],
  ];
  const toLngLat = ([x, y]) => [(x - 64) * 360 / 512, Math.atan(Math.sinh((64 - y) * 2 * Math.PI / 512)) * 180 / Math.PI];
  const coordinates = rings.map(ring => ring.map(toLngLat));
  // GL JS evaluates fills in tile coordinates after the tiler winds the rings.
  const data = { type: 'Polygon', coordinates };
  const tile = new GeoJSONVT(data, { extent: 8192 }).getTile(0, 0, 0);
  const area = tile.features[0].geometry.map(ring => ring.map(([x, y]) => new Point(x, y)));
  const inTile = (x, y) => new Point(4096 + 16 * (x - 64), 4096 + 16 * (y - 64));
  const fill = {
    version: 8, sources: { g: { type: 'geojson', data } },
    layers: [{ id: 'area', source: 'g', type: 'fill', paint: { 'fill-antialias': false } }],
  };
  assert.equal((await session.submit({ style: fill, view: { ...view, zoom: 0 } })).status, 'applied');
  assert.ok(session.present(await session.render(0), () => {}));
  const areas = session.presented.getSnapshot().queryRenderedFeatures;
  let fillQueries = 0;
  for (let x = 32; x <= 96; x += 2) for (let y = 36; y <= 92; y += 2) {
    for (const box of [false, true]) {
      const p = inTile(x, y);
      const polygon = box ? [p, inTile(x + 6, y), inTile(x + 6, y + 4), inTile(x, y + 4), p] : [p];
      const expected = polygonIntersectsMultiPolygon(polygon, area);
      const geometry = box ? [[x + 6, y + 4], [x, y]] : [x, y];
      assert.equal(areas(geometry).features.length, Number(expected), JSON.stringify({ backend, geometry }));
      fillQueries++;
    }
  }
  console.log({ backend, fillQueries });

  // Exercise exact tangencies, ends, bends, and a diagonal segment. Match
  // LineStyleLayer.queryIntersectsFeature at 16 tile units per CSS pixel.
  const path = { type: 'LineString', coordinates: [[36, 74], [68, 74], [68, 48], [88, 58]].map(toLngLat) };
  const lineTile = new GeoJSONVT(path, { extent: 8192 }).getTile(0, 0, 0);
  const paths = lineTile.features[0].geometry.map(line => line.map(([x, y]) => new Point(x, y)));
  let lineQueries = 0;
  for (const [cap, join, width, gap, offset, shift] of [
    ['butt', 'miter', 4, 0, 0, [0, 0]],
    ['round', 'round', 8, 0, 6, [2, -4]],
    ['square', 'bevel', 3, 6, -4, [-2, 6]],
  ]) {
    const line = {
      version: 8, sources: { g: { type: 'geojson', data: path } },
      layers: [{ id: 'road', source: 'g', type: 'line',
        layout: { 'line-cap': cap, 'line-join': join },
        paint: { 'line-width': width, 'line-gap-width': gap, 'line-offset': offset, 'line-translate': shift },
      }],
    };
    assert.equal((await session.submit({ style: line, view: { ...view, zoom: 0 } })).status, 'applied');
    // Compare the final paint values. Passing 0 starts a transition from the previous case.
    assert.ok(session.present(await session.render(), () => {}));
    const pick = session.presented.getSnapshot().queryRenderedFeatures;
    const shifted = offset ? offsetLine(paths, offset * 16) : paths;
    const radius = (gap > 0 ? gap + 2 * width : width) * 8;
    for (let x = 28; x <= 100; x += 2) for (let y = 32; y <= 96; y += 2) {
      for (const box of [false, true]) {
        const p = inTile(x, y);
        const polygon = box ? [p, inTile(x + 6, y), inTile(x + 6, y + 4), inTile(x, y + 4), p] : [p];
        const expected = polygonIntersectsBufferedMultiLine(translate(polygon, shift, 'map', 0, 16), shifted, radius);
        const geometry = box ? [[x + 6, y + 4], [x, y]] : [x, y];
        assert.equal(pick(geometry).features.length, Number(expected), JSON.stringify({ backend, cap, geometry }));
        lineQueries++;
      }
    }
  }
  console.log({ backend, lineQueries });
  // Insert known CSS geometry into GL JS's two grids and use its real query
  // path. The renderer obtains the same geometry by laying out the fixture.
  let symbolQueries = 0;
  for (const pixelRatio of [1, 1.5, 2]) for (const line of [false, true]) {
    const reference = new CollisionIndex({ width: 128, height: 128, pitch: 0, cameraToCenterDistance: 192 });
    const c = 64 + viewportPadding;
    if (line) {
      // One centered glyph, 24 px line height and 3 px padding.
      reference.insertCollisionCircles([c, c, 15, 0], 'never', false, 1, 0, 0);
    } else {
      // 8 px icon with 2 px padding, in the ignored grid.
      reference.insertCollisionBox([c - 6, c - 6, c + 6, c + 6], 'never', true, 1, 0, 0);
    }
    const data = line
      ? { type: 'LineString', coordinates: [[6, 64], [122, 64]].map(toLngLat) }
      : { type: 'Point', coordinates: [0, 0] };
    const layout = line
      ? { 'text-field': 'A', 'text-font': ['Test'], 'text-size': 24, 'text-line-height': 1,
          'text-padding': 3, 'symbol-placement': 'line-center' }
      : { 'icon-image': 'square', 'icon-padding': 2, 'icon-ignore-placement': true };
    const labels = {
      version: 8, sprite: 'sheet', glyphs: 'fonts/{fontstack}/{range}.pbf',
      sources: { g: { type: 'geojson', data } }, layers: [{ id: 'label', type: 'symbol', source: 'g', layout }],
    };
    assert.equal((await session.submit({ style: labels, view: { ...view, zoom: 0, pixelRatio } })).status, 'applied');
    assert.ok(session.present(await session.render(0), () => {}));
    const pick = session.presented.getSnapshot().queryRenderedFeatures;
    for (let x = 44; x <= 84; x++) for (let y = 44; y <= 84; y++) {
      for (const box of [false, true]) {
        const p = new Point(x, y);
        const polygon = box ? [p, new Point(x + 3, y), new Point(x + 3, y + 2), new Point(x, y + 2), p] : [p];
        const expected = reference.queryRenderedSymbols(polygon)[1]?.length ?? 0;
        const geometry = box ? [[x, y], [x + 3, y + 2]] : [x, y];
        assert.equal(pick(geometry).features.length, expected, JSON.stringify({ backend, pixelRatio, line, geometry }));
        symbolQueries++;
      }
    }
  }
  console.log({ backend, symbolQueries });
  session.dispose();
}
