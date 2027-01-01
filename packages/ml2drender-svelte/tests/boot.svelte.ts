import { FeatureSet, type StyleSpecification } from '@ml2drender/wasm';
import { flushSync, mount } from 'svelte';
import type { Camera } from '../src/index.ts';
import Harness from './Harness.svelte';
import type { HarnessApi, HarnessState, HarnessStats } from './types.ts';

const stats: HarnessStats = { created: 0, disposed: 0, bystander: 0, submitted: [], outcomes: [] };

// Count every walk over a whole set, including reads of `data.features`.
let featureReads = 0;
const { features } = FeatureSet.prototype;
FeatureSet.prototype.features = function () {
  featureReads++;
  return features.call(this);
};
const site = (id: number, lng: number, lat: number) => ({
  type: 'Feature' as const, id, properties: {}, geometry: { type: 'Point' as const, coordinates: [lng, lat] },
});
let sites: FeatureSet, previousSites: FeatureSet;
function showSites(next: FeatureSet) {
  previousSites = sites;
  sites = next;
  flushSync(() => {
    (props.customStyle!.sources.sites as { data: unknown }).data = next.data;
  });
}

const props = $state<{ state: HarnessState; view: Camera; customStyle?: StyleSpecification }>({
  state: {
    mounted: true,
    base: 'white',
    globe: false,
    crs: 'none',
    overlays: [],
    dot: false,
    locked: false,
    still: false,
    plain: false,
    retain: false,
    markerLng: 0,
  },
  view: { center: [0, 0], zoom: 4 },
  customStyle: undefined,
});

mount(Harness, {
  target: document.getElementById('app')!,
  props: {
    get state() { return props.state; },
    get view() { return props.view; },
    set view(v) { props.view = v; },
    get customStyle() { return props.customStyle; },
    set customStyle(s) { props.customStyle = s; },
    stats,
  },
});

const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
const canvas = () => document.querySelector('canvas')!;

const harness: HarnessApi = {
  stats,
  camera: () => ({ center: [...props.view.center], zoom: props.view.zoom, bearing: props.view.bearing }),
  set(next: Partial<HarnessState>) {
    flushSync(() => {
      Object.assign(props.state, next);
    });
  },
  setView(next: Camera) {
    flushSync(() => {
      props.view = next;
    });
  },
  /** Enable a mutable `$state` style so tests can verify nested property mutation without cloning. */
  useMutableStyle(color: string) {
    flushSync(() => {
      props.customStyle = {
        version: 8,
        sources: {},
        layers: [{ id: 'land', type: 'background', paint: { 'background-color': color } }],
      };
    });
  },
  /** Mutate nested `$state` paint color in place without replacing the style object. */
  mutateStyleColor(color: string) {
    flushSync(() => {
      const layer = props.customStyle!.layers[0] as { paint: Record<string, unknown> };
      layer.paint['background-color'] = color;
    });
  },
  useFeatureSet(count: number) {
    sites = FeatureSet.from(Array.from({ length: count }, (_, i) => i ? site(i, 90 + i % 80, i % 60) : site(0, 0, 0)));
    flushSync(() => {
      props.customStyle = {
        version: 8,
        sources: { sites: { type: 'geojson', data: sites.data } },
        layers: [
          { id: 'land', type: 'background', paint: { 'background-color': '#ffffff' } },
          { id: 'label', type: 'circle', source: 'sites', paint: { 'circle-radius': 6, 'circle-color': '#ff00ff' } },
        ],
      };
    });
  },
  moveSite: (lng: number) => showSites(sites.update(0, site(0, lng, 0))),
  undoSite: () => showSites(previousSites),
  featureReads: () => featureReads,
  /** Mutate nested `$state` `view.center[0]` in place without replacing the view object. */
  mutateCenterLng(lng: number) {
    flushSync(() => {
      (props.view.center as [number, number])[0] = lng;
    });
  },
  /** Color at CSS pixels from the canvas center (`rgba` alpha returned as #rrggbbaa when `withAlpha`). */
  pixel(dx = 0, dy = 0, withAlpha = false) {
    const el = canvas(), ratio = el.width / el.clientWidth;
    const data = el.getContext('2d')!.getImageData((200 + dx) * ratio, (150 + dy) * ratio, 1, 1).data;
    const count = withAlpha ? 4 : 3;
    return '#' + [...data.slice(0, count)].map(v => v.toString(16).padStart(2, '0')).join('');
  },
  hasMarker: () => !!document.getElementById('marker'),
  wheel(...deltas: number[]) {
    for (const deltaY of deltas) {
      canvas().dispatchEvent(new WheelEvent('wheel', { deltaY, clientX: 200, clientY: 150, bubbles: true, cancelable: true }));
    }
  },
  takesWheel: () => !canvas().dispatchEvent(new WheelEvent('wheel', { deltaY: 1, bubbles: true, cancelable: true })),
  async markerDrift(frames: number) {
    const channel = new MessageChannel();
    let drift = 0, moved = 0, last = '';
    for (let i = 0; i < frames; i++) {
      canvas().dispatchEvent(new WheelEvent('wheel', { deltaY: i % 20 < 10 ? 20 : -20, clientX: 1, clientY: 1, cancelable: true }));
      await frame();
      await new Promise(resolve => { channel.port1.onmessage = resolve; channel.port2.postMessage(0); });
      const el = canvas(), ratio = el.width / el.clientWidth;
      const { data, width } = el.getContext('2d')!.getImageData(0, 0, el.width, el.height);
      let x = 0, y = 0, n = 0;
      for (let p = 0; p < data.length; p += 4) {
        if (data[p] === 255 && data[p + 1] === 0 && data[p + 2] === 255) {
          x += p / 4 % width + 0.5;
          y += Math.floor(p / 4 / width) + 0.5;
          n++;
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

window.harness = harness;
