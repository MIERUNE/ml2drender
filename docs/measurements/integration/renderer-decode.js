const enc = new TextEncoder(), dec = new TextDecoder();
const assert = (ok, s) => { if (!ok)
    throw new Error(s); };
const wasm = async (url) => (await WebAssembly.instantiateStreaming(fetch(url), { env: { memory: new WebAssembly.Memory({ initial: 24, maximum: 2048 }) } })).instance.exports;
const out = w => new Uint8Array(w.memory.buffer, w.out_ptr(), w.out_len());
function allocate(w, n) {
    const p = w.alloc(n);
    if (!p && n) throw new RangeError('Cannot allocate Wasm input');
    return p;
}
function put(w, b) { const p = allocate(w, b.length); new Uint8Array(w.memory.buffer, p, b.length).set(b); return p; }
const cache = new Map();
function ctx(n) {
    if (!cache.has(n))
        cache.set(n, new OffscreenCanvas(n, n).getContext('2d', { willReadFrequently: true, alpha: false }));
    return cache.get(n);
}
// Encode four tiles once per format and size, outside the timers.
async function images(n, type) {
    const sets = [[1, 0, 0], [12, 758, 1608], [17, 70420, 42997], [17, 70421, 42997]], list = [];
    const c = ctx(n);
    for (let k = 0; k < 4; k++) {
        const [z, x, y] = sets[k];
        for (let i = 0; i < (n === 512 ? 4 : 1); i++) {
            const j = n === 256 ? k : i;
            const b = await createImageBitmap(await (await fetch('/' + [z, x + j % 2, y + (j >> 1)].join('-') + '.satellite.png')).blob());
            c.drawImage(b, 256 * (i % 2), 256 * (i >> 1));
            b.close();
        }
        const blob = await c.canvas.convertToBlob({ type, quality: 0.85 });
        assert(blob.type === type, 'encoding ' + blob.type);
        list.push(new Uint8Array(await blob.arrayBuffer()));
    }
    return list;
}
async function browser(mode, data, n, type, dest) {
    if (mode === 'canvas') {
        const b = await createImageBitmap(new Blob([data], { type }), { colorSpaceConversion: 'none', premultiplyAlpha: 'none' });
        const c = ctx(n);
        c.drawImage(b, 0, 0);
        b.close();
        dest.set(c.getImageData(0, 0, n, n).data);
    }
    else {
        const d = new ImageDecoder({ data, type, colorSpaceConversion: 'none' });
        try {
            const { image } = await d.decode({ frameIndex: 0 });
            try {
                assert(image.displayWidth === n && image.displayHeight === n, 'dimensions');
                await image.copyTo(dest, { format: 'RGBA' });
            }
            finally {
                image.close();
            }
        }
        finally {
            d.close();
        }
    }
}
function delta(a, b) {
    assert(a.length === b.length, 'length');
    let count = 0, sum = 0, max = 0, alpha = 0;
    for (let i = 0; i < a.length; i += 4) {
        let d = 0;
        for (let j = i; j < i + 3; j++) {
            const e = Math.abs(a[j] - b[j]);
            d = Math.max(e, d);
            sum += e;
        }
        if (d)
            count++;
        if (a[i + 3] !== b[i + 3])
            alpha++;
        max = Math.max(max, d);
    }
    return { percent: +(400 * count / a.length).toFixed(2), mae: +(sum * 4 / (3 * a.length)).toFixed(3), max, alpha };
}
// Leave one decoded tile in Wasm memory. Copy pixels out only for verification.
async function single(w, data, n, type, mode, verify) {
    const rust = mode === 'rust', len = rust ? data.length : n * n * 4;
    const p = allocate(w, len), buf = new Uint8Array(w.memory.buffer, p, len);
    let result;
    if (rust) {
        buf.set(data);
        assert(w.bench_decode(p, len), 'wasm decode');
        if (verify)
            result = out(w).slice();
        w.clear_out();
    }
    else {
        await browser(mode, data, n, type, buf);
        if (verify)
            result = buf.slice();
    }
    w.dealloc(p, len);
    return result;
}
function init(w, n) {
    const style = enc.encode(JSON.stringify({ version: 8, sources: { map: { type: 'raster', tiles: ['local://tile/{z}/{x}/{y}'], minzoom: 1, maxzoom: 1, tileSize: n } }, layers: [{ id: 'r', type: 'raster', source: 'map', paint: { 'raster-fade-duration': 0 } }] }));
    const p = put(w, style);
    const h = w.renderer_new(p, style.length, 0, 0, n === 256 ? 0 : 1, 0, n * 2, n * 2, 1, 0, 0);
    w.dealloc(p, style.length);
    assert(h, 'renderer_new ' + (h ? '' : dec.decode(out(w))));
    w.renderer_needs(h);
    const urls = dec.decode(out(w)).split('\n');
    assert(urls.length === 4, 'urls: ' + urls);
    return [h, urls];
}
// Start after renderer setup. Include upload, mip generation, drawing and RGBA readback.
async function frame(w, list, n, type, mode, verify) {
    const rust = mode === 'rust', [h, urls] = init(w, n);
    const send = (url, p, len) => { const u = enc.encode(url), q = put(w, u); w.renderer_provide(h, q, u.length, p, len, 1); w.dealloc(q, u.length); w.dealloc(p, len); };
    const raw = () => {
        const len = 12 + n * n * 4, p = allocate(w, len);
        new Uint32Array(w.memory.buffer, p, 3).set([0x41424752, n, n]);
        return [p, len];
    };
    const upload = ([p, len], data) => browser(mode, data, n, type, new Uint8Array(w.memory.buffer, p + 12, len - 12));
    const start = performance.now();
    if (mode === 'parallel') {
        // Allocate every block before passing memory views to asynchronous decoders.
        const blocks = list.map(raw);
        await Promise.all(blocks.map((b, i) => upload(b, list[i])));
        blocks.forEach(([p, len], i) => send(urls[i], p, len));
    }
    else {
        for (let i = 0; i < 4; i++) {
            const data = list[i];
            if (rust)
                send(urls[i], put(w, data), data.length);
            else {
                const b = raw();
                await upload(b, data);
                send(urls[i], ...b);
            }
        }
    }
    const end = performance.now();
    if (!w.renderer_render(h, 0))
        throw new Error('render ' + dec.decode(out(w)));
    const pixels = out(w).slice(), t = performance.now();
    w.clear_out();
    w.renderer_free(h);
    if (verify) {
        assert(pixels.length === 16 * n * n, 'output size');
        for (let j = 3; j < pixels.length; j += 4)
            assert(pixels[j] === 255, 'alpha ' + pixels[j]);
    }
    return { upload: end - start, frame: t - start, pixels: verify ? pixels : null };
}
const median = a => { const t = [...a].sort((x, y) => x - y); return (t[t.length >> 1] + t[(t.length - 1) >> 1]) / 2; };
async function run(n, type, rounds) {
    const [w, ref, list] = await Promise.all([wasm('/testdecode.wasm'), wasm('/main.wasm'), images(n, type)]);
    const modes = ['rust', 'codec', 'canvas', 'parallel'];
    const rows = {};
    for (const m of modes)
        rows[m] = { single: [], upload: [], frame: [] };
    const baseline = (await frame(ref, list, n, type, 'rust', true)).pixels;
    const check = {}, baseRGBA = [];
    for (const b of list)
        baseRGBA.push(await single(w, b, n, type, 'rust', true));
    for (const mode of modes) {
        const v = await frame(w, list, n, type, mode, true);
        check[mode] = delta(baseline, v.pixels);
        if (mode === 'rust')
            assert(!check.rust.max, 'instrumented build differs');
        if (mode === 'codec' || mode === 'canvas') {
            const diffs = [];
            for (let j = 0; j < 4; j++)
                diffs.push(delta(baseRGBA[j], await single(w, list[j], n, type, mode, true)));
            check[mode].decoded = diffs;
        }
    }
    for (let r = 0; r < rounds + 8; r++) {
        const order = [0, 1, 2, 3].map(i => modes[(i + (r >> 1)) % 4]);
        if (r % 2)
            order.reverse();
        for (const mode of order) {
            if (mode !== 'parallel') {
                const t = performance.now();
                for (const b of list)
                    await single(w, b, n, type, mode, false);
                if (r >= 8)
                    rows[mode].single.push((performance.now() - t) / 4);
            }
            const v = await frame(mode === 'rust' ? ref : w, list, n, type, mode, false);
            if (r >= 8) {
                rows[mode].upload.push(v.upload);
                rows[mode].frame.push(v.frame);
            }
        }
    }
    // Each measurement reports median ms, median paired change (%) and faster pair count.
    const summary = {};
    for (const mode of modes) {
        const row = summary[mode] = {};
        for (const k of ['single', 'upload', 'frame']) {
            const a = rows[mode][k], b = rows.rust[k];
            if (a.length)
                row[k] = [+median(a).toFixed(3), +(100 * median(a.map((x, i) => x / b[i] - 1))).toFixed(1), a.filter((x, i) => x < b[i]).length];
        }
    }
    return { n, type, bytes: list.map(t => t.length), summary, check, rounds };
}
onmessage = async ({ data: { rounds, sizes, types } }) => {
    try {
        for (const n of sizes)
            for (const t of types)
                postMessage(await run(n, t, rounds));
        postMessage({ done: true });
    }
    catch (e) {
        postMessage({ error: String(e), stack: e.stack });
    }
};
