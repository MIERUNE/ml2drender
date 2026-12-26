// Keep only completed public responses. In-flight fetches belong to their request.
interface Entry {
  bytes: Uint8Array<ArrayBuffer>;
  expires: number;
}
export type Documents = Map<string, Entry>;

// Support a narrow subset of Cache-Control. Skip unfamiliar directives and variants.
export function expiry(headers: Headers, now: number) {
  const vary = headers.get('vary')?.toLowerCase();
  if (headers.has('set-cookie') || (vary && vary !== 'accept-encoding')) return 0;
  const rules = (headers.get('cache-control') ?? '').toLowerCase().split(',').map(s => s.trim());
  if (!rules.includes('public')) return 0;
  const other = rules.filter(s => s !== 'public' && s !== 'immutable');
  if (other.length !== 1 || !/^max-age=\d+$/.test(other[0])) return 0;
  const age = headers.get('age') ?? '0';
  if (!/^\d+$/.test(age)) return 0;
  const date = headers.get('date');
  const created = Math.min(date ? Date.parse(date) : now, now - Number(age) * 1000);
  return Math.min(now + 60_000, created + Number(other[0].slice(8)) * 1000);
}

export function remember(cache: Documents, url: string, entry: Entry) {
  if (entry.expires <= Date.now() || cache.has(url)) return;
  if (cache.size >= 4) cache.delete(cache.keys().next().value!);
  cache.set(url, entry);
}
