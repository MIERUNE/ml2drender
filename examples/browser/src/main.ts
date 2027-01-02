import { setWorkerUrl, type StyleSpecification } from 'maplibre-gl';
import 'maplibre-gl/dist/maplibre-gl.css';
import workerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?worker&url';
import { createCatalog } from './catalog.ts';
import { adjustable, type Camera, type Center, centerOf, convertCamera, covers, crsPresets, hasMarks, loadCrs, marksOf, maxLatitude, presetFor, projectionOf, recenter, type Turn, turnsAround, within } from './crs.ts';
import { Difference } from './difference.ts';
import { distortionSvg, indicatrices, webMercator } from './distortion.ts';
import { guide, guideSvg, type Marks } from './guide.ts';
import { type Engine, Pane, type Report } from './pane.ts';
import type { Crs } from './projections.ts';
import { activeEngine, fromHash, type Layout, toHash } from './state.ts';
import { stylePresets, withGraticule } from './styles.ts';

setWorkerUrl(workerUrl);
type Side = 'a' | 'b';
const sides = ['a', 'b'] as const;
const $ = <T extends HTMLElement>(selector: string, root: ParentNode = document) => root.querySelector<T>(selector)!;
// In the order of `stylePresets`. The graticule is an option here, not a style.
const presetKeys = ['demotiles', '', 'gsi', 'liberty'];
const keys = presetKeys.filter(Boolean);
let custom: string | undefined;
const state = fromHash(location.hash, keys, crsPresets.map(({ key }) => key));
/** The loaded CRS of `state.crs`, around `state.center`. */
let crs: Crs | undefined;
/** Drag the parameters of the projection instead of the map. */
let adjusting = false;
/** Whether the maps zoom around the middle of the screen, where the center of the projection is while it is adjusted. */
let centered = false;
const projectionName = () => state.globe ? 'globe' : crs?.name ?? 'mercator';

const compile = async () => WebAssembly.compileStreaming(fetch($<HTMLLinkElement>('#renderer-wasm').href));
const wasm = compile();
const stage = $('#stage');
const editor = $('#editor');
const problem = $('p', editor);
let debounce: ReturnType<typeof setTimeout> | undefined;

const texts = new Map<string, Promise<string>>();
function styleText(): Promise<string> {
  const { style } = state;
  if (style === 'custom') return Promise.resolve(custom!);
  let text = texts.get(style);
  if (!text) {
    text = stylePresets[presetKeys.indexOf(style)].load();
    texts.set(style, text);
    text.catch(() => texts.delete(style));
  }
  return text;
}

/** Why a side that should use WebGPU draws on the CPU for now. */
const gpuError: Partial<Record<Side, string>> = {};
const engineOf = (side: Side) => activeEngine(state[side], state.globe, !!navigator.gpu && !gpuError[side]);
const ms = (value: number) => value < 1000 ? `${value.toFixed(0)} ms` : `${(value / 1000).toFixed(1)} s`;
function showReport(side: Side, { message, error, skipped, missing, loadedMs, frameMs }: Report) {
  const output = $('.stats', $(`#top-${side}`));
  output.classList.toggle('error', !!error);
  const parts: (string | Node)[] = [];
  const add = (label: string, value: number) => {
    const b = document.createElement('b');
    b.textContent = ms(value);
    parts.push(parts.length ? ' · ' : '', `${label} `, b);
  };
  if (!error && loadedMs !== undefined) add('Loaded in', loadedMs);
  if (!error && frameMs !== undefined) add(state[side] === 'tiles' && !state.globe ? 'Tile' : 'Frame', frameMs);
  if (!parts.length) parts.push(message);
  if (skipped?.length) parts.push(' · Skipped ' + skipped.length + (skipped.length === 1 ? ' layer' : ' layers'));
  if (!error && state[side] === 'webgpu' && engineOf(side) !== 'webgpu') {
    const reason = gpuError[side] ?? 'This browser does not support it';
    parts.push(` · WebGPU unavailable: ${reason}`);
  }
  if (missing) parts.push(' · Some downloads failed, retrying');
  output.title = missing ?? skipped?.join('\n') ?? '';
  output.replaceChildren(...parts);
}

const panes = Object.fromEntries(sides.map(side =>
  [side, new Pane(side, $('.map', $(`#pane-${side}`)), wasm, report => showReport(side, report))])) as Record<Side, Pane>;

const turnOf = (map: Pane['map']): Required<Turn> => ({ bearing: map.getBearing(), pitch: map.getPitch(), roll: map.getRoll() });
const isTurned = () => Object.values(turnOf(panes.b.map)).some(angle => Math.abs(angle) >= 0.05);

// Either map can be moved. The other follows without reporting back.
let following = false;
for (const side of sides) {
  const { map } = panes[side];
  map.jumpTo({ center: [state.camera.lng, state.camera.lat], zoom: state.camera.zoom });
  // While the projection changes, the two cameras do not mean the same place.
  const settled = (pane: Pane) => pane.projection === projectionName();
  map.on('move', () => {
    const other = panes[side === 'a' ? 'b' : 'a'];
    if (following || !settled(panes[side]) || !settled(other)) return;
    following = true;
    other.map.jumpTo({ center: map.getCenter(), zoom: map.getZoom(), ...turnOf(map) });
    following = false;
  });
  map.on('moveend', () => {
    if (following || !settled(panes[side])) return;
    const { lat, lng } = map.getCenter();
    state.camera = { zoom: map.getZoom(), lat, lng, ...turnOf(map) };
    save();
  });
}

// B is always on screen.
const showZoom = () => { $('#zoom').textContent = `Zoom ${panes.b.map.getZoom().toFixed(2)}`; };
panes.b.map.on('move', showZoom);
showZoom();

const turnPanel = $<HTMLDetailsElement>('#turn');
const turnInputs = [...turnPanel.querySelectorAll('input')];
function showTurn() {
  const turn = turnOf(panes.b.map);
  const parts: string[] = [];
  for (const input of turnInputs) {
    const angle = `${Math.round(turn[input.name as keyof Turn])}°`.replace('-0°', '0°');
    input.value = angle.slice(0, -1);
    input.nextElementSibling!.textContent = angle;
    if (angle !== '0°') parts.push(`${input.previousElementSibling!.textContent} ${angle}`);
  }
  $('summary', turnPanel).textContent = parts.join(' · ') || 'Turn';
  showDistortion();
}
turnPanel.oninput = () => panes.b.map.jumpTo(Object.fromEntries(turnInputs.map(input => [input.name, input.valueAsNumber])));
$('button', turnPanel).onclick = () => panes.b.map.easeTo({ bearing: 0, pitch: 0, roll: 0 });
/** The circles are drawn on the page, which knows only maps seen from above with north up. */
function showDistortion() {
  const button = $<HTMLButtonElement>('#distortion');
  button.disabled = state.globe || isTurned();
  button.ariaPressed = String(state.distortion && !button.disabled);
}
panes.b.map.on('move', showTurn);

const save = () => history.replaceState(null, '', toHash(state));
const visible = (side: Side) => side === 'b' || state.layout !== 'single';

// A device can be lost for a moment, as after sleep or a driver reset. Start it again at once, then
// draw on the CPU between two later attempts. Give up after that: each attempt reloads the map.
const GPU_RETRY_MS = [0, 5000, 30_000];
const gpuRetry: Partial<Record<Side, { failures: number; at: number; timer?: ReturnType<typeof setTimeout> }>> = {};
function recoverGpu(side: Side, { message }: Error) {
  const last = gpuRetry[side];
  const failures = last && performance.now() - last.at < 60_000 ? last.failures : 0;
  const retry = gpuRetry[side] = { failures: failures + 1, at: performance.now(), timer: undefined as ReturnType<typeof setTimeout> | undefined };
  const wait = GPU_RETRY_MS[failures];
  if (wait !== 0) gpuError[side] = message;
  if (wait) {
    retry.timer = setTimeout(() => {
      delete gpuError[side];
      apply([side]);
    }, wait);
  }
  apply([side]);
}

function forgetGpuFailures(side: Side) {
  clearTimeout(gpuRetry[side]?.timer);
  delete gpuRetry[side];
  delete gpuError[side];
}

async function draw(side: Side) {
  if (!visible(side)) return panes[side].clear();
  const { style } = state;
  try {
    const parsed: StyleSpecification = JSON.parse(await styleText());
    if (state.style !== style) return;
    if (parsed?.version !== 8 || !parsed.sources || !Array.isArray(parsed.layers)) throw new Error('A style needs version 8, sources and layers.');
    await panes[side].show(state.graticule ? withGraticule(parsed) : parsed, engineOf(side), {
      onGpuFailure(error) {
        recoverGpu(side, error);
      },
      localFonts: state.localFonts, overlapGlyphs: state.overlapGlyphs, globe: state.globe,
      crs: state.globe ? undefined : crs, camera: () => state.camera, peer: panes[side === 'a' ? 'b' : 'a'].map,
    });
  } catch (error) {
    showReport(side, { message: error instanceof Error ? error.message : String(error), error: true });
  }
}

const catalogPanel = $('#catalog');
const catalog = createCatalog(catalogPanel, wasm, projection => {
  catalogPanel.hidePopover();
  if (projection !== projectionOf(state.crs)) void setProjection(false, presetFor(projection, state.camera).key);
});
catalogPanel.addEventListener('toggle', event => { if ((event as ToggleEvent).newState === 'open') catalog.opened(state.crs); });

let difference: Difference | undefined;
function compare() {
  const shown = state.layout === 'difference';
  try {
    if (shown) difference ??= new Difference($<HTMLCanvasElement>('#difference'));
  } catch (error) {
    showReport('b', { message: String(error), error: true });
  }
  difference?.setBackdrop(state.globe);
  sides.forEach((side, i) => {
    const pane = panes[side];
    pane.onPicture = shown ? picture => difference?.update(i as 0 | 1, picture) : undefined;
    if (shown) pane.repeatPicture();
  });
}

function showSet(name: string, detail: string) {
  $('#set').classList.toggle('custom', !!state.center);
  $('#set span').textContent = name;
  $('#set small').textContent = detail;
}
const degrees = (value: number, positive: string, negative: string) => `${Math.abs(value).toFixed(1)}°${value < 0 ? negative : positive}`;
const describe = ({ lat, lng }: Center) =>
  [...(adjustable(state.crs) === 'center' ? [degrees(lat, 'N', 'S')] : []), degrees(lng, 'E', 'W')].join(' ');

/** What to mark in `shown`. The center itself matters only to change it. */
function marksIn(shown: Crs | undefined): Marks | undefined {
  if (state.globe || !shown || !hasMarks(state.crs)) return undefined;
  const marks = marksOf(state.crs, shown.definition, state.center ?? centerOf(state.crs));
  if (stage.dataset.adjusts) return marks;
  return marks.meridian || marks.radius || marks.bearing !== undefined || marks.distances ? { ...marks, point: false } : undefined;
}
const badge = (side: Side) => engineOf(side) === 'webgpu' ? 'GPU' : engineOf(side) === 'gl' ? 'GL' : 'CPU';

function sync() {
  stage.dataset.layout = state.layout;
  stage.style.setProperty('--x', `${state.divider * 100}%`);
  $('#divider').ariaValueNow = String(Math.round(state.divider * 100));
  for (const [id, value] of [['layout', state.layout], ['projection', state.globe ? 'globe' : 'flat']]) {
    for (const button of document.querySelectorAll<HTMLButtonElement>(`#${id} button[data-value]`)) button.ariaPressed = String(button.dataset.value === value);
  }
  const projection = projectionOf(state.crs);
  $('#crs').textContent = projection.name;
  const code = (key: string) => !key ? 'EPSG:3857' : key.includes(':') ? key : '';
  const sets = $<HTMLSelectElement>('#parameters');
  sets.replaceChildren(...projection.presets.map(({ key, name }) => new Option(code(key) ? `${name} (${code(key)})` : name, key, false, !state.center && key === state.crs)));
  if (state.center) sets.prepend(new Option('Custom', 'custom', false, true));
  sets.disabled = sets.length === 1;
  const set = projection.presets.find(({ key }) => key === state.crs)!;
  showSet(state.center ? 'Custom' : set.name, state.center ? describe(state.center) : code(set.key));
  sets.title = state.center ? `Parameter set: based on ${set.name}` : ['Parameter set', set.detail].filter(Boolean).join(': ');
  const adjusts = adjustable(state.crs);
  const tool = $('#tool');
  tool.hidden = !adjusts;
  tool.dataset.adjusts = adjusts;
  const active = adjusting && adjusts && !state.globe;
  if (active) stage.dataset.adjusts = adjusts; else delete stage.dataset.adjusts;
  for (const button of tool.querySelectorAll<HTMLButtonElement>('button')) button.ariaPressed = String((button.dataset.tool === 'adjust') === !!active);
  const adjust = $('[data-tool=adjust]', tool);
  adjust.title = adjust.ariaLabel = adjusts === 'center' ? 'Drag or double-click to change the center of the projection' : 'Drag or double-click to change the central meridian';
  for (const side of sides) for (const gesture of ['dragPan', 'doubleClickZoom', 'boxZoom'] as const) panes[side].map[gesture][active ? 'disable' : 'enable']();
  if (centered !== (!!active && turnsAround(state.crs))) {
    centered = !centered;
    for (const side of sides) for (const gesture of ['scrollZoom', 'touchZoomRotate'] as const) {
      const handler = panes[side].map[gesture];
      // It keeps its options while it is enabled.
      handler.disable();
      handler.enable(centered ? { around: 'center' } : undefined);
    }
  }
  catalog.select(state.crs);
  $<HTMLOptionElement>('#style option[value=custom]').hidden = custom === undefined;
  $<HTMLSelectElement>('#style').value = state.style;
  $<HTMLInputElement>('#fonts').checked = state.localFonts;
  $<HTMLInputElement>('#early').checked = state.overlapGlyphs;
  $('#graticule').ariaPressed = String(state.graticule);
  const guides = $<HTMLButtonElement>('#guides');
  const hasGuides = !!marksIn(crs);
  guides.disabled = !hasGuides || !!active;
  guides.ariaPressed = String(hasGuides && (state.guides || !!active));
  guides.title = active ? 'Guides: always shown while the projection is adjusted' : hasGuides ? 'Guides: standard lines and distances of the projection' : 'Guides: none for this projection';
  turnPanel.hidden = !state.globe && !!state.crs;
  showTurn();
  $('#edit').ariaPressed = String(!editor.hidden);
  for (const side of sides) {
    const bar = $(`#top-${side}`);
    const engine = engineOf(side);
    $(`#pane-${side}`).classList.toggle('globe', state.globe);
    $<HTMLSelectElement>('.engine', bar).value = engine;
    const gpu = $<HTMLOptionElement>('option[value=webgpu]', bar);
    gpu.disabled = !navigator.gpu;
    gpu.textContent = gpu.disabled ? 'WebGPU unavailable' : 'WebGPU · preview';
    $<HTMLOptionElement>('option[value=tiles]', bar).disabled = state.globe;
    bar.dataset.engine = engine;
    $('.side', bar).textContent = badge(side);
  }
  showGuide();
  save();
}

// Resizing first lets each map draw at its new size right away.
function apply(redraw: readonly Side[]) {
  sync();
  for (const side of sides) if (visible(side)) panes[side].map.resize();
  compare();
  for (const side of redraw) void draw(side);
}

for (const side of sides) {
  const bar = $(`#top-${side}`);
  bar.append($<HTMLTemplateElement>('#pane-bar').content.cloneNode(true));
  $('.engine', bar).onchange = event => {
    forgetGpuFailures(side);
    state[side] = (event.target as HTMLSelectElement).value as Engine;
    apply([side]);
  };
}
const styleSelect = $<HTMLSelectElement>('#style');
styleSelect.append(...keys.map(key => new Option(stylePresets[presetKeys.indexOf(key)].label, key)), new Option('Custom style', 'custom'));
styleSelect.onchange = () => {
  state.style = styleSelect.value;
  apply(sides);
  if (!editor.hidden) void fillEditor();
};
$('#fonts').onchange = event => { state.localFonts = (event.target as HTMLInputElement).checked; apply(sides); };
$('#early').onchange = event => { state.overlapGlyphs = (event.target as HTMLInputElement).checked; apply(sides); };
$('#reload').onclick = () => apply(sides);
$('#graticule').onclick = () => { state.graticule = !state.graticule; apply(sides); };

$('#distortion').onclick = () => { state.distortion = !state.distortion; sync(); };
$('#guides').onclick = () => { state.guides = !state.guides; sync(); };

document.addEventListener('pointerdown', event => {
  const options = $<HTMLDetailsElement>('#options');
  if (!options.contains(event.target as Node)) options.open = false;
});

// The icon inside a button can be the target.
const pressed = (event: Event) => (event.target as Element).closest('button') ?? undefined;
$('#layout').onclick = event => {
  const layout = pressed(event)?.dataset.value as Layout | undefined;
  if (!layout || layout === state.layout) return;
  const wasSingle = state.layout === 'single';
  state.layout = layout;
  apply(wasSingle || layout === 'single' ? ['a'] : []);
};
$('#projection').onclick = event => {
  const value = pressed(event)?.dataset.value;
  if (!value || (value === 'globe') === state.globe) return;
  void setProjection(value === 'globe', state.crs, state.center);
};

$('#parameters').onchange = event => void setProjection(false, (event.target as HTMLSelectElement).value);

const mapSize = () => Math.min(panes.b.map.getContainer().clientWidth, panes.b.map.getContainer().clientHeight);
let change = 0;
async function setProjection(globe: boolean, key: string, center?: Center) {
  const current = ++change;
  try {
    let next = key ? await loadCrs(key) : undefined;
    if (next && center) next = await recenter(key, next, center, true);
    let camera = await convertCamera(state.camera, state.globe ? undefined : crs, globe ? undefined : next, mapSize());
    if (current !== change) return;
    if (adjusting && !globe && turnsAround(key)) camera = { ...camera, ...(center ?? centerOf(key)) };
    crs = next;
    Object.assign(state, { globe, crs: key, center, camera });
    apply(sides);
  } catch (error) {
    if (current !== change) return;
    sync();
    showReport('b', { message: error instanceof Error ? error.message : String(error), error: true });
  }
}

/** Where the maps are, with the middle of the screen in the units of `plane`. */
function view(plane: Crs) {
  const { map, projection } = panes.b;
  // The map is late when its projection changes. In a drag it keeps the old one.
  const camera = projection === plane.name ? { ...map.getCenter(), zoom: map.getZoom() } : state.camera;
  // The grid of a CRS is 512 pixels wide at zoom 0.
  return { camera, middle: drag?.middle ?? plane.converter.forward([camera.lng, camera.lat]), unit: plane.extent / (512 * 2 ** camera.zoom) };
}

/** Marks what the parameters refer to, and the distances from a center that keeps them. A drag of the parameters needs them. */
function showGuide() {
  const distorted = state.distortion && !state.globe && !isTurned();
  const plane = crs ?? webMercator;
  const { middle, unit } = view(plane);
  const shown = drag?.next ?? plane;
  const found = state.guides || stage.dataset.adjusts ? marksIn(crs && shown) : undefined;
  const marks = found && guide(shown, found);
  const drawn = new Map<string, string>();
  for (const side of sides) {
    const { clientWidth: width, clientHeight: height } = panes[side].map.getContainer();
    const size = `${width} ${height}`;
    // Both maps are often as large.
    if (!drawn.has(size)) drawn.set(size, (distorted ? distortionSvg(indicatrices(shown, middle, unit, width, height)) : '') +
      (marks ? guideSvg(marks, middle, unit, width, height) : ''));
    document.querySelector(`#pane-${side} .guide`)!.innerHTML = drawn.get(size)!;
  }
}
for (const type of ['move', 'resize'] as const) panes.b.map.on(type, showGuide);

$('#tool').onclick = event => {
  const tool = pressed(event)?.dataset.tool;
  if (!tool) return;
  adjusting = tool === 'adjust';
  if (adjusting && !state.globe && turnsAround(state.crs)) {
    // A drag keeps the center of the projection where it is on the screen.
    state.camera = { ...state.camera, ...(state.center ?? centerOf(state.crs)) };
    const { lng, lat, zoom } = state.camera;
    panes.b.map.jumpTo({ center: [lng, lat], zoom });
  }
  sync();
};

// In a drag of the parameters the plane keeps its place on the screen, and the earth moves in it.
let drag: { pointer: number; x: number; y: number; middle: number[]; key: string; from: Crs; next?: Crs; wide: number; moved: boolean } | undefined;
const round = (value: number) => +value.toFixed(3);
const wrap = (lng: number) => (lng % 360 + 540) % 360 - 180;
/** The camera at the middle of the drag in `next`. */
const cameraIn = (next: Crs, middle: number[]): Camera => {
  const [lng, lat] = next.converter.inverse(middle);
  return { lng, lat, zoom: panes.b.map.getZoom() };
};
/** Takes the state's center, from `from`. The maps keep what they have loaded. */
function adoptCenter(key: string, from: Crs, cameraOf: (next: Crs) => Camera) {
  const current = ++change;
  recenter(key, from, state.center!, true).then(next => {
    // Another projection was chosen meanwhile.
    if (current !== change) return;
    crs = next;
    state.camera = cameraOf(next);
    sync();
    for (const side of sides) {
      $(`#pane-${side}`).classList.remove('stale');
      if (visible(side) && !panes[side].adopt(next, () => state.camera)) void draw(side);
    }
  });
}
function endDrag() {
  if (!drag) return;
  const { key, from, moved, middle } = drag;
  drag = undefined;
  if (moved) adoptCenter(key, from, next => cameraIn(next, middle));
}
for (const side of sides) {
  const area = $('.map', $(`#pane-${side}`));
  area.addEventListener('pointerdown', event => {
    // A second finger zooms.
    if (drag) return endDrag();
    if (!stage.dataset.adjusts || !crs || !event.isPrimary || event.button) return;
    area.setPointerCapture(event.pointerId);
    const { lng, lat } = state.camera;
    const [middle, beside] = [lng, lng + 0.01].map(l => crs!.converter.forward([l, lat]));
    // How wide a degree of longitude is on the screen, against one at the equator of Web Mercator.
    const wide = Math.hypot(beside[0] - middle[0], beside[1] - middle[1]) / 0.01 * 360 / crs.extent;
    drag = { pointer: event.pointerId, x: event.clientX, y: event.clientY, middle, wide, key: state.crs, from: crs, moved: false };
  });
  area.addEventListener('pointermove', event => {
    if (event.pointerId !== drag?.pointer) return;
    const { x, y, from, key, wide } = drag;
    const [dx, dy] = [event.clientX - x, event.clientY - y];
    if (!dx && !dy) return;
    // The grid of a CRS is as wide as Web Mercator's.
    const scale = 360 / (512 * 2 ** panes.b.map.getZoom());
    const { lat, lng } = state.center ?? centerOf(key);
    const both = adjustable(key) === 'center';
    const most = maxLatitude(key);
    // Near a pole a step to the side would be a full turn.
    const turned = lng - dx * scale / Math.max(both ? Math.cos(lat * Math.PI / 180) : wide, 0.25);
    Object.assign(drag, { x: event.clientX, y: event.clientY });
    const center = { lat: both ? round(Math.min(Math.max(lat + dy * scale, -most), most)) : 0, lng: round(wrap(turned)) };
    const { middle } = drag;
    recenter(key, from, center).then(next => {
      if (!drag) return;
      const camera = cameraIn(next, middle);
      // The middle of the screen has to stay on the map, not in the gap of a cone.
      const [px, py] = next.converter.forward([camera.lng, camera.lat]);
      if (!(Math.hypot(px - middle[0], py - middle[1]) < from.extent * 1e-7)) return;
      drag.moved = true;
      drag.next = next;
      state.center = center;
      showSet('Custom', describe(center));
      for (const side of sides) if (visible(side)) $(`#pane-${side}`).classList.toggle('stale', !panes[side].preview(next, camera));
      showGuide();
    });
  });
  // Takes the parameters to a place at once, and the maps with them.
  area.addEventListener('dblclick', event => {
    if (!stage.dataset.adjusts || !crs) return;
    const { left, top, width, height } = area.getBoundingClientRect();
    const { camera, middle, unit } = view(crs);
    const clicked = [middle[0] + (event.clientX - left - width / 2) * unit, middle[1] - (event.clientY - top - height / 2) * unit];
    const [east, lat] = crs.converter.inverse(clicked);
    // Outside the map there is nowhere to go.
    const [x, y] = crs.converter.forward([east, lat]);
    if (!(Math.hypot(x - clicked[0], y - clicked[1]) < unit)) return;
    const lng = wrap(east);
    const both = adjustable(state.crs) === 'center';
    const most = maxLatitude(state.crs);
    state.center = { lat: both ? round(Math.min(Math.max(lat, -most), most)) : 0, lng: round(lng) };
    adoptCenter(state.crs, crs, () => ({ lng, lat: both ? lat : camera.lat, zoom: camera.zoom }));
  });
  area.addEventListener('pointerup', event => { if (event.pointerId === drag?.pointer) endDrag(); });
  area.addEventListener('pointercancel', event => { if (event.pointerId === drag?.pointer) endDrag(); });
}

const divider = $('#divider');
const moveDivider = (value: number) => {
  state.divider = Math.min(Math.max(value, 0), 1);
  stage.style.setProperty('--x', `${state.divider * 100}%`);
  divider.ariaValueNow = String(Math.round(state.divider * 100));
};
divider.onpointerdown = event => divider.setPointerCapture(event.pointerId);
divider.onpointermove = event => {
  if (!divider.hasPointerCapture(event.pointerId)) return;
  const { left, width } = stage.getBoundingClientRect();
  moveDivider((event.clientX - left) / width);
};
divider.onpointerup = save;
divider.onkeydown = event => {
  const step = { ArrowLeft: -0.02, ArrowRight: 0.02 }[event.key];
  if (step) { moveDivider(state.divider + step); save(); }
};

let code: Promise<ReturnType<typeof import('./editor.ts').createEditor>> | undefined;
async function fillEditor() {
  clearTimeout(debounce);
  problem.textContent = '';
  try {
    code ??= import('./editor.ts').then(({ createEditor }) => createEditor($('#code'), edited));
    code.catch(() => { code = undefined; });
    const { style } = state;
    const [view, text] = await Promise.all([code, styleText()]);
    if (style === state.style) view.setText(text);
  } catch (error) {
    problem.textContent = String(error);
  }
}
const toggleEditor = () => {
  editor.hidden = !editor.hidden;
  if (!editor.hidden) void fillEditor();
  apply([]);
};
$('#edit').onclick = toggleEditor;
$('button', editor).onclick = toggleEditor;
function edited(text: string) {
  clearTimeout(debounce);
  debounce = setTimeout(() => {
    try {
      JSON.parse(text);
    } catch (error) {
      problem.textContent = (error as Error).message;
      return;
    }
    problem.textContent = '';
    custom = text;
    state.style = 'custom';
    apply(sides);
  }, 500);
}

// A shared link already has the CRS's zoom.
if (state.crs) {
  try {
    crs = await loadCrs(state.crs);
    if (!adjustable(state.crs)) state.center = undefined;
    if (state.center) crs = await recenter(state.crs, crs, state.center, true);
    // Around another center, the area of the original parameters says nothing about the zoom.
    if (!state.center || !covers(crs, state.camera)) state.camera = within(crs, state.camera, mapSize());
  } catch {
    state.crs = '';
    state.center = undefined;
  }
}
apply(sides);
