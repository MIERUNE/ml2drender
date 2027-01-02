const PAGE_BYTES = 65536;
const DEFAULT_BYTES = 128 << 20;
export const BROWSER_MEMORY_LIMIT = 512 << 20;

// The bundled build imports memory. Older caller-supplied modules can own theirs.
export function supportsMemoryLimit(module?: WebAssembly.Module): boolean {
  return !module || WebAssembly.Module.imports(module).some(i => i.kind === 'memory' && i.module === 'env' && i.name === 'memory');
}

/** Normalize once for both instance sharing and the engine's page limit.
 * Zero is reserved for a legacy module that owns its memory. */
export function wasmLimit(module: WebAssembly.Module | undefined, bytes?: number): number {
  if (bytes !== undefined && (!Number.isSafeInteger(bytes) || bytes < (8 << 20) || bytes > 2 ** 31)) {
    throw new RangeError('memoryLimit must be an integer byte count between 8 MiB and 2 GiB');
  }
  if (!supportsMemoryLimit(module)) {
    if (bytes !== undefined) throw new Error('This WASM build does not support memoryLimit');
    return 0;
  }
  return Math.floor((bytes ?? DEFAULT_BYTES) / PAGE_BYTES) * PAGE_BYTES;
}

// The standard build needs 21 pages for the stack and static data. The optional
// font-faces tables raise this to 27. Leave some room for build-to-build changes.
const initialPages = new WeakMap<WebAssembly.Module, number>();

/** Supply a fresh memory to each instance, including standalone benchmark callers. */
export function createWasmMemory(module: WebAssembly.Module, limit = DEFAULT_BYTES): WebAssembly.Memory {
  let initial = initialPages.get(module);
  if (initial === undefined) {
    const fonts = WebAssembly.Module.exports(module).some(e => e.name === 'style_compile_with_local_glyphs');
    initial = fonts ? 32 : 24;
    initialPages.set(module, initial);
  }
  return new WebAssembly.Memory({ initial, maximum: limit / PAGE_BYTES });
}

/** The shared input, output and numeric buffers of one Wasm instance. */
export interface MemoryExports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  dealloc(ptr: number, len: number): void;
  out_ptr(): number;
  out_len(): number;
  clear_out?(): void;
  xy_ptr(): number;
}

// A trap can leave the allocator unusable. The cache finalizer and outstanding
// draws must be able to check this without retaining the renderer.
export const brokenInstances = new WeakSet<object>();

export function markTrap(w: MemoryExports, error: unknown): void {
  if (error instanceof WebAssembly.RuntimeError) brokenInstances.add(w);
}

export const encoder = new TextEncoder();
export const decoder = new TextDecoder();

/** Read before the next camera or projection operation overwrites the result. */
export function numericOutput(w: MemoryExports, count: number): Float64Array {
  const ptr = w.xy_ptr() >>> 0;
  return new Float64Array(w.memory.buffer, ptr, count);
}

// Consume the view synchronously, before another Wasm call can replace it.
export function withOutput<T>(w: MemoryExports, read: (view: Uint8Array<ArrayBuffer>) => T): T {
  try {
    const ptr = w.out_ptr() >>> 0;
    const len = w.out_len();
    return read(new Uint8Array(w.memory.buffer, ptr, len));
  } catch (error) {
    markTrap(w, error);
    throw error;
  } finally {
    if (!brokenInstances.has(w)) w.clear_out?.();
  }
}

/** Join the pieces of a WebGPU frame or a file, which the output lists as addresses and lengths. Joining them here
 * instead of in Wasm keeps the copy out of a memory that never shrinks. */
export function piecesOutput(w: MemoryExports): Uint8Array<ArrayBuffer> {
  return withOutput(w, list => {
    const words = new DataView(list.buffer, list.byteOffset, list.byteLength);
    let size = 0;
    for (let at = 4; at < list.byteLength; at += 8) size += words.getUint32(at, true);
    const frame = new Uint8Array(size);
    let end = 0;
    for (let at = 0; at < list.byteLength; at += 8) {
      const piece = new Uint8Array(w.memory.buffer, words.getUint32(at, true), words.getUint32(at + 4, true));
      frame.set(piece, end);
      end += piece.length;
    }
    return frame;
  });
}

export function outputText(w: MemoryExports): string {
  return withOutput(w, bytes => decoder.decode(bytes));
}

/** Throw the message of a failed call, which left it in the output. */
export function check(w: MemoryExports, ok: unknown): asserts ok {
  if (!ok) throw new Error(outputText(w));
}

export function withBytes<T>(w: MemoryExports, bytes: Uint8Array, call: (ptr: number, len: number) => T): T {
  // Allocation can grow memory and detach an input view. Keep the original
  // length for deallocation even if constructing or copying the view fails.
  const len = bytes.byteLength;
  let ptr: number | undefined;
  try {
    if (!len) return call(0, 0);
    if (len > 0x7fff_ffff) throw new RangeError('Wasm input is too large');
    const allocated = w.alloc(len) >>> 0;
    if (!allocated) throw new RangeError(`Cannot allocate ${len} input bytes in Wasm`);
    ptr = allocated;
    new Uint8Array(w.memory.buffer, ptr, len).set(bytes);
    return call(ptr, len);
  } catch (error) {
    markTrap(w, error);
    throw error;
  } finally {
    if (ptr !== undefined && !brokenInstances.has(w)) w.dealloc(ptr, len);
  }
}

export function withText<T>(w: MemoryExports, text: string, call: (ptr: number, len: number) => T): T {
  return withBytes(w, encoder.encode(text), call);
}
