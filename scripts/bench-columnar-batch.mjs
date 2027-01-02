// Cross-host verification and benchmark for columnar projected batches (MLCB v1)
// vs JSON projected batches across Standard Wasm and Native Node-API.
//
// Run after building standard Wasm and the native addon:
//   node scripts/bench-columnar-batch.mjs [wasm-path] [counts...]
// Example:
//   node scripts/bench-columnar-batch.mjs packages/ml2drender/wasm/ml2drender_wasm.wasm 10000 40000 100000
import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createWasmMemory } from '../packages/ml2drender/src/wasm-memory.ts';

const encoder = new TextEncoder();
const MAGIC = [0x4d, 0x4c, 0x43, 0x42]; // "MLCB"
const VERSION = 1;

/** Pack an MLCB v1 binary message (Snapshot, Patch, or Detach). */
export function encodeColumnarSnapshot({ source, crs, coords, pathOffsets, ids, columns = [] }) {
  const sourceBytes = encoder.encode(source);
  const crsBytes = encoder.encode(crs);
  const table = encodeTable({ coords, pathOffsets, ids, columns });
  const out = new Uint8Array(8 + 4 + sourceBytes.length + 4 + crsBytes.length + table.byteLength);
  const dv = new DataView(out.buffer);
  out.set(MAGIC, 0);
  out[4] = VERSION;
  out[5] = 1; // Snapshot
  let pos = 8;
  dv.setUint32(pos, sourceBytes.length, true); pos += 4;
  out.set(sourceBytes, pos); pos += sourceBytes.length;
  dv.setUint32(pos, crsBytes.length, true); pos += 4;
  out.set(crsBytes, pos); pos += crsBytes.length;
  out.set(table, pos);
  return out;
}

export function encodeColumnarPatch({ source, base, removeIds = [], coords, pathOffsets, ids, columns = [] }) {
  const sourceBytes = encoder.encode(source);
  const table = encodeTable({ coords, pathOffsets, ids, columns });
  const remKind = removeIds.length ? 1 : 0;
  const remSize = 4 + 1 + removeIds.length * 8;
  const out = new Uint8Array(8 + 4 + sourceBytes.length + 4 + remSize + table.byteLength);
  const dv = new DataView(out.buffer);
  out.set(MAGIC, 0);
  out[4] = VERSION;
  out[5] = 2; // Patch
  let pos = 8;
  dv.setUint32(pos, sourceBytes.length, true); pos += 4;
  out.set(sourceBytes, pos); pos += sourceBytes.length;
  dv.setUint32(pos, base, true); pos += 4;
  dv.setUint32(pos, removeIds.length, true); pos += 4;
  out[pos++] = remKind;
  for (const id of removeIds) {
    dv.setBigInt64(pos, BigInt(id), true);
    pos += 8;
  }
  out.set(table, pos);
  return out;
}

export function encodeColumnarBegin(source, crs) {
  const sourceBytes = encoder.encode(source);
  const crsBytes = encoder.encode(crs);
  const out = new Uint8Array(8 + 4 + sourceBytes.length + 4 + crsBytes.length);
  const dv = new DataView(out.buffer);
  out.set(MAGIC, 0);
  out[4] = VERSION;
  out[5] = 4; // Begin
  let pos = 8;
  dv.setUint32(pos, sourceBytes.length, true); pos += 4;
  out.set(sourceBytes, pos); pos += sourceBytes.length;
  dv.setUint32(pos, crsBytes.length, true); pos += 4;
  out.set(crsBytes, pos);
  return out;
}

export function encodeColumnarAppend({ source, coords, pathOffsets, ids, columns = [] }) {
  const sourceBytes = encoder.encode(source);
  const table = encodeTable({ coords, pathOffsets, ids, columns });
  const out = new Uint8Array(8 + 4 + sourceBytes.length + table.byteLength);
  const dv = new DataView(out.buffer);
  out.set(MAGIC, 0);
  out[4] = VERSION;
  out[5] = 5; // Append
  let pos = 8;
  dv.setUint32(pos, sourceBytes.length, true); pos += 4;
  out.set(sourceBytes, pos); pos += sourceBytes.length;
  out.set(table, pos);
  return out;
}

export function encodeColumnarCommit(source) {
  const sourceBytes = encoder.encode(source);
  const out = new Uint8Array(8 + 4 + sourceBytes.length);
  const dv = new DataView(out.buffer);
  out.set(MAGIC, 0);
  out[4] = VERSION;
  out[5] = 6; // Commit
  dv.setUint32(8, sourceBytes.length, true);
  out.set(sourceBytes, 12);
  return out;
}

export function encodeColumnarDetach(source) {
  const sourceBytes = encoder.encode(source);
  const out = new Uint8Array(8 + 4 + sourceBytes.length);
  const dv = new DataView(out.buffer);
  out.set(MAGIC, 0);
  out[4] = VERSION;
  out[5] = 3; // Detach
  dv.setUint32(8, sourceBytes.length, true);
  out.set(sourceBytes, 12);
  return out;
}

function encodeTable({ coords, pathOffsets, ids, columns }) {
  const n = ids.length;
  const bitmapLen = Math.ceil(n / 8);
  const encodedCols = columns.map(col => {
    const nameBytes = encoder.encode(col.name);
    let valSize = 0;
    if (col.type === 'bool') valSize = bitmapLen;
    else if (col.type === 'i64' || col.type === 'f64') valSize = n * 8;
    else if (col.type === 'string') valSize = n > 0 ? (n + 1) * 4 + 4 + col.bytes.byteLength : 0;
    return {
      ...col,
      nameBytes,
      total: 4 + nameBytes.length + 2
        + (col.present ? bitmapLen : 0)
        + (col.nulls ? bitmapLen : 0)
        + valSize,
    };
  });
  const geomSize = n === 0 ? 0 : 4 + pathOffsets.byteLength + 4 + coords.byteLength;
  const idSize = n === 0 ? 0 : ids.byteLength;
  const colSize = encodedCols.reduce((sum, c) => sum + c.total, 0);
  const out = new Uint8Array(10 + geomSize + idSize + colSize);
  const dv = new DataView(out.buffer);
  let pos = 0;
  dv.setUint32(pos, n, true); pos += 4;
  out[pos++] = 3; // Uniform Polygon
  out[pos++] = 0; // implicit feature_offsets (1 ring per polygon), no polygon_offsets
  out[pos++] = n === 0 ? 0 : 1; // Int64 IDs
  out[pos++] = 0; // reserved
  dv.setUint16(pos, encodedCols.length, true); pos += 2;
  if (n > 0) {
    dv.setUint32(pos, pathOffsets.length - 1, true); pos += 4;
    out.set(new Uint8Array(pathOffsets.buffer, pathOffsets.byteOffset, pathOffsets.byteLength), pos);
    pos += pathOffsets.byteLength;
    dv.setUint32(pos, coords.length / 2, true); pos += 4;
    out.set(new Uint8Array(coords.buffer, coords.byteOffset, coords.byteLength), pos);
    pos += coords.byteLength;
    out.set(new Uint8Array(ids.buffer, ids.byteOffset, ids.byteLength), pos);
    pos += ids.byteLength;
  }
  for (const col of encodedCols) {
    dv.setUint32(pos, col.nameBytes.length, true); pos += 4;
    out.set(col.nameBytes, pos); pos += col.nameBytes.length;
    out[pos++] = col.type === 'bool' ? 1 : col.type === 'i64' ? 2 : col.type === 'f64' ? 3 : 4;
    out[pos++] = (col.present ? 1 : 0) | (col.nulls ? 2 : 0);
    if (col.present) { out.set(col.present, pos); pos += col.present.byteLength; }
    if (col.nulls) { out.set(col.nulls, pos); pos += col.nulls.byteLength; }
    if (col.type === 'bool') {
      out.set(col.bits, pos); pos += col.bits.byteLength;
    } else if (col.type === 'i64' || col.type === 'f64') {
      const raw = new Uint8Array(col.values.buffer, col.values.byteOffset, col.values.byteLength);
      out.set(raw, pos); pos += raw.byteLength;
    } else if (col.type === 'string' && n > 0) {
      const rawOff = new Uint8Array(col.offsets.buffer, col.offsets.byteOffset, col.offsets.byteLength);
      out.set(rawOff, pos); pos += rawOff.byteLength;
      dv.setUint32(pos, col.bytes.byteLength, true); pos += 4;
      out.set(col.bytes, pos); pos += col.bytes.byteLength;
    }
  }
  return out;
}

const wasmPath = process.argv[2] ?? new URL('../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url);
const counts = process.argv.slice(3).length ? process.argv.slice(3).map(Number) : [10_000, 40_000, 100_000];
const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));
const crs = readFileSync(new URL('../crates/epsg/data/6677.json', import.meta.url), 'utf8');

// Optional native Node-API addon for cross-host comparison.
let nativeBinding = null;
try {
  const require = createRequire(import.meta.url);
  nativeBinding = require(`../packages/ml2drender-node/native/ml2drender.${process.platform}-${process.arch}.node`);
} catch {
  // Native addon not built on this machine; Wasm checks still run.
}

const X = -7456;
const Y = -35000;

function makeStyle(tiledOverlay = true) {
  const sources = {
    s: { type: 'geojson', data: { type: 'FeatureCollection', features: [] } },
  };
  const layers = [
    { id: 'paper', type: 'background', paint: { 'background-color': '#f8fafc' } },
  ];
  if (tiledOverlay) {
    sources.base = {
      type: 'geojson',
      data: {
        type: 'Feature', id: 'bg-poly', properties: {},
        geometry: { type: 'Polygon', coordinates: [[[139.6, 35.6], [139.9, 35.6], [139.9, 35.8], [139.6, 35.8], [139.6, 35.6]]] },
      },
    };
    sources.top = {
      type: 'geojson',
      data: {
        type: 'Feature', id: 'top-line', properties: {},
        geometry: { type: 'LineString', coordinates: [[139.6, 35.684], [139.9, 35.684]] },
      },
    };
    layers.push({ id: 'base-fill', type: 'fill', source: 'base', paint: { 'fill-color': '#e2e8f0' } });
  }
  layers.push(
    {
      id: 'land',
      type: 'fill',
      source: 's',
      paint: {
        'fill-color': [
          'case',
          ['!', ['has', 'note']], '#3a8',
          ['==', ['get', 'note'], null], '#2b6cb0',
          ['get', 'edited'], '#e53e3e',
          '#d69e2e',
        ],
        'fill-opacity': 0.85,
      },
    },
    { id: 'edges', type: 'line', source: 's', paint: { 'line-color': '#1a202c', 'line-width': 1 } },
  );
  if (tiledOverlay) {
    layers.push({ id: 'top-line', type: 'line', source: 'top', paint: { 'line-color': '#dd6b20', 'line-width': 2 } });
  }
  return { version: 8, sources, layers };
}

function buildColumnarSlice(startId, sliceCount, side, editedId = -1) {
  const coords = new Float64Array(sliceCount * 5 * 2);
  const pathOffsets = new Uint32Array(sliceCount + 1);
  const ids = new BigInt64Array(sliceCount);
  const bitmapLen = Math.ceil(sliceCount / 8);
  const editedBits = new Uint8Array(bitmapLen);
  const notePresent = new Uint8Array(bitmapLen);
  const noteNulls = new Uint8Array(bitmapLen);
  const noteOffsets = new Uint32Array(sliceCount + 1);
  const editedTag = encoder.encode('edited');
  const hasEdited = editedId >= startId && editedId < startId + sliceCount;
  const noteBuf = new Uint8Array(hasEdited ? editedTag.length : 0);
  let strPos = 0;

  for (let k = 0; k < sliceCount; k++) {
    const id = startId + k;
    const isEdited = id === editedId;
    const l = X + (id % side) + (isEdited ? 0.5 : 0);
    const t = Y - Math.floor(id / side);
    const o = k * 10;
    coords[o] = l; coords[o + 1] = t;
    coords[o + 2] = l + 1; coords[o + 3] = t;
    coords[o + 4] = l + 1; coords[o + 5] = t - 1;
    coords[o + 6] = l; coords[o + 7] = t - 1;
    coords[o + 8] = l; coords[o + 9] = t;
    pathOffsets[k + 1] = (k + 1) * 5;
    ids[k] = BigInt(id);
    if (isEdited) {
      editedBits[k >> 3] |= 1 << (k & 7);
      notePresent[k >> 3] |= 1 << (k & 7);
      noteBuf.set(editedTag, strPos);
      strPos += editedTag.length;
    } else if (id % 3 === 1) {
      notePresent[k >> 3] |= 1 << (k & 7);
      noteNulls[k >> 3] |= 1 << (k & 7);
    }
    noteOffsets[k + 1] = strPos;
  }
  return {
    side,
    coords,
    pathOffsets,
    ids,
    columns: [
      { name: 'edited', type: 'bool', bits: editedBits },
      { name: 'note', type: 'string', present: notePresent, nulls: noteNulls, offsets: noteOffsets, bytes: noteBuf },
    ],
  };
}

function buildColumnarArrays(count, editedId = -1) {
  return buildColumnarSlice(0, count, Math.ceil(Math.sqrt(count)), editedId);
}

function parcelJson(id, side, edited) {
  const l = X + (id % side) + (edited ? 0.5 : 0);
  const t = Y - Math.floor(id / side);
  const properties = { edited };
  if (edited) properties.note = 'edited';
  else if (id % 3 === 1) properties.note = null;
  return {
    type: 'Feature',
    id,
    properties,
    geometry: { type: 'Polygon', coordinates: [[[l, t], [l + 1, t], [l + 1, t - 1], [l, t - 1], [l, t]]] },
  };
}

function makeSingleEditColumnar(id, side) {
  const l = X + (id % side) + 0.5;
  const t = Y - Math.floor(id / side);
  const coords = new Float64Array([l, t, l + 1, t, l + 1, t - 1, l, t - 1, l, t]);
  const pathOffsets = new Uint32Array([0, 5]);
  const ids = new BigInt64Array([BigInt(id)]);
  const editedTag = encoder.encode('edited');
  return {
    coords,
    pathOffsets,
    ids,
    columns: [
      { name: 'edited', type: 'bool', bits: new Uint8Array([1]) },
      { name: 'note', type: 'string', present: new Uint8Array([1]), nulls: new Uint8Array([0]), offsets: new Uint32Array([0, editedTag.length]), bytes: editedTag },
    ],
  };
}

function openWasm(style, side, queryable = false) {
  const memory = createWasmMemory(wasmModule, 128 << 20);
  const w = new WebAssembly.Instance(wasmModule, { env: { memory }, ml2drender: { word_starts: () => 0 } }).exports;
  assert(w.init_memory_limit(128 << 20));
  const output = () => Buffer.from(memory.buffer, w.out_ptr(), w.out_len());
  const check = (res) => { if (!res) throw new Error(output().toString()); return res; };
  let bytesCopied = 0;
  function sendBytes(bytes, fn) {
    bytesCopied += bytes.byteLength;
    const ptr = check(w.alloc(bytes.byteLength));
    try {
      new Uint8Array(memory.buffer, ptr, bytes.byteLength).set(bytes);
      return check(fn(ptr, bytes.byteLength));
    } finally {
      w.dealloc(ptr, bytes.byteLength);
    }
  }
  const styleBytes = encoder.encode(JSON.stringify(style));
  const r = sendBytes(styleBytes, (p, n) => w.renderer_new(p, n, 0, 0, 0, 0, 512, 512, 1, 0, 0, 0));
  if (queryable) w.renderer_enable_feature_queries(r);
  const crsBytes = encoder.encode(crs);
  sendBytes(crsBytes, (p, n) => w.renderer_set_projected_view(r, p, n, X, Y - side, X + side, Y, 0, 512, 512, 1, 0, 0));
  bytesCopied = 0; // Measure only batch bytes.
  return {
    w,
    r,
    memory,
    bytesCopied: () => bytesCopied,
    resetCopied: () => { bytesCopied = 0; },
    linearMiB: () => Number((memory.buffer.byteLength / 2 ** 20).toFixed(2)),
    sendJson(obj) {
      const bytes = encoder.encode(JSON.stringify({ source: 's', ...obj }));
      sendBytes(bytes, (p, n) => w.renderer_batch(r, p, n));
      return output().readUInt32LE();
    },
    sendColumnar(bytes) {
      sendBytes(bytes, (p, n) => w.renderer_batch_columnar(r, p, n));
      return output().readUInt32LE();
    },
    draw() {
      check(w.renderer_render(r, 1));
      assert.equal(w.out_len(), 512 * 512 * 4);
      return Buffer.from(output());
    },
    queryCenter() {
      const idx = check(w.renderer_take_feature_index(r));
      try {
        const q = encoder.encode(JSON.stringify({ bounds: [256, 256, 257, 257] }));
        sendBytes(q, (p, n) => w.feature_index_query(idx, p, n));
        return JSON.parse(output().toString());
      } finally {
        w.feature_index_free(idx);
      }
    },
    free() { w.renderer_free(r); },
  };
}

const style = makeStyle(true);
const report = [];

for (const count of counts) {
  const side = Math.ceil(Math.sqrt(count));
  const editId = Math.floor(count / 2);

  // 1. Wasm JSON path (chunked 1024).
  const wJson = openWasm(style, side, count <= 10_000);
  const tJsonStart = performance.now();
  wJson.sendJson({ part: 'begin', crs });
  for (let i = 0; i < count; i += 1024) {
    const features = Array.from({ length: Math.min(1024, count - i) }, (_, k) => parcelJson(i + k, side, false));
    wJson.sendJson({ part: 'append', features });
  }
  const jsonRev = wJson.sendJson({ part: 'commit' });
  const tJsonImport = performance.now() - tJsonStart;
  const jsonImportBytes = wJson.bytesCopied();
  const jsonBefore = wJson.draw();
  wJson.resetCopied();
  const tJsonEditStart = performance.now();
  wJson.sendJson({ base: jsonRev, upsert: [parcelJson(editId, side, true)] });
  const tJsonEdit = performance.now() - tJsonEditStart;
  const jsonEditBytes = wJson.bytesCopied();
  const jsonAfter = wJson.draw();
  const jsonHits = count <= 10_000 ? wJson.queryCenter() : null;
  const jsonLinearMiB = wJson.linearMiB();
  wJson.free();

  // 2. Wasm Columnar path (MLCB v1).
  const wCol = openWasm(style, side, count <= 10_000);
  const tColPackStart = performance.now();
  const colArrays = buildColumnarArrays(count, -1);
  const snapBuf = encodeColumnarSnapshot({ source: 's', crs, ...colArrays });
  const tColPack = performance.now() - tColPackStart;
  const tColImportStart = performance.now();
  const colRev = wCol.sendColumnar(snapBuf);
  const tColImport = performance.now() - tColImportStart;
  const colImportBytes = wCol.bytesCopied();
  const colBefore = wCol.draw();
  assert(colBefore.equals(jsonBefore), `count=${count}: initial columnar RGBA must match JSON byte-for-byte`);

  // Single-feature columnar patch vs full replacement.
  wCol.resetCopied();
  const tColPatchStart = performance.now();
  const patchBuf = encodeColumnarPatch({ source: 's', base: colRev, ...makeSingleEditColumnar(editId, side) });
  const colRev2 = wCol.sendColumnar(patchBuf);
  const tColPatch = performance.now() - tColPatchStart;
  const colPatchBytes = wCol.bytesCopied();
  const colAfter = wCol.draw();
  assert(colAfter.equals(jsonAfter), `count=${count}: patched columnar RGBA must match JSON byte-for-byte`);
  if (jsonHits) {
    assert.deepEqual(wCol.queryCenter(), jsonHits, `count=${count}: ordered hits must match JSON`);
  }

  const colLinearMiB = wCol.linearMiB();

  // Stale revision rejection -> resync via snapshot.
  assert.throws(() => wCol.sendColumnar(patchBuf), /stale batch revision/);
  assert(wCol.draw().equals(colAfter), 'stale patch must leave pixels intact');
  const tColResyncStart = performance.now();
  const resyncSnap = encodeColumnarSnapshot({ source: 's', crs, ...buildColumnarArrays(count, editId) });
  const colRev3 = wCol.sendColumnar(resyncSnap);
  const tColResync = performance.now() - tColResyncStart;
  assert(colRev3 > colRev2);
  assert(wCol.draw().equals(jsonAfter), 'resynced columnar snapshot must match byte-for-byte');
  const colResyncLinearMiB = wCol.linearMiB();

  // Detach restores base style cleanly.
  assert.equal(wCol.sendColumnar(encodeColumnarDetach('s')), 0);
  const detached = wCol.draw();
  assert(!detached.equals(colAfter));
  wCol.free();

  // 2b. Streamed columnar import (4,096-row pages) for peak linear memory measurement.
  const wStream = openWasm(style, side, false);
  const tStreamStart = performance.now();
  wStream.sendColumnar(encodeColumnarBegin('s', crs));
  for (let i = 0; i < count; i += 4096) {
    const slice = buildColumnarSlice(i, Math.min(4096, count - i), side, -1);
    wStream.sendColumnar(encodeColumnarAppend({ source: 's', ...slice }));
  }
  const sRev = wStream.sendColumnar(encodeColumnarCommit('s'));
  const tStreamImport = performance.now() - tStreamStart;
  const streamBytes = wStream.bytesCopied();
  assert(wStream.draw().equals(jsonBefore), `count=${count}: streamed columnar RGBA must match JSON`);
  wStream.sendColumnar(encodeColumnarPatch({ source: 's', base: sRev, ...makeSingleEditColumnar(editId, side) }));
  assert(wStream.draw().equals(jsonAfter), `count=${count}: streamed patched columnar RGBA must match JSON`);
  const streamLinearMiB = wStream.linearMiB();
  wStream.free();

  // 3. Native Node-API comparison (exact same MLCB buffers).
  let nativeStats = null;
  if (nativeBinding) {
    const nr = new nativeBinding.Renderer(JSON.stringify(style), false);
    if (count <= 10_000) nr.enableFeatureQueries();
    nr.setProjectedView({ projjson: crs, bbox: [X, Y - side, X + side, Y], bearing: 0, width: 512, height: 512, pixelRatio: 1, margin: 0, tiled: false });
    const tNatImportStart = performance.now();
    const nRev1 = nr.applyBatchColumnar(snapBuf);
    const tNatImport = performance.now() - tNatImportStart;
    const natBefore = Buffer.from(await nr.render(1));
    assert(natBefore.equals(colBefore), `count=${count}: Native columnar must match Wasm columnar byte-for-byte`);
    const tNatPatchStart = performance.now();
    const nRev2 = nr.applyBatchColumnar(patchBuf);
    const tNatPatch = performance.now() - tNatPatchStart;
    assert(nRev2 > nRev1);
    const natAfter = Buffer.from(await nr.render(1));
    assert(natAfter.equals(colAfter), `count=${count}: Native patched columnar must match Wasm byte-for-byte`);
    if (jsonHits) {
      const idx = nr.takeFeatureIndex();
      try {
        const natHits = JSON.parse(idx.query(JSON.stringify({ bounds: [256, 256, 257, 257] })));
        const summarize = hs => hs.map(({ layer, layerType, source, id, properties, occurrence, geometry }) => ({
          layer, layerType, source, id, properties, occurrence,
          // Batch rows keep exact CRS coordinates; tiled Mercator inverse can differ by 1 ULP across libm.
          ...(source === 's' ? { geometry } : {}),
        }));
        assert.deepEqual(summarize(natHits), summarize(jsonHits), `count=${count}: Native columnar ordered hits must match Wasm`);
      } finally {
        idx.dispose();
      }
    }
    assert.throws(() => nr.applyBatchColumnar(patchBuf), /stale batch revision/);
    nr.applyBatchColumnar(encodeColumnarDetach('s'));
    nr.dispose();
    nativeStats = {
      importMs: Number(tNatImport.toFixed(2)),
      patchMs: Number(tNatPatch.toFixed(3)),
    };
  }

  report.push({
    count,
    json: {
      importBytes: jsonImportBytes,
      importMs: Number(tJsonImport.toFixed(2)),
      patchBytes: jsonEditBytes,
      patchMs: Number(tJsonEdit.toFixed(3)),
      wasmLinearMiB: jsonLinearMiB,
    },
    columnar: {
      packMs: Number(tColPack.toFixed(2)),
      importBytes: colImportBytes,
      importMs: Number(tColImport.toFixed(2)),
      patchBytes: colPatchBytes,
      patchMs: Number(tColPatch.toFixed(3)),
      resyncMs: Number(tColResync.toFixed(2)),
      wasmLinearMiB: colLinearMiB,
      wasmResyncLinearMiB: colResyncLinearMiB,
    },
    columnarStreamed: {
      importBytes: streamBytes,
      importMs: Number(tStreamImport.toFixed(2)),
      wasmLinearMiB: streamLinearMiB,
    },
    native: nativeStats,
  });
}

console.log(JSON.stringify(report, null, 2));
