// Workers share only concurrent requests. Retention belongs to the renderer and HTTP cache.
export type ResourceResult = { bytes: Uint8Array<ArrayBuffer> | null } | { error: string };

export class ResourceRequests {
  private readonly pending = new Map<string, MessagePort[]>();
  private readonly controller = new AbortController();

  abort() {
    this.controller.abort();
  }

  async load(url: string, port: MessagePort) {
    const waiting = this.pending.get(url);
    if (waiting) {
      waiting.push(port);
      return;
    }
    const ports = [port];
    this.pending.set(url, ports);
    let result: ResourceResult;
    try {
      const response = await fetch(url, { signal: this.controller.signal });
      if (!response.ok) {
        await response.body?.cancel();
        if (response.status !== 404) throw new Error(`Resource fetch failed: HTTP ${response.status} ${url}`);
        result = { bytes: null };
      } else {
        result = { bytes: new Uint8Array(await response.arrayBuffer()) };
      }
    } catch (error) {
      result = { error: String(error) };
    }
    this.pending.delete(url);
    // Transfer the original to the last consumer, including the common single-reader case.
    for (const target of ports) {
      const transfer = target === ports.at(-1) && 'bytes' in result && result.bytes;
      target.postMessage(result, transfer ? [transfer.buffer] : []);
      target.close();
    }
  }
}
