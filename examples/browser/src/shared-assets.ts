import type { StyleSpecification } from 'maplibre-gl';

type Asset = Uint8Array<ArrayBuffer> | null;
type Reply = { bytes: Asset } | { error: string };

// Match the URLs requested by the renderer. In particular, a .pbf suffix
// alone doesn't distinguish a glyph range from a vector tile.
export function assetMatcher(style: StyleSpecification) {
  const urls = new Set<string>();
  for (const source of Object.values(style.sources ?? {})) {
    if (['vector', 'raster', 'raster-dem'].includes(source?.type) && 'url' in source && source.url) {
      urls.add(source.url);
    }
  }
  const sprites = Array.isArray(style.sprite) ? style.sprite.map(s => s?.url) : [style.sprite];
  for (const url of sprites) {
    if (typeof url !== 'string') continue;
    const [path] = url.split(/[?#]/, 1);
    const slash = /^[^/]+:\/\/[^/]+$/.test(path) ? '/' : '';
    for (const ext of ['.png', '.json', '@2x.png', '@2x.json']) {
      urls.add(path + slash + ext + url.slice(path.length));
    }
  }
  const glyphs = typeof style.glyphs === 'string' ? style.glyphs : '';
  // Use literal template fragments and require a numeric range. Leave
  // nonstandard templates with repeated placeholders on the direct path.
  const parts = glyphs.split(/(\{fontstack\}|\{range\})/);
  const pattern = parts.length === 5 && parts[1] !== parts[3] ? new RegExp('^' + parts.map(part => {
    if (part === '{fontstack}') return '[^/]+';
    if (part === '{range}') return '[0-9]+-[0-9]+';
    return part.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  }).join('') + '$') : undefined;
  return (url: string) => urls.has(url) || !!pattern?.test(url);
}

export async function fetchBytes(url: string): Promise<Asset> {
  const response = await fetch(url);
  if (!response.ok) {
    await response.body?.cancel();
    if (response.status === 404) return null;
    throw new Error(`Resource fetch failed: HTTP ${response.status} ${url}`);
  }
  return new Uint8Array(await response.arrayBuffer());
}

// One pool per style generation. Each worker gets its own copy of the
// response body, and a later request can retry even after a failed fetch.
export function assetPool() {
  const pending = new Map<string, Promise<Asset>>();
  return async (url: string, reply: MessagePort) => {
    let flight = pending.get(url);
    if (!flight) {
      flight = fetchBytes(url).finally(() => pending.delete(url));
      pending.set(url, flight);
    }
    try {
      reply.postMessage({ bytes: await flight } satisfies Reply);
    } catch (error) {
      reply.postMessage({ error: String(error) } satisfies Reply);
    } finally {
      reply.close();
    }
  };
}

export function requestAsset(send: (reply: MessagePort) => void): Promise<Asset> {
  return new Promise((resolve, reject) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = ({ data }: MessageEvent<Reply>) => {
      port1.close();
      if ('error' in data) reject(new Error(data.error));
      else resolve(data.bytes);
    };
    send(port2);
  });
}
