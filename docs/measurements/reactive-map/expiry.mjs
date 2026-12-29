import assert from 'node:assert/strict';
import {mock} from 'node:test';
import {counted, filter, fixture, paint, snapshot, view} from './fixture.mjs';
import {updater} from './update.mjs';

const [, , renderer, assets] = process.argv;
const ttl = 300_000;
async function expire(f, steps) {
    let now = 1;
    const clock = mock.method(performance, 'now', () => now);
    let record;
    try {
        record = await counted(f);
        const {map, counts, reset} = record;
        const submit = updater(map, f.initial);
        const initial = (await map.renderView(view)).data;
        reset();
        for (let i = 0; i < steps; i++) {
            await submit(snapshot(f.base, paint(i % 2 ? 5 : 11), filter(1)));
        }
        assert.equal(counts.batches, steps);
        const before = (await map.renderView(view)).data;
        const expected = steps % 2 ? await f.fresh(snapshot(f.base, paint(11), filter(1))) : initial;
        assert.equal(Buffer.from(initial).equals(Buffer.from(before)), steps % 2 === 0);
        assert.ok(Buffer.from(expected).equals(Buffer.from(before)));
        now += ttl;
        reset();
        const after = (await map.renderView(view)).data;
        assert.ok(Buffer.from(before).equals(Buffer.from(after)));
        assert.equal(counts.rebuilds, 1);
        assert.equal(counts.replacements, 0);
        return {batches: counts.batches, bytes: counts.bytes};
    } finally {
        clock.mock.restore();
        record?.map.dispose();
    }
}

console.log('style,edits,replayed_batches,replayed_edit_bytes');
for (const name of ['liberty', 'americana']) {
    const f = await fixture(renderer, assets, name, ttl);
    for (const steps of [0, 10, 100, 1000, 1001]) {
        const {batches, bytes} = await expire(f, steps);
        console.log([name, steps, batches, bytes].join(','));
    }
}
