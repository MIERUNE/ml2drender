// The core expands the style template verbatim. Only recognize unambiguous PBF
// templates, even when the host uses a custom scheme or no file extension.
export function glyphPattern(template: string | undefined): RegExp | undefined {
  if (typeof template !== 'string' || template.split('{fontstack}').length !== 2 || template.split('{range}').length !== 2) return;
  const pattern = template.split(/(\{fontstack\}|\{range\})/).map(part => {
    if (part === '{fontstack}') return '.+';
    if (part === '{range}') return '[0-9]{1,7}-[0-9]{1,7}';
    return part.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  }).join('');
  return new RegExp('^' + pattern + '$');
}

type Bytes = Uint8Array<ArrayBuffer>;
type Fetch = (url: string, cache?: Arrivals) => Promise<void>;

// One blocking draw. An early wakeup only resumes the normal runOnce loop,
// which restores the camera, state and ticket before touching the shared core.
export class Arrivals {
  private readonly glyphs = new Map<string, Bytes>();
  private readonly pending = new Set<string>();
  private readonly delivered = new Set<string>();
  private readonly maxBytes: number;
  private bytes = 0;
  private closed = false;
  private stalls = 0;
  private allowEarlyWake = true;
  private wake?: () => void;
  private timer?: ReturnType<typeof setTimeout>;
  private failure?: { error: unknown };

  constructor(maxBytes: number) {
    this.maxBytes = maxBytes;
  }

  lookup(url: string) { return this.glyphs.get(url); }

  remember(url: string, bytes: Bytes | null) {
    if (this.closed || !bytes || this.glyphs.has(url) || this.bytes + bytes.buffer.byteLength > this.maxBytes) return;
    this.bytes += bytes.buffer.byteLength;
    this.glyphs.set(url, bytes);
  }

  close() {
    this.closed = true;
    this.wake?.();
    this.glyphs.clear();
  }

  private checkFailure() {
    if (this.failure) throw this.failure.error;
  }

  async wait(urls: string[], glyph: RegExp | undefined, fetch: Fetch, allowEarlyWake = true) {
    this.checkFailure();
    this.allowEarlyWake = allowEarlyWake;
    const ready = new Promise<void>(resolve => { this.wake = resolve; });
    const before = this.delivered.size;
    try {
      // A late tile can add code points to any range, even in a large font set.
      // Only the bytes retained for redelivery are budgeted.
      const early = urls.some(url => !glyph?.test(url));
      for (const url of urls) {
        if (this.pending.has(url)) continue;
        const range = glyph?.test(url);
        this.pending.add(url);
        const cache = range && (early || this.glyphs.has(url)) ? this : undefined;
        fetch(url, cache).then(() => {
          this.pending.delete(url);
          this.delivered.add(url);
          if (!this.pending.size) this.wake?.();
          // Coalesce tile arrivals. Glyphs alone do not justify rescanning labels.
          else if (this.allowEarlyWake && !range && this.wake && this.timer === undefined) {
            this.timer = setTimeout(this.wake, 4);
          }
        }, error => {
          this.failure ??= { error };
          this.wake?.();
        });
      }
      if (this.pending.size) await ready;
      this.checkFailure();
      this.stalls = this.delivered.size > before ? 0 : this.stalls + 1;
      if (this.stalls >= 32) throw new Error('Resource requests did not settle');
    } finally {
      this.wake = undefined;
      if (this.timer !== undefined) clearTimeout(this.timer);
      this.timer = undefined;
    }
  }
}
