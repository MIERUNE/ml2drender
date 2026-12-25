import type { ImageSet } from './images.ts';

type Format = 'image/jpeg' | 'image/webp';
interface Pixels { data: Uint8Array; width: number; height: number }

// The low two bits of host_image_decoders() identify missing Rust decoders.
// A custom loader may use arbitrary URLs, including ones without extensions.
function formatOf(data: Uint8Array, missing: number): Format | undefined {
  if ((missing & 1) && data[0] === 0xff && data[1] === 0xd8) return 'image/jpeg';
  if ((missing & 2) && data.length > 12) {
    const view = new DataView(data.buffer, data.byteOffset, data.length);
    if (view.getUint32(0) === 0x52494646 && view.getUint32(8) === 0x57454250) return 'image/webp'; // RIFF...WEBP
  }
}

async function webCodecs(data: Uint8Array, type: Format): Promise<Pixels> {
  const decoder = new ImageDecoder({ data, type, colorSpaceConversion: 'none', preferAnimation: false });
  try {
    const { image } = await decoder.decode({ frameIndex: 0 });
    try {
      const { width, height } = image.visibleRect!;
      // Renderers can share an instance. A concurrent memory.grow would detach
      // a view into Wasm before the asynchronous copy finishes.
      const pixels = new Uint8Array(width * height * 4);
      const layout = await image.copyTo(pixels, { format: 'RGBA', layout: [{ offset: 0, stride: width * 4 }] });
      if (layout.length !== 1 || layout[0].offset !== 0 || layout[0].stride !== width * 4) {
        throw new Error('Decoder did not return packed RGBA');
      }
      return { width, height, data: pixels };
    } finally {
      image.close();
    }
  } finally {
    decoder.close();
  }
}

async function canvasDecode(data: Uint8Array, type: Format): Promise<Pixels> {
  const bytes = data.buffer instanceof ArrayBuffer ? new Uint8Array(data.buffer, data.byteOffset, data.length) : new Uint8Array(data);
  const bitmap = await createImageBitmap(new Blob([bytes], { type }), {
    colorSpaceConversion: 'none', imageOrientation: 'none', premultiplyAlpha: 'none',
  });
  try {
    const { width, height } = bitmap;
    const canvas = new OffscreenCanvas(width, height);
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    if (!ctx) throw new Error('Cannot create a 2D image decoder');
    ctx.drawImage(bitmap, 0, 0);
    const pixels = ctx.getImageData(0, 0, width, height).data;
    return { width, height, data: new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength) };
  } finally {
    bitmap.close();
  }
}

// Limit concurrent frame allocations. Release the slot even on cancellation
// or a failed decode, and do not start queued work for an abandoned request.
export class BrowserImages {
  private active = 0;
  private readonly waiting: (() => void)[] = [];
  private readonly missing: number;
  private readonly decoded = new WeakMap<ImageSet[string], ImageSet[string]>();

  constructor(missing: number) {
    this.missing = missing;
  }

  resource(bytes: Uint8Array, signal: AbortSignal): Promise<Pixels | null> | undefined {
    const format = formatOf(bytes, this.missing);
    if (format) return this.decode(bytes, format, signal);
  }

  // Session snapshots keep their original bytes for equality and capture.
  // Preserve object identity for unchanged entries in incremental transfers.
  prepare(images: ImageSet): Promise<ImageSet> | undefined {
    const next: Record<string, ImageSet[string]> = Object.create(null);
    const jobs: Promise<void>[] = [];
    for (const [name, image] of Object.entries(images)) {
      const type = image.width === undefined && formatOf(image.data, this.missing);
      if (!type) continue;
      const cached = this.decoded.get(image);
      if (cached) next[name] = cached;
      else jobs.push(this.decode(image.data, type).then(pixels => {
        if (!pixels) throw new Error(`Cannot decode image "${name}"`);
        next[name] = { ...image, ...pixels };
        this.decoded.set(image, next[name]);
      }));
    }
    if (jobs.length || Object.keys(next).length) {
      return Promise.all(jobs).then(() => Object.assign(Object.create(null), images, next));
    }
  }

  private async decode(data: Uint8Array, type: Format, signal?: AbortSignal): Promise<Pixels | null> {
    if (this.active >= 4) await new Promise<void>(resolve => this.waiting.push(resolve));
    else this.active++;
    try {
      if (signal?.aborted) return null;
      const canvas = typeof createImageBitmap === 'function' && typeof OffscreenCanvas === 'function';
      if (typeof ImageDecoder === 'function') {
        try {
          return await webCodecs(data, type);
        } catch (error) {
          // Some browsers expose ImageDecoder without this codec or RGBA copyTo.
          if (!canvas) throw error;
        }
      }
      if (signal?.aborted) return null;
      if (!canvas) throw new Error(`No browser decoder for ${type}. Enable the ${type.slice(6)} Wasm feature.`);
      try {
        return await canvasDecode(data, type);
      } catch (error) {
        // Corrupt raster tiles have the same parent fallback as the Rust decoder.
        if (error instanceof DOMException && error.name === 'InvalidStateError') return null;
        throw error;
      }
    } finally {
      const resume = this.waiting.shift();
      if (resume) resume();
      else this.active--;
    }
  }
}
