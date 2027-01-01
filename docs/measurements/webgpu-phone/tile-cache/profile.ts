// Diagnostics for the instrumented Wasm module only. Totals cover work since the preceding bitmap.
function empty() {
  return { decoded: [] as string[], requested: [] as string[], evicted: [] as string[], buckets: {} as Record<string, number>,
    retained: 0, decode: 0, shapes: 0, mesh: 0, symbols: 0, frame: 0, needs: 0, rebuilds: 0,
    writes: 0, bufferBytes: 0, textures: 0, textureSourceBytes: 0 };
}
let data = empty();
const names = ['decode', 'shapes', 'mesh', 'symbols', 'frame', 'needs'] as const;
const starts = new Float64Array(7);
export function recordRequest(url: string) {
  const tile = url.match(/\/(\d+\/\d+\/\d+)\.pbf$/);
  data.requested.push(tile ? tile[1] : 'other');
}
export function install(limit: number) {
  if (limit !== 8 && limit !== 16) throw Error('Unexpected tile count');
  function marker(code: number, a: number, b: number, c: number) {
    if (code === 10) return limit;
    if (code === 0) data[names[a - 1]] += performance.now() - starts[a];
    else if (code <= 6) {
      starts[code] = performance.now();
      if (code === 3) data.rebuilds++;
    } else if (code === 9) data.retained = a;
    else {
      const key = [a, b, c].join('/');
      if (code === 7) data.evicted.push(key);
      if (code === 8) data.buckets[key] = (data.buckets[key] ?? 0) + 1;
      if (code === 11) data.decoded.push(key);
    }
    return 0;
  }
  const instantiate = WebAssembly.instantiate;
  WebAssembly.instantiate = ((module: WebAssembly.Module, imports: WebAssembly.Imports) =>
    instantiate(module, { ...imports, profile: { marker } })) as typeof instantiate;
  const buffer = GPUQueue.prototype.writeBuffer, texture = GPUQueue.prototype.writeTexture;
  GPUQueue.prototype.writeBuffer = function (target, at, bytes, offset = 0, size) {
    const stride = 'BYTES_PER_ELEMENT' in bytes ? Number(bytes.BYTES_PER_ELEMENT) : 1;
    data.writes++;
    data.bufferBytes += size === undefined ? bytes.byteLength - offset * stride : size * stride;
    return buffer.call(this, target, at, bytes, offset, size);
  };
  GPUQueue.prototype.writeTexture = function (target, bytes, layout, size) {
    data.textures++;
    data.textureSourceBytes += bytes.byteLength;
    return texture.call(this, target, bytes, layout, size);
  };
}
export function snapshot(memory: number) {
  const result = { ...data, memory };
  data = empty();
  return result;
}
