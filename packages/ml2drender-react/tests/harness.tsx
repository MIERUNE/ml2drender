// Page driven by map.test.ts. It counts sessions and submissions around the real renderer.
import { type Crs, type MapSnapshot, type StyleSpecification, type SubmitOutcome } from '@ml2drender/wasm';
import { createBrowserSession } from '@ml2drender/wasm/browser';
import { Activity, memo, StrictMode, Suspense, use, useLayoutEffect, useState } from 'react';
import { flushSync } from 'react-dom';
import { createRoot } from 'react-dom/client';
import { Map, Marker, Overlay, type Camera, type OverlayProps } from '../src/index.ts';

const POINT = [0, 0] as const;
const square = (r: number) => ({
  type: 'geojson' as const,
  data: { type: 'Polygon' as const, coordinates: [[[-r, -r], [r, -r], [r, r], [-r, r], [-r, -r]]] },
});
const base = (color: string, globe = false): StyleSpecification => ({
  version: 8,
  ...(globe && { projection: { type: 'globe' } }),
  sources: { label: square(2) },
  layers: [
    { id: 'land', type: 'background', paint: { 'background-color': color } },
    { id: 'label', type: 'fill', source: 'label', paint: { 'fill-color': '#ffff00' } },
  ],
});
const styles = { white: base('#ffffff'), black: base('#000000'), globe: base('#ffffff', true) };
const sources = { area: square(5) };
const fill = (color: string): OverlayProps['layers'] => [
  { id: 'fill', type: 'fill', source: 'area', paint: { 'fill-color': color, 'fill-antialias': false } }];
const fills: Record<string, OverlayProps['layers']> = {
  red: fill('#ff0000'), blue: fill('#0000ff'), green: fill('#00ff00'), broken: fill('not a color'),
};
const remoteSources: OverlayProps['sources'] = { area: { type: 'geojson', data: 'https://example.test/area.json' } };
const dotSources: OverlayProps['sources'] = { at: { type: 'geojson', data: { type: 'Point', coordinates: [...POINT] } } };
const dotLayers: OverlayProps['layers'] = [
  { id: 'dot', type: 'circle', source: 'at', paint: { 'circle-radius': 6, 'circle-color': '#ff00ff' } }];
const makeOrtho = (): Crs => ({
  projjson: {
    type: 'ProjectedCRS',
    base_crs: { datum: { ellipsoid: { semi_major_axis: 6378137, inverse_flattening: 298.257223563 } } },
    conversion: {
      method: { name: 'Orthographic' },
      parameters: [
        { name: 'Latitude of natural origin', value: 0 },
        { name: 'Longitude of natural origin', value: 0 },
      ],
    },
  },
  tileMatrixSet: { origin: [-2e7, 2e7] as [number, number], extentAtZoom0: 4e7 },
});

export interface HarnessState {
  mounted: boolean;
  base: keyof typeof styles;
  crs: 'none' | 'ortho';
  overlays: { id: string; color?: string; order?: number; slot?: string }[];
  dot: boolean;
  suspended: boolean;
  hidden: boolean;
  locked: boolean;
  still: boolean;
  /** Leave the session and its outcomes to the defaults. */
  plain: boolean;
  webgpu?: 'main' | 'worker';
  retain: boolean;
  remote: boolean;
  markerLng: number;
  /** Unrelated counter to trigger parent re-renders without changing map inputs. */
  tick: number;
}

const stats = { requests: 0, offline: false, created: 0, disposed: 0, bystander: 0, viewSubmitted: 0, submitted: [] as string[][], outcomes: [] as SubmitOutcome[] };
let state: HarnessState = {
  mounted: true, base: 'white', crs: 'none', overlays: [], dot: false, suspended: false, hidden: false, locked: false, still: false, plain: false, retain: false, remote: false, markerLng: 0, tick: 0,
};
let update: (state: HarnessState) => void;
let camera: Camera;
let moveTo: (view: Camera) => void;

function createSession() {
  const execution = new URLSearchParams(location.search).get('execution') as 'main' | 'worker';
  const session = createBrowserSession({ execution, immutable: true, overlayErrorPolicy: state.retain ? 'retain-last-valid' : 'reject',
    onError() {},
    async loadResource() {
      stats.requests++;
      if (stats.offline) throw new Error('offline');
      return new TextEncoder().encode(JSON.stringify(square(5).data));
    },
  });
  stats.created++;
  return {
    ...session,
    submit(next: MapSnapshot) {
      stats.submitted.push([...next.overlays ?? []].map(overlay => overlay.scope));
      return session.submit(next);
    },
    submitView(view: MapSnapshot['view']) {
      stats.viewSubmitted++;
      return session.submitView(view);
    },
    dispose() {
      stats.disposed++;
      session.dispose();
    },
  };
}

const never = new Promise<void>(() => {});
const Pending = () => { use(never); return null; };
const Bystander = memo(() => { stats.bystander++; return null; });

function CameraMap({ state }: { state: HarnessState }) {
  const [view, setView] = useState<Camera>({ center: [0, 0], zoom: 4 });
  camera = view;
  moveTo = setView;
  return (
    <>
      <Bystander />
      <Map style={styles[state.base]} crs={state.crs === 'ortho' ? makeOrtho() : undefined} slots={{ belowLabel: 'label' }} view={view} createSession={state.plain ? undefined : createSession}
        sessionOptions={state.webgpu ? { renderer: 'webgpu', execution: state.webgpu } : undefined}
        projection={state.base === 'globe' ? 'globe' : 'mercator'}
        onViewChange={state.still ? undefined : next => { if (!state.locked) setView(next); }}
        onSubmit={state.plain ? undefined : outcome => stats.outcomes.push(outcome)} canvasStyle={{ width: 400, height: 300 }}>
        {state.overlays.map(({ id, color = id, order, slot }) =>
          <Overlay key={id} scope={id} order={order} slot={slot} sources={sources} layers={fills[color]} globalState={{ tag: id }} />)}
        {state.remote && <Overlay scope="remote" sources={remoteSources} layers={fills.red} />}
        {state.dot && <Overlay scope="dot" order={99} sources={dotSources} layers={dotLayers} />}
        {state.dot && <Marker lngLat={[state.markerLng, 0]}><i id="marker" style={{ display: 'block', width: 2, height: 2 }} /></Marker>}
      </Map>
    </>
  );
}

function Harness() {
  const [current, setCurrent] = useState(state);
  useLayoutEffect(() => { update = setCurrent; }, []);
  return (
    <Activity mode={current.hidden ? 'hidden' : 'visible'}>
      <Suspense fallback="waiting">
        {current.mounted && <CameraMap state={current} />}
        {current.suspended && <Pending />}
      </Suspense>
    </Activity>
  );
}

const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
const canvas = () => document.querySelector('canvas')!;

const harness = {
  stats,
  camera: () => camera,
  setView(next: Camera) { flushSync(() => moveTo(next)); },
  hasMarker: () => !!document.getElementById('marker'),
  set(next: Partial<HarnessState>) {
    state = { ...state, ...next };
    flushSync(() => update(state));
  },
  /** Color at CSS pixels from the canvas center, with alpha as #rrggbbaa on request. */
  pixel(dx = 0, dy = 0, withAlpha = false) {
    const el = canvas(), ratio = el.width / el.clientWidth;
    const data = el.getContext('2d')!.getImageData((200 + dx) * ratio, (150 + dy) * ratio, 1, 1).data;
    return '#' + [...data.slice(0, withAlpha ? 4 : 3)].map(v => v.toString(16).padStart(2, '0')).join('');
  },
  wheel(...deltas: number[]) {
    for (const deltaY of deltas) {
      canvas().dispatchEvent(new WheelEvent('wheel', { deltaY, clientX: 200, clientY: 150, bubbles: true, cancelable: true }));
    }
  },
  /** Whether the map takes a wheel event from the page. */
  takesWheel: () => !canvas().dispatchEvent(new WheelEvent('wheel', { deltaY: 1, bubbles: true, cancelable: true })),
  /** Largest distance between the marker and the dot drawn at the same coordinate, over painted frames. */
  async markerDrift(frames: number) {
    const channel = new MessageChannel();
    let drift = 0, moved = 0, last = '';
    for (let i = 0; i < frames; i++) {
      // Zooming about a corner moves the dot.
      canvas().dispatchEvent(new WheelEvent('wheel', { deltaY: i % 20 < 10 ? 20 : -20, clientX: 1, clientY: 1, cancelable: true }));
      await frame();
      // After this frame's callbacks, when the browser has painted.
      await new Promise(resolve => { channel.port1.onmessage = resolve; channel.port2.postMessage(0); });
      const el = canvas(), ratio = el.width / el.clientWidth;
      const { data, width } = el.getContext('2d')!.getImageData(0, 0, el.width, el.height);
      let x = 0, y = 0, n = 0;
      for (let p = 0; p < data.length; p += 4) {
        if (data[p] === 255 && data[p + 1] === 0 && data[p + 2] === 255) {
          x += p / 4 % width + .5; y += Math.floor(p / 4 / width) + .5; n++;
        }
      }
      if (!n) throw new Error('The dot left the canvas');
      const box = document.getElementById('marker')!.getBoundingClientRect();
      drift = Math.max(drift, Math.hypot(box.x + box.width / 2 - x / n / ratio, box.y + box.height / 2 - y / n / ratio));
      const position = `${box.x},${box.y}`;
      if (position !== last) moved++;
      last = position;
    }
    return { drift, moved };
  },
};
export type Harness = typeof harness;
declare global { interface Window { harness: Harness } }
window.harness = harness;

createRoot(document.getElementById('root')!).render(<StrictMode><Harness /></StrictMode>);
