import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { JSDOM } from 'jsdom';
import { compile } from 'svelte/compiler';
import * as wasmApi from '../../../packages/ml2drender/src/index.ts';
import { symbolResources } from '../../../packages/ml2drender/tests/symbol-resources.ts';

const dom = new JSDOM('<main></main>');
for (const key of ['window', 'document', 'Node', 'Element', 'HTMLElement', 'Text', 'Comment', 'Event', 'customElements']) {
  globalThis[key] = dom.window[key];
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;
const { act, createElement, StrictMode, useLayoutEffect, useRef, useState, useSyncExternalStore } = await import('react');
const { createRoot } = await import('react-dom/client');
const { mount, unmount, flushSync } = await import('svelte');
const component = new URL('./Map.svelte', import.meta.url);
const hook = registerHooks({
  load(url, context, next) {
    if (url !== component.href) return next(url, context);
    const { js } = compile(readFileSync(component, 'utf8'), { filename: 'Map.svelte', generate: 'client' });
    return { format: 'module', source: js.code, shortCircuit: true };
  },
});
const { default: SvelteMap } = await import(component);
hook.deregister();

const native = process.argv.includes('--native');
const { createMapSession, transformMercatorView } = native
  ? await import('../../../packages/ml2drender-node/src/index.ts')
  : wasmApi;
const wasm = native ? undefined : await WebAssembly.compile(readFileSync(new URL(
  '../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url,
)));
const root = document.querySelector('main');
const sessions = [];
const commits = [];
const notices = [];
function create(immutable = false) {
  const session = createMapSession({ immutable, queryable: true, wasm, loadResource });
  session.subscribe(() => notices.push(session));
  sessions.push(session);
  return session;
}
const overlays = process.argv.includes('--overlays');
const type = ['symbol', 'line', 'fill'].find(kind => process.argv.includes('--' + kind)) ?? 'circle';
const loadResource = type === 'symbol' ? await symbolResources(createMapSession({ wasm })) : undefined;
// Only the overlay reads the reactive filter when both scopes use the same IDs.
const geometry = {
  circle: { type: 'Point', coordinates: [0, 0] },
  symbol: { type: 'Point', coordinates: [0, 0] },
  fill: { type: 'Polygon', coordinates: [[[-2, -2], [2, -2], [2, 2], [-2, 2], [-2, -2]]] },
  line: { type: 'LineString', coordinates: [[-2, 0], [2, 0]] },
}[type];
const sources = { g: { type: 'geojson', data: {
  type: 'Feature', id: 1, properties: {}, geometry,
} } };
const layers = filter => [{
  id: 'points', type, source: 'g', filter,
  ...(type === 'symbol'
    ? { layout: { 'icon-image': 'square' } }
    : { paint: { [type + '-color']: '#ff0000', ...(type === 'line' && { 'line-width': 4 }) } }),
}];
const submitted = promise => { commits.push(promise); };
const snapshot = (filter, center = [0, 0]) => ({
  view: { center, zoom: 2, width: 16, height: 16 },
  style: {
    version: 8,
    ...(type === 'symbol' && { sprite: 'sheet' }),
    sources, layers: layers(overlays ? false : filter),
  },
  overlays: overlays ? [{ scope: 'points', style: { sources, layers: layers(filter) } }] : undefined,
});
async function checkPixel(session, visible) {
  const frame = await session.render(0);
  let drawn = false;
  session.present(frame, image => {
    const i = (8 * 16 + 8) * 4;
    assert.deepEqual([...image.data.subarray(i, i + 4)], visible ? [255, 0, 0, 255] : [0, 0, 0, 0]);
    drawn = true;
  });
  assert.ok(drawn);
}

function Marker({ store }) {
  const map = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const hit = map?.queryRenderedFeatures([8, 8]).features[0];
  return map && createElement('output', { 'data-hit': hit?.id, 'data-scope': hit?.scope },
    `${map.revision} @ ${map.project([0, 0])?.join(',')}`);
}

function ReactMap({ input }) {
  const session = useRef(null);
  const [store, setStore] = useState(null);
  useLayoutEffect(() => {
    const instance = create(true);
    session.current = instance;
    setStore(instance.presented);
    return () => instance.dispose();
  }, []);
  useLayoutEffect(() => { submitted(session.current.submit(input)); }, [input]);
  return store && createElement(Marker, { store });
}

function marker() {
  const output = root.querySelector('output');
  if (output) {
    const visible = output.textContent.startsWith('1 @');
    assert.equal(output.dataset.hit, visible ? '1' : undefined);
    assert.equal(output.dataset.scope, visible && overlays ? 'points' : undefined);
  }
  return output?.textContent;
}
function drag(session) {
  const baseline = session.presented.getSnapshot().view;
  return x => transformMercatorView(baseline, { from: [8, 8], to: [x, 8] });
}
const react = createRoot(root);
const show = (id, center) => act(() => react.render(createElement(StrictMode, null,
  createElement(ReactMap, { input: snapshot(['==', ['id'], id], center) }))));
await show(1);
assert.deepEqual((await Promise.all(commits)).map(result => result.status), ['disposed', 'applied']);
assert.equal(await sessions[0].render(), undefined);
assert.equal(marker(), undefined);
await act(() => checkPixel(sessions[1], true));
assert.equal(marker(), '1 @ 8,8');
for (let i = 0; i < 100; i++) await show(1);
assert.equal(commits.length, 102);
assert.ok((await Promise.all(commits.slice(2))).every(result => result.status === 'unchanged'));
assert.deepEqual(notices, [sessions[1]]);
// Delay the React commit by one presentation. A rejected proposal has no
// effect and the eventual drag uses all four CSS pixels from pointer down.
const reactDrag = drag(sessions[1]);
const rejected = reactDrag(6);
await act(() => checkPixel(sessions[1], true));
assert.equal(marker(), '1 @ 8,8');
const accepted = reactDrag(4);
assert.equal(accepted.center[0], 2 * rejected.center[0]);
await show(0, accepted.center);
assert.equal((await commits.at(-1)).status, 'applied');
assert.equal(marker(), '1 @ 8,8');
await act(() => checkPixel(sessions[1], false));
assert.equal(marker(), '2 @ 4,8');
assert.equal(commits.length, 103);
await act(() => react.unmount());
assert.equal(await sessions[1].render(), undefined);
console.log('ok: React Strict Mode, 100 fresh equal inputs and useSyncExternalStore marker');

commits.length = notices.length = 0;
const app = mount(SvelteMap, { target: root, props: { create, snapshot, submitted } });
flushSync();
const live = sessions.at(-1);
// Mutate twice while the initial publication is still pending.
app.select(2);
app.select(1);
flushSync();
assert.deepEqual((await Promise.all(commits)).map(result => result.status), ['superseded', 'applied']);
assert.deepEqual(notices, [live]);
assert.equal(marker(), undefined);
await checkPixel(live, true);
flushSync();
assert.equal(marker(), '1 @ 8,8');
app.select(0);
const svelteDrag = drag(live);
app.pan(svelteDrag(6).center);
app.pan(svelteDrag(4).center);
flushSync();
assert.equal((await commits.at(-1)).status, 'applied');
assert.equal(marker(), '1 @ 8,8');
await checkPixel(live, false);
flushSync();
assert.equal(marker(), '2 @ 4,8');
assert.equal(commits.length, 3);
await unmount(app);
assert.equal(await live.render(), undefined);
console.log('ok: Svelte 5 nested edits, $presented marker and disposal');
dom.window.close();
