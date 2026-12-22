import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { JSDOM } from 'jsdom';
import { compile } from 'svelte/compiler';
import { createMapSession as createWasm } from '../../../packages/ml2drender/src/index.ts';

const dom = new JSDOM('<main></main>');
for (const key of ['window', 'document', 'Node', 'Element', 'HTMLElement', 'Text', 'Comment', 'Event']) {
  globalThis[key] = dom.window[key];
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true;
const { act, createElement, StrictMode, useLayoutEffect, useRef } = await import('react');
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
const createMapSession = native
  ? (await import('../../../packages/ml2drender-node/src/index.ts')).createMapSession
  : createWasm;
const wasm = native ? undefined : await WebAssembly.compile(readFileSync(new URL(
  '../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url,
)));
const root = document.querySelector('main');
const sessions = [];
const commits = [];
const notices = [];
function create(immutable = false) {
  const session = createMapSession(native ? { immutable } : { wasm, immutable });
  session.subscribe(() => notices.push(session));
  sessions.push(session);
  return session;
}
const overlays = process.argv.includes('--overlays');
// Only the overlay reads the reactive filter when both scopes use the same IDs.
const sources = { g: { type: 'geojson', data: {
  type: 'Feature', id: 1, properties: {}, geometry: { type: 'Point', coordinates: [0, 0] },
} } };
const layers = filter => [{ id: 'points', type: 'circle', source: 'g', filter, paint: { 'circle-color': '#ff0000' } }];
const submitted = promise => { commits.push(promise); };
const snapshot = filter => ({
  view: { center: [0, 0], zoom: 2, width: 16, height: 16 },
  style: {
    version: 8,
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

function ReactMap({ input }) {
  const session = useRef(null);
  useLayoutEffect(() => {
    const instance = create(true);
    session.current = instance;
    return () => instance.dispose();
  }, []);
  useLayoutEffect(() => { submitted(session.current.submit(input)); }, [input]);
  return null;
}

const react = createRoot(root);
const show = id => act(() => react.render(createElement(StrictMode, null,
  createElement(ReactMap, { input: snapshot(['==', ['id'], id]) }))));
await show(1);
assert.deepEqual((await Promise.all(commits)).map(result => result.status), ['disposed', 'applied']);
assert.equal(await sessions[0].render(), undefined);
await checkPixel(sessions[1], true);
for (let i = 0; i < 100; i++) await show(1);
assert.equal(commits.length, 102);
assert.ok((await Promise.all(commits.slice(2))).every(result => result.status === 'unchanged'));
assert.deepEqual(notices, [sessions[1]]);
await show(0);
await checkPixel(sessions[1], false);
await act(() => react.unmount());
assert.equal(await sessions[1].render(), undefined);
console.log('ok: React Strict Mode cleanup, 100 fresh equal inputs and changed filter');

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
await checkPixel(live, true);
app.select(0);
flushSync();
assert.equal((await commits.at(-1)).status, 'applied');
await checkPixel(live, false);
await unmount(app);
assert.equal(await live.render(), undefined);
console.log('ok: Svelte 5 nested edits before initialization, live updates and disposal');
dom.window.close();
