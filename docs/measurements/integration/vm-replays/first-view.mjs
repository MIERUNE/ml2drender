import assert from 'node:assert/strict';
import {existsSync, readFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const [renderer, snapshot, ...paths] = process.argv.slice(2);
assert.ok(paths.length >= 2, 'expected renderer, snapshot and at least two Wasm files');
const {MapRenderer} = await import(pathToFileURL(resolve(renderer, 'packages/ml2drender/src/index.ts')));
const modules = await Promise.all(paths.map(path => WebAssembly.compile(readFileSync(path))));
const files = new Map();
async function loadResource(url) {
    if (!files.has(url)) {
        const path = join(snapshot, 'cache', url.replaceAll('/', '%2F'));
        files.set(url, existsSync(path) ? readFileSync(path) : null);
    }
    return files.get(url);
}

function cpu() {
    const {user, system} = process.threadCpuUsage();
    return (user + system) / 1000;
}

function median(values) {
    const sorted = values.toSorted((a, b) => a - b);
    return (sorted[Math.floor((sorted.length - 1) / 2)] + sorted[Math.floor(sorted.length / 2)]) / 2;
}

async function trial(wasm, style, view, id) {
    const start = cpu();
    const map = await MapRenderer.init(style, {wasm, loadResource, cache: {ttlMs: Infinity}});
    try {
        const before = await map.renderView(view);
        const drawMs = cpu() - start;
        const original = Buffer.from(before.data);
        const editStart = cpu();
        await map.setLayoutProperty(id, 'visibility', 'none');
        const editMs = cpu() - editStart;
        const after = await map.renderView(view);
        return {drawMs, editMs, original, edited: Buffer.from(after.data)};
    } finally {
        map.dispose();
    }
}

for (const name of ['americana', 'liberty']) {
    const style = JSON.parse(readFileSync(join(snapshot, 'styles', name + '.json')));
    const id = style.layers.find(layer => layer.type === 'background').id;
    for (const [place, x, y] of [['tokyo', 14549, 6451], ['berlin', 8802, 5374]]) {
        const center = [(x + 1) / 16384 * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * (y + 1.5) / 16384))) * 180 / Math.PI];
        for (const z of [14, 16]) {
            const view = {center, zoom: z + 0.125, width: 512, height: 512};
            const stats = modules.map(() => [[], []]);
            for (let round = 0; round < 12; round++) {
                let reference;
                for (let k = 0; k < modules.length; k++) {
                    const i = (round + k) % modules.length;
                    const result = await trial(modules[i], style, view, id);
                    if (reference) {
                        assert.ok(reference.original.equals(result.original), 'first RGBA mismatch');
                        assert.ok(reference.edited.equals(result.edited), 'edited RGBA mismatch');
                    } else {
                        reference = result;
                    }
                    if (round >= 2) {
                        stats[i][0].push(result.drawMs);
                        stats[i][1].push(result.editMs);
                    }
                }
            }
            console.log(name, place, z, JSON.stringify(stats.map(samples => samples.map(median))));
        }
    }
}
console.log('files', files.size, 'unavailable', [...files.values()].filter(value => !value).length);
assert.ok([...files.values()].some(Boolean), 'no local resources loaded');
