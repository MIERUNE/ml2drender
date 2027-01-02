// A large picture is encoded while it is drawn. The file must show what `render` returns, and the memory must never
// hold all of its pixels.
// Run: node tests/large-picture.ts (after pnpm build:wasm)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { inflateSync } from 'node:zlib';
import { MapRenderer, type StyleSpecification } from '../src/index.ts';

const wasm = await WebAssembly.compile(readFileSync(new URL('../wasm/ml2drender_wasm.wasm', import.meta.url)));
const shape = { type: 'Polygon' as const, coordinates: [[[-60, 0], [60, 10], [40, 50], [-50, 40], [-60, 0]]] };
const style = (background: string | undefined): StyleSpecification => ({
  version: 8,
  sources: { g: { type: 'geojson', data: shape } },
  layers: [
    ...(background ? [{ id: 'b', type: 'background' as const, paint: { 'background-color': background } }] : []),
    { id: 'f', type: 'fill', source: 'g', paint: { 'fill-color': '#c33' } },
    { id: 'l', type: 'line', source: 'g', paint: { 'line-width': 20 } },
  ],
});
const view = { center: [0, 20] as [number, number], zoom: 2, width: 1500, height: 2000 };

/** The color type and the filtered rows of a PNG, whatever its chunks. */
function png(bytes: Uint8Array): [number, Buffer] {
  const file = Buffer.from(bytes);
  const data = [];
  for (let at = 8; at < file.length; at += file.readUInt32BE(at) + 12) {
    if (file.toString('latin1', at + 4, at + 8) === 'IDAT') data.push(file.subarray(at + 8, at + 8 + file.readUInt32BE(at)));
  }
  return [file[25], inflateSync(Buffer.concat(data))];
}

const bytes = ({ data }: { data: Uint8ClampedArray }) => new Uint8Array(data.buffer, data.byteOffset, data.byteLength);

for (const [background, type] of [['#eef', 2], [undefined, 6]] as const) {
  for (const ttlMs of [0, 60_000]) {
    const renderer = await MapRenderer.init(style(background), { wasm, cache: { ttlMs } });
    const image = await renderer.renderView(view);
    const [drawn, whole] = [png(await renderer.renderEncoded(view, 'png')), png(await image.toPng())];
    assert.equal(drawn[0], type);
    assert.equal(drawn[0], whole[0]);
    assert.ok(drawn[1].equals(whole[1]));
    for (const quality of [0, 80]) {
      const webp = await renderer.renderEncoded(view, { webp: quality });
      assert.ok(Buffer.from(webp).equals(await image.toWebp(quality)));
    }
    // Formats without a row encoder go on as before.
    assert.ok(Buffer.from(await renderer.renderEncoded(view, { jpeg: 80 })).equals(await image.toJpeg(80)));
    // The renderer is as good as before.
    assert.equal(Buffer.compare(bytes(await renderer.renderView(view)), bytes(image)), 0);
  }
}

{
  // The pixels alone would take 64 MiB. A limit of its own gives this renderer a fresh memory.
  const large = { ...view, width: 4096, height: 4096 };
  const renderer = await MapRenderer.init(style('#eef'), { wasm, memoryLimit: 128 * 1048576, cache: { ttlMs: 0 } });
  const { memory } = (renderer as unknown as { backend: { wasm: { memory: WebAssembly.Memory } } }).backend.wasm;
  const file = Buffer.from(await renderer.renderEncoded(large, 'png'));
  assert.deepEqual([file.readUInt32BE(16), file.readUInt32BE(20)], [4096, 4096]);
  const used = memory.buffer.byteLength / 1048576;
  assert.ok(used < 48, `${used} MiB`);
  console.log(`ok: 4096x4096 pixels in ${used.toFixed(1)} MiB of WASM memory`);
}
