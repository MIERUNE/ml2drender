import assert from 'node:assert/strict';
import {fixture, counted, view, snapshot, paint, filter} from './fixture.mjs';
import {updater} from './update.mjs';

const [, , renderer, assets] = process.argv;
if (!renderer || !assets) throw Error('Expected paths to ml2drender and the style directory');
const warm = 12, samples = 100;
const scenarios = ['equal', 'paint', 'filter', 'both'];
const methods = ['snapshot', 'setStyle'];

function change(base, event, i) {
    const on = i % 2 === 0;
    return snapshot(base, paint(on && ['paint', 'both'].includes(event) ? 11 : 5),
        filter(on && ['filter', 'both'].includes(event) ? 2 : 1));
}

function apply(map, f, event, method) {
    if (method === 'direct') return i => {
        const edits = [];
        if (event !== 'filter') edits.push({type: 'paint', id: 'dots', property: 'circle-radius', value: i % 2 ? 5 : 11});
        if (event !== 'paint') edits.push({type: 'filter', id: 'dots', filter: filter(i % 2 ? 1 : 2)});
        return map.editLayers(edits);
    };
    const submit = method === 'snapshot' ? updater(map, f.initial) : style => map.setStyle(style);
    // Isolate value comparison from the caller's cost of cloning a whole style.
    if (event === 'unshared') {
        const copy = structuredClone(f.initial);
        return () => submit(copy);
    }
    return i => submit(change(f.base, event, i));
}

async function inspect(f, event, method) {
    const {map, counts, reset} = await counted(f);
    try {
        const submit = apply(map, f, event, method);
        const equal = event === 'equal' || event === 'unshared';
        const before = (await map.renderView(view)).data;
        assert.ok(counts.rebuilds > 0, 'expected a live renderer');
        reset();
        let observed, totalBytes = 0;
        for (let i = 0; i < 4; i++) {
            const next = change(f.base, event, i);
            reset();
            await submit(i);
            const {bytes, ...actual} = counts;
            if (i === 0) observed = actual;
            assert.deepEqual(actual, observed);
            totalBytes += bytes;
            assert.equal(counts.rebuilds, 0);
            if (method === 'setStyle') {
                assert.equal(counts.replacements, 1);
                assert.equal(bytes, Buffer.byteLength(JSON.stringify(next)));
            } else if (equal) {
                assert.equal(counts.calls, 0);
            } else {
                assert.equal(counts.replacements, 0);
                assert.equal(counts.batches, 1);
                assert.ok(bytes > 0);
            }
            const live = (await map.renderView(view)).data;
            const reference = await f.fresh(next);
            assert.ok(Buffer.from(live).equals(Buffer.from(reference)), 'incremental and fresh frames disagree');
            assert.equal(Buffer.from(live).equals(Buffer.from(before)), equal || i % 2 === 1);
        }
        return {...observed, bytes: totalBytes / 4};
    } finally {
        map.dispose();
    }
}

async function measure(f, name, event) {
    const rows = [];
    try {
        const variants = event === 'unshared' ? ['snapshot'] : event === 'equal' ? methods : [...methods, 'direct'];
        for (const method of variants) {
            const calls = await inspect(f, event, method);
            const map = await f.open(f.initial);
            rows.push({method, map, calls, submit: apply(map, f, event, method), times: []});
            await map.renderView(view);
        }
        for (let i = 0; i < warm + samples; i++) {
            for (let j = 0; j < rows.length; j++) {
                const row = rows[(j + Math.floor(i / 2)) % rows.length];
                const start = performance.now();
                await row.submit(i);
                const us = (performance.now() - start) * 1000;
                if (i >= warm) row.times.push(us);
            }
        }
        for (const {method, calls, times} of rows) {
            times.sort((a, b) => a - b);
            const p = fraction => times[Math.ceil(fraction * samples) - 1].toFixed(2);
            console.log([name, event, method, calls.batches, calls.replacements, calls.calls,
                calls.bytes, samples, p(.5), p(.95)].join(','));
        }
    } finally {
        for (const {map} of rows) map.dispose();
    }
}

console.log('style,event,method,batches,replacements,wasm_calls,mean_bytes,samples,p50_us,p95_us');
for (const name of ['liberty', 'americana']) {
    const f = await fixture(renderer, assets, name);
    for (const event of [...scenarios, 'unshared']) await measure(f, name, event);
}
