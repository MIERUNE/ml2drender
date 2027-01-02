import type { Camera } from './crs.ts';
import type { Engine } from './pane.ts';

export type Layout = 'single' | 'two-up' | 'split' | 'difference';
export interface State {
  layout: Layout;
  /** Key of a style preset, or `custom`. Both maps draw it. */
  style: string;
  globe: boolean;
  /** Key of a CRS preset for the flat map, or empty for Web Mercator. */
  crs: string;
  /** The center that replaces the one in the parameters of `crs`. */
  center?: { lat: number; lng: number };
  /** Draw meridians and parallels on both maps. */
  graticule: boolean;
  /** Mark what the parameters of the projection refer to on both maps. */
  guides: boolean;
  /** Draw equally large circles on the earth as the projection distorts them. */
  distortion: boolean;
  /** Draw Chinese, Japanese and Korean characters with the device's fonts. */
  localFonts: boolean;
  overlapGlyphs: boolean;
  /** Divider position of the split layout, from 0 to 1. */
  divider: number;
  camera: Camera;
  /** The renderer of each map. */
  a: Engine;
  b: Engine;
}

const layouts: readonly Layout[] = ['single', 'two-up', 'split', 'difference'];
const engines: readonly Engine[] = ['continuous', 'webgpu', 'tiles', 'gl'];

export const defaults = (): State => ({
  layout: 'two-up',
  style: 'demotiles',
  globe: false,
  crs: '',
  graticule: false,
  guides: false,
  distortion: false,
  localFonts: true,
  overlapGlyphs: true,
  divider: 0.5,
  camera: { zoom: 1.5, lat: 25, lng: 60 },
  // The reference is on the left. A single map shows B.
  a: 'gl',
  b: 'continuous',
});

export function toHash({ layout, style, globe, crs, center, graticule, guides, distortion, localFonts, overlapGlyphs, divider, camera, a, b }: State): string {
  const { zoom, lat, lng, bearing = 0, pitch = 0, roll = 0 } = camera;
  // Like the links of GL JS, with the roll at the end.
  const turn = [bearing, pitch, roll].map(angle => +angle.toFixed(1));
  while (turn.at(-1) === 0) turn.pop();
  return `#map=${[+zoom.toFixed(2), +lat.toFixed(5), +lng.toFixed(5), ...turn].join('/')}&style=${style}&layout=${layout}&view=${globe ? 'globe' : crs || 'flat'}${center ? `&center=${+center.lat.toFixed(3)}/${+center.lng.toFixed(3)}` : ''}${graticule ? '&graticule=1' : ''}${guides ? '&guides=1' : ''}${distortion ? '&distortion=1' : ''}${localFonts ? '' : '&fonts=server'}${overlapGlyphs ? '' : '&glyphs=late'}` +
    `${layout === 'split' ? `&divider=${+divider.toFixed(3)}` : ''}&a=${a}&b=${b}`;
}

/** Reads a shared link. Anything missing or invalid keeps its default. */
export function fromHash(hash: string, styles: readonly string[], crss: readonly string[] = []): State {
  const state = defaults();
  const params = new URLSearchParams(hash.replace(/^#/, ''));
  const [zoom, lat, lng, ...turn] = (params.get('map') ?? '').split('/').map(Number);
  if ([zoom, lat, lng].every(Number.isFinite) && Math.abs(lat) <= 90) state.camera = { zoom: Math.min(Math.max(zoom, 0), 22), lat, lng };
  const layout = params.get('layout') as Layout;
  if (layouts.includes(layout)) state.layout = layout;
  const style = params.get('style') ?? '';
  if (styles.includes(style)) state.style = style;
  const view = params.get('view') ?? '';
  state.globe = view === 'globe';
  if (crss.includes(view)) state.crs = view;
  // A map in a CRS cannot turn.
  if (!state.crs && turn.length && turn.length <= 3 && turn.every(Number.isFinite)) {
    const [bearing = 0, pitch = 0, roll = 0] = turn;
    Object.assign(state.camera, { bearing, pitch: Math.min(Math.max(pitch, 0), 85), roll });
  }
  const center = (params.get('center') ?? '').split('/').map(Number);
  if (state.crs && center.length === 2 && Math.abs(center[0]) <= 90 && Math.abs(center[1]) <= 180) state.center = { lat: center[0], lng: center[1] };
  state.graticule = params.get('graticule') === '1';
  state.guides = params.get('guides') === '1';
  state.distortion = params.get('distortion') === '1';
  state.localFonts = params.get('fonts') !== 'server';
  state.overlapGlyphs = params.get('glyphs') !== 'late';
  const divider = Number(params.get('divider') ?? NaN);
  if (divider >= 0 && divider <= 1) state.divider = divider;
  for (const side of ['a', 'b'] as const) {
    const engine = params.get(side) as Engine;
    if (engines.includes(engine)) state[side] = engine;
  }
  return state;
}

/** Keep the preferred engine in the URL when the device or view requires a fallback. */
export function activeEngine(engine: Engine, globe: boolean, hasGpu: boolean): Engine {
  if (engine === 'webgpu' && !hasGpu) return 'continuous';
  if (engine === 'tiles' && globe) return 'continuous';
  return engine;
}
