import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

export const view = {width: 96, height: 96, center: [0, 0], zoom: 7};
export const paint = radius => ({
    'circle-radius': radius,
    'circle-color': ['case', ['==', ['global-state', 'selectedId'], 1], '#ff0088', '#00aaff']
});
export const filter = rank => ['==', ['get', 'rank'], rank];

export function snapshot(base, paint, filter) {
    return {...base, layers: [...base.layers, {id: 'dots', source: 'local', type: 'circle', paint, filter}]};
}

export async function fixture(renderer, assets, name, ttlMs = Infinity) {
    const {MapRenderer} = await import(pathToFileURL(resolve(renderer, 'packages/ml2drender/src/index.ts')));
    const wasm = await WebAssembly.compile(await readFile(resolve(renderer,
        'target/wasm32-unknown-unknown/wasm/ml2drender_wasm.wasm')));
    const base = JSON.parse(await readFile(resolve(assets, name + '.json'), 'utf8'));
    assert.ok(!Object.hasOwn(base.sources, 'local') && !base.layers.some(l => l.id === 'dots'));
    const features = [1, 2].map(rank => ({
        type: 'Feature', properties: {rank},
        geometry: {type: 'Point', coordinates: [rank === 1 ? -0.1 : 0.1, 0]}
    }));
    base.sources.local = {type: 'geojson', data: {type: 'FeatureCollection', features}};
    base.state = {...base.state, selectedId: {default: 1}};
    const initial = snapshot(base, paint(5), filter(1));
    const open = style => MapRenderer.init(style, {wasm, cache: {ttlMs}, loadResource: async () => null});
    async function fresh(style, options) {
        const map = await open(style);
        try {
            return (await map.renderView(view, options)).data;
        } finally {
            map.dispose();
        }
    }
    return {base, initial, open, fresh};
}

// Standalone probe only. Observe the actual export arguments for one new
// instance. All timings and fresh reference frames use unwrapped instances.
export async function counted({open, initial}) {
    const counts = {calls: 0, batches: 0, replacements: 0, bytes: 0, rebuilds: 0};
    const reset = () => { for (const key in counts) counts[key] = 0; };
    const instantiate = WebAssembly.instantiate;
    WebAssembly.instantiate = async (module, imports) => {
        const instance = await instantiate(module, imports);
        const exports = {...instance.exports};
        for (const [name, fn] of Object.entries(exports)) {
            if (typeof fn !== 'function') continue;
            exports[name] = (...args) => {
                counts.calls++;
                if (name === 'renderer_set_style' || name === 'renderer_apply_layer_edits') {
                    if (name === 'renderer_set_style') counts.replacements++;
                    else counts.batches++;
                    counts.bytes += args[2];
                }
                if (['renderer_new', 'renderer_from_style', 'style_compile'].includes(name)) counts.rebuilds++;
                return fn(...args);
            };
        }
        return {exports};
    };
    try {
        return {map: await open(initial), counts, reset};
    } finally {
        WebAssembly.instantiate = instantiate;
    }
}
