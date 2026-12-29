import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {JSDOM} from 'jsdom';
import {compileModule} from 'svelte/compiler';
import {fixture, counted, view, snapshot, paint, filter} from './fixture.mjs';
import {same, updater} from './update.mjs';

const [, , renderer, assets] = process.argv;
const dom = new JSDOM('<main></main>');
globalThis.window = dom.window;
globalThis.document = dom.window.document;
globalThis.IS_REACT_ACT_ENVIRONMENT = true;
const {act, createElement, StrictMode, useLayoutEffect} = await import('react');
const {createRoot} = await import('react-dom/client');
const {flushSync} = await import('svelte');

// Compile just the effect module, without a project build or a generated file.
const file = new URL('./binding.svelte.js', import.meta.url);
const hook = registerHooks({load(url, context, next) {
    if (url !== file.href) return next(url, context);
    const source = compileModule(readFileSync(file, 'utf8'), {filename: 'binding.svelte.js', generate: 'client'});
    return {format: 'module', source: source.js.code, shortCircuit: true};
}});
const {watch} = await import(file);
hook.deregister();

const props = () => ({paint: paint(5), filter: filter(1), globalState: {selectedId: 1}});

async function recovery(f) {
    const {map, counts, reset} = await counted(f);
    try {
        const apply = updater(map, f.initial);
        const initial = Buffer.from((await map.renderView(view)).data);
        reset();
        await assert.rejects(apply(snapshot(f.base, paint('invalid'), filter(2))), /circle-radius/);
        assert.equal(counts.batches, 1);
        assert.equal(await apply(f.initial), 'unchanged');
        assert.ok(initial.equals(Buffer.from((await map.renderView(view)).data)));
        reset();
        assert.equal(await apply(f.base), 'style');
        const removed = Buffer.from((await map.renderView(view)).data);
        assert.ok(!initial.equals(removed));
        assert.ok(removed.equals(Buffer.from(await f.fresh(f.base))));
        assert.equal(await apply(f.initial), 'style');
        assert.ok(initial.equals(Buffer.from((await map.renderView(view)).data)));
        assert.equal(counts.replacements, 2);
    } finally {
        map.dispose();
    }
}

async function setup(f) {
    const {map, counts, reset} = await counted(f);
    const apply = updater(map, f.initial);
    let active = props().globalState;
    let image = (await map.renderView(view, {globalState: active})).data;
    let previous = image;
    reset();
    let commits = 0;
    let done = Promise.resolve();
    function commit(values) {
        commits++;
        const next = snapshot(f.base, values.paint, values.filter);
        const globalState = values.globalState;
        done = done.then(async () => {
            const update = await apply(next);
            if (update === 'unchanged' && same(globalState, active)) return;
            image = (await map.renderView(view, {globalState})).data;
            active = globalState;
        });
    }
    async function check(values) {
        await done;
        const reference = await f.fresh(snapshot(f.base, values.paint, values.filter), {globalState: values.globalState});
        assert.ok(Buffer.from(image).equals(Buffer.from(reference)), 'binding failed fresh comparison');
        assert.ok(!Buffer.from(image).equals(Buffer.from(previous)), 'change must be visible');
        previous = image;
    }
    return {map, counts, reset, commit, check, flush: () => done, commits: () => commits};
}

async function react(f) {
    const session = await setup(f);
    const root = createRoot(document.querySelector('main'));
    function Adapter(values) {
        useLayoutEffect(() => { session.commit(values); });
        return null;
    }
    function render(values) {
        act(() => root.render(createElement(StrictMode, null, createElement(Adapter, values))));
    }
    try {
        render(props());
        await session.flush();
        const mounted = session.commits();
        assert.equal(mounted, 2);
        for (let i = 0; i < 100; i++) {
            render(props());
            await session.flush();
        }
        assert.equal(session.commits() - mounted, 100);
        assert.equal(session.counts.calls, 0);
        const changed = {...props(), paint: paint(11)};
        render(changed);
        await session.check(changed);
        assert.equal(session.counts.batches, 1);
        assert.equal(session.counts.replacements, 0);
        const selected = {...changed, globalState: {selectedId: 2}};
        session.reset();
        render(selected);
        await session.check(selected);
        assert.equal(session.counts.batches + session.counts.replacements, 0);
        assert.ok(session.counts.calls > 0);
    } finally {
        act(() => root.unmount());
        session.map.dispose();
    }
}

async function svelte(f) {
    const session = await setup(f);
    const {values, release} = watch(props(), session.commit);
    try {
        flushSync();
        await session.flush();
        assert.equal(session.counts.calls, 0);
        values.filter[2] = 3;
        values.filter[2] = 2;
        flushSync();
        await session.check({...props(), filter: filter(2)});
        assert.equal(session.commits(), 2);
        assert.equal(session.counts.batches, 1);
        assert.equal(session.counts.bytes, 64);
        session.reset();
        values.paint['circle-radius'] = 11;
        values.filter[2] = 1;
        flushSync();
        await session.check({...props(), paint: paint(11)});
        assert.equal(session.counts.batches, 1);
        assert.equal(session.counts.replacements, 0);
        assert.ok(session.counts.bytes > 100);
    } finally {
        release();
        session.map.dispose();
    }
}

for (const name of ['liberty', 'americana']) {
    const f = await fixture(renderer, assets, name);
    await recovery(f);
    await react(f);
    await svelte(f);
    console.log(name + ' recovery, React Strict Mode, 100 equal updates, paint, state and Svelte nested edits passed');
}
dom.window.close();
