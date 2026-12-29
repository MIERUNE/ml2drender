import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createMapSession, getFrameUpdate, type StyleSpecification, type View } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));

const degree = 360 / (512 * 2 ** 12);
const dotStyle = (x: number, opacity = 0.5): StyleSpecification => ({
  version: 8,
  sources: {
    point: {
      type: 'geojson',
      data: { type: 'Feature', properties: {}, geometry: { type: 'Point', coordinates: [x * degree, 0] } },
    },
  },
  layers: [
    { id: 'bg', type: 'background', paint: { 'background-color': '#ea7437', 'background-opacity': opacity } },
    { id: 'marker', type: 'circle', source: 'point', paint: { 'circle-color': '#70eece', 'circle-opacity': 0.65, 'circle-radius': 8 } },
  ],
});

assert.throws(() => createMapSession({ wasm, reusePixelBuffer: 'yes' as unknown as boolean }), TypeError);

const ref = createMapSession({ wasm, immutable: true, queryable: true, cache: { ttlMs: Infinity } });
const reused = createMapSession({ wasm, immutable: true, queryable: true, reusePixelBuffer: true, cache: { ttlMs: Infinity } });

async function renderBoth(style: StyleSpecification, view: View, present = true) {
  assert.equal((await ref.submit({ style, view })).status, 'applied');
  assert.equal((await reused.submit({ style, view })).status, 'applied');
  const a = await ref.render();
  const b = await reused.render();
  assert.ok(a && b);
  assert.deepEqual(b.image.data, a.image.data);
  if (present) {
    assert.ok(ref.present(a, () => {}));
    assert.ok(reused.present(b, () => {}));
  }
  return { refFrame: a, reusedFrame: b };
}

try {
  // 1. Stationary edits reuse the exact same ArrayBuffer while default sessions keep distinct buffers.
  const v1: View = { center: [0, 0], zoom: 12, width: 128, height: 64, margin: 0 };
  const f0 = await renderBoth(dotStyle(0), v1);
  const buf1 = f0.reusedFrame.image.data.buffer;
  assert.equal(getFrameUpdate(f0.reusedFrame.image), undefined);

  // First edit establishes the retained base frame.
  const f1 = await renderBoth(dotStyle(10), v1);
  assert.equal(f1.reusedFrame.image.data.buffer, buf1);
  assert.notEqual(f1.refFrame.image.data.buffer, f0.refFrame.image.data.buffer);
  const u1 = getFrameUpdate(f1.reusedFrame.image);
  assert.ok(u1 && u1.previous === undefined && u1.dx === 0 && u1.dy === 0 && u1.rects.length === 0);

  // Second edit hits the stationary dirty-rect patch path on the reused buffer.
  const f2 = await renderBoth(dotStyle(20), v1);
  assert.equal(f2.reusedFrame.image.data.buffer, buf1);
  const u2 = getFrameUpdate(f2.reusedFrame.image);
  assert.ok(u2 && u2.previous === u1.token && u2.dx === 0 && u2.dy === 0 && u2.rects.length > 0);

  // Skip presenting f3; f4 still matches ref byte-for-byte and links back to f3's token.
  const f3 = await renderBoth(dotStyle(30), v1, false);
  const u3 = getFrameUpdate(f3.reusedFrame.image);
  assert.equal(f3.reusedFrame.image.data.buffer, buf1);
  assert.ok(u3 && u3.previous === u2.token && u3.dx === 0 && u3.dy === 0 && u3.rects.length > 0);

  const f4 = await renderBoth(dotStyle(40), v1);
  const u4 = getFrameUpdate(f4.reusedFrame.image);
  assert.equal(f4.reusedFrame.image.data.buffer, buf1);
  assert.ok(u4 && u4.previous === u3.token && u4.dx === 0 && u4.dy === 0 && u4.rects.length > 0);

  // 2. Integer pan (scroll blit, non-zero dx) reuses the buffer and stays byte-exact.
  const vPan: View = { ...v1, center: [8 * degree, 0] };
  const fPan = await renderBoth(dotStyle(40), vPan);
  assert.equal(fPan.reusedFrame.image.data.buffer, buf1);
  const uPan = getFrameUpdate(fPan.reusedFrame.image);
  assert.ok(uPan && uPan.dx !== 0);

  // 3. Fractional pan starts a fresh retained base (no previous token), and a margined view
  //    falls back to an unretained frame and clears stale FrameUpdate metadata on the reused buffer.
  const vFrac: View = { ...v1, center: [8.5 * degree, 0] };
  const fFrac = await renderBoth(dotStyle(40), vFrac);
  assert.equal(fFrac.reusedFrame.image.data.buffer, buf1);
  const uFrac = getFrameUpdate(fFrac.reusedFrame.image);
  assert.ok(uFrac && uFrac.previous === undefined && uFrac.dx === 0 && uFrac.dy === 0 && uFrac.rects.length === 0);

  const vMargin: View = { ...v1, margin: 16 };
  const fMargin = await renderBoth(dotStyle(40), vMargin);
  assert.equal(fMargin.reusedFrame.image.data.buffer, buf1);
  assert.equal(getFrameUpdate(fMargin.reusedFrame.image), undefined);

  // 4. Dimension swap with identical byte length (128x64 -> 64x128) reuses buffer and resets stride cleanly.
  const vSwap: View = { center: [0, 0], zoom: 12, width: 64, height: 128, margin: 0 };
  const fSwap0 = await renderBoth(dotStyle(0), vSwap);
  assert.equal(fSwap0.reusedFrame.image.data.buffer, buf1);
  const fSwap1 = await renderBoth(dotStyle(12), vSwap);
  assert.equal(fSwap1.reusedFrame.image.data.buffer, buf1);
  const fSwap2 = await renderBoth(dotStyle(24), vSwap);
  assert.equal(fSwap2.reusedFrame.image.data.buffer, buf1);
  const uSwap2 = getFrameUpdate(fSwap2.reusedFrame.image);
  assert.ok(uSwap2 && uSwap2.dx === 0 && uSwap2.dy === 0 && uSwap2.rects.length > 0);

  // 5. Resize to a different byte length allocates a fresh buffer, then reuses that new buffer.
  const vBig: View = { center: [0, 0], zoom: 12, width: 160, height: 96, margin: 0 };
  const fBig0 = await renderBoth(dotStyle(0), vBig);
  const buf2 = fBig0.reusedFrame.image.data.buffer;
  assert.notEqual(buf2, buf1);
  const fBig1 = await renderBoth(dotStyle(15), vBig);
  assert.equal(fBig1.reusedFrame.image.data.buffer, buf2);
  const fBig2 = await renderBoth(dotStyle(30), vBig);
  assert.equal(fBig2.reusedFrame.image.data.buffer, buf2);
  const uBig2 = getFrameUpdate(fBig2.reusedFrame.image);
  assert.ok(uBig2 && uBig2.dx === 0 && uBig2.dy === 0 && uBig2.rects.length > 0);
} finally {
  ref.dispose();
  reused.dispose();
}

// 6. Encoding a clean retained frame reads straight from Wasm linear memory without
//    growing it by another framebuffer, while falling back if JS mutates the pixels or
//    if a later frame / disposal supersedes it.
{
  let lastMem: WebAssembly.Memory | undefined;
  const origInst = WebAssembly.instantiate;
  WebAssembly.instantiate = (async (mod: WebAssembly.Module, imports?: WebAssembly.Imports) => {
    const res = await (origInst as unknown as (m: WebAssembly.Module, i?: WebAssembly.Imports) => Promise<WebAssembly.Instance>)(mod, imports);
    lastMem = res.exports.memory as WebAssembly.Memory;
    return res;
  }) as typeof WebAssembly.instantiate;
  const encSession = createMapSession({ wasm, immutable: true, cache: { ttlMs: Infinity } });
  try {
    const view: View = { center: [0, 0], zoom: 12, width: 1024, height: 1024, margin: 0 };
    assert.equal((await encSession.submit({ style: dotStyle(0), view })).status, 'applied');
    await encSession.render();
    assert.equal((await encSession.submit({ style: dotStyle(10), view })).status, 'applied');
    const f1 = await encSession.render();
    assert.ok(f1 && lastMem);

    const beforePng = lastMem.buffer.byteLength;
    const png1 = await f1.image.toPng();
    assert.equal(lastMem.buffer.byteLength, beforePng, 'retained toPng must not grow Wasm memory by another 4 MiB');
    const webp1 = await f1.image.toWebp();
    const jpeg1 = await f1.image.toJpeg(80);
    assert.ok(png1.byteLength > 0 && webp1.byteLength > 0 && jpeg1.byteLength > 0);

    // Mutating JS pixels must bypass the retained fast path and encode the mutated image.
    const saved = f1.image.data[0]!;
    f1.image.data[0] = saved ^ 0xff;
    const pngMut = await f1.image.toPng();
    assert.notDeepEqual(pngMut, png1);
    f1.image.data[0] = saved;
    assert.deepEqual(await f1.image.toPng(), png1);

    // After rendering a newer frame, encoding the older frame still produces f1's exact bytes.
    assert.equal((await encSession.submit({ style: dotStyle(25), view })).status, 'applied');
    const f2 = await encSession.render();
    assert.ok(f2);
    assert.deepEqual(await f1.image.toPng(), png1);
    assert.notDeepEqual(await f2.image.toPng(), png1);
  } finally {
    encSession.dispose();
    WebAssembly.instantiate = origInst;
  }
}
console.log('ok: reuse-pixel-buffer');
