import assert from 'node:assert/strict';
import test from 'node:test';
import {plan, updater} from './update.mjs';

const parent = {id: 'road', type: 'line', source: 's', paint: {'line-width': 3},
    layout: {visibility: 'visible'}, minzoom: 4, maxzoom: 18, filter: ['==', 'rank', 1]};
const style = {version: 8, sources: {s: {type: 'vector'}}, layers: [parent]};

test('fresh equal records and arrays need no call, even with reordered keys', () => {
    const copy = structuredClone(style);
    copy.sources.s = {type: 'vector'};
    assert.deepEqual(plan(style, {layers: copy.layers, ...copy}), []);
    assert.deepEqual(plan(style, style), []);
});

test('submit changes and removals in one batch, preserving falsy values and the other zoom bound', () => {
    const next = {...parent, paint: {'line-opacity': 0}, layout: {}, minzoom: 0, filter: false};
    assert.deepEqual(plan(style, {...style, layers: [next]}), [
        {type: 'paint', id: 'road', property: 'line-width', value: null},
        {type: 'paint', id: 'road', property: 'line-opacity', value: 0},
        {type: 'layout', id: 'road', property: 'visibility', value: null},
        {type: 'filter', id: 'road', filter: false},
        {type: 'zoom-range', id: 'road', min: 0, max: 18}
    ]);
});

test('source, root, layer order, and inherited fields require a full style', () => {
    const other = {...parent, id: 'other'};
    const two = {...style, layers: [parent, other]};
    const ref = {...style, layers: [parent, {id: 'child', ref: 'road'}]};
    assert.equal(plan(style, two), null);
    assert.equal(plan(two, {...two, layers: [other, parent]}), null);
    assert.equal(plan(style, {...style, sources: {}}), null);
    assert.equal(plan(style, {...style, name: 'renamed'}), null);
    assert.equal(plan(ref, {...ref, layers: [{...parent, filter: false}, ref.layers[1]]}), null);
    assert.deepEqual(plan(ref, structuredClone(ref)), []);
});

test('rejection leaves the previous comparison base intact', async () => {
    let calls = 0;
    const submit = updater({async editLayers() { if (!calls++) throw Error('invalid'); }}, style);
    const next = {...style, layers: [{...parent, filter: false}]};
    await assert.rejects(submit(next), /invalid/);
    assert.equal(await submit(style), 'unchanged');
    assert.equal(await submit(next), 'batch');
    assert.equal(await submit(structuredClone(next)), 'unchanged');
    assert.equal(calls, 2);
});
