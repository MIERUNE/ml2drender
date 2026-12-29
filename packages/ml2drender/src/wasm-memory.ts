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
    ptr = w.alloc(len) >>> 0;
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
