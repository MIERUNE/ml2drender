// Inputs are immutable JSON snapshots. Bindings capture the mutable branch
// while tracking it and share the untouched style. Calls finish in order.
const editable = new Set(['paint', 'layout', 'filter', 'minzoom', 'maxzoom']);
const layers = new Set(['layers']);

export function same(a, b) {
    if (a === b) return true;
    if (!a || !b || typeof a !== 'object' || typeof b !== 'object') return false;
    if (Array.isArray(a)) return Array.isArray(b) && a.length === b.length && a.every((v, i) => same(v, b[i]));
    return !Array.isArray(b) && sameFields(a, b);
}

function sameFields(a, b, except) {
    for (const key of Object.keys(a)) {
        if (except?.has(key)) continue;
        if (!Object.hasOwn(b, key) || !same(a[key], b[key])) return false;
    }
    return Object.keys(b).every(key => except?.has(key) || Object.hasOwn(a, key));
}

// null requires a full style, [] requires no call, otherwise submit one batch.
export function plan(prev, next) {
    if (prev === next) return [];
    if (!sameFields(prev, next, layers) || prev.layers.length !== next.layers.length) return null;
    const edits = [];
    for (const [i, b] of next.layers.entries()) {
        const a = prev.layers[i];
        if (a === b) continue;
        if (!sameFields(a, b, editable)) return null;
        const id = b.id;
        for (const type of ['paint', 'layout']) {
            if (a[type] === b[type]) continue;
            const before = a[type] ?? {}, after = b[type] ?? {};
            for (const property of new Set([...Object.keys(before), ...Object.keys(after)])) {
                if (same(before[property], after[property])) continue;
                if (Object.hasOwn(after, property) && after[property] == null) return null;
                edits.push({type, id, property, value: after[property] ?? null});
            }
        }
        if (!same(a.filter, b.filter)) edits.push({type: 'filter', id, filter: b.filter ?? null});
        if (a.minzoom !== b.minzoom || a.maxzoom !== b.maxzoom) {
            edits.push({type: 'zoom-range', id, min: b.minzoom ?? null, max: b.maxzoom ?? null});
        }
    }
    // LayerEditor freezes legacy inheritance. Even an unchanged ref child
    // can need new values when its parent changes.
    return edits.length && next.layers.some(layer => 'ref' in layer) ? null : edits;
}

export function updater(renderer, initial) {
    let applied = initial;
    return async next => {
        const edits = plan(applied, next);
        if (edits === null) await renderer.setStyle(next);
        else if (edits.length) await renderer.editLayers(edits);
        else return 'unchanged';
        applied = next;
        return edits === null ? 'style' : 'batch';
    };
}
