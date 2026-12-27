// Keep a small working set of response bodies while panning. The zero-TTL
// renderer still releases decoded tiles and geometry after each pair.
const MAX_BYTES = 3 * 1024 * 1024;
const MAX_ENTRIES = 64;
const MAX_AGE_MS = 5000;

function lifetime(response: Response): number {
  const control = response.headers.get('cache-control') ?? '';
  if (response.status !== 200 || response.redirected || /no-store|no-cache|private/i.test(control)) return 0;
  const vary = response.headers.get('vary');
  if (vary && !vary.split(',').every(key => /^(accept-encoding|origin)$/i.test(key.trim()))) return 0;
  const limits = control.split(',').filter(part => /^\s*max-age\b/i.test(part));
  if (limits.length !== 1 || control.includes('"')) return 0;
  const maxAge = /^\s*max-age=(\d+)\s*$/i.exec(limits[0]);
  if (!maxAge) return 0;
  const age = Number(response.headers.get('age') ?? 0) * 1000;
  const date = Date.parse(response.headers.get('date') ?? '');
  const elapsed = Math.max(age, Number.isFinite(date) ? Date.now() - date : 0);
  return Math.min(MAX_AGE_MS, Number(maxAge[1]) * 1000 - elapsed);
}

// Each worker creates a fresh loader on a style change. The renderer already
// coalesces concurrent requests; only completed responses are kept here.
export function resourceLoader(maxBytes = MAX_BYTES) {
  const entries = new Map<string, { bytes: Uint8Array<ArrayBuffer>; expires: number }>();
  let size = 0;
  function drop(url: string) {
    const entry = entries.get(url);
    if (entry) {
      entries.delete(url);
      size -= entry.bytes.byteLength;
    }
  }
  return async (url: string, signal?: AbortSignal) => {
    signal?.throwIfAborted();
    const now = performance.now();
    const hit = entries.get(url);
    if (hit && now < hit.expires) {
      entries.delete(url);
      entries.set(url, hit);
      return hit.bytes;
    }
    drop(url);
    const response = await fetch(url, { signal });
    if (!response.ok) {
      await response.body?.cancel();
      if (response.status === 404) return null;
      throw new Error(`Resource fetch failed: HTTP ${response.status} ${url}`);
    }
    const expires = maxBytes ? now + lifetime(response) : 0;
    const bytes = new Uint8Array(await response.arrayBuffer());
    signal?.throwIfAborted();
    if (url.length <= 4096 && bytes.byteLength <= maxBytes && expires > performance.now()) {
      drop(url);
      while (entries.size >= MAX_ENTRIES || size + bytes.byteLength > maxBytes) {
        drop(entries.keys().next().value!);
      }
      entries.set(url, { bytes, expires });
      size += bytes.byteLength;
    }
    return bytes;
  };
}
