type Format = 'image/jpeg' | 'image/webp';
interface Pixels { data: Uint8Array; width: number; height: number }

const MAX_DECODES = 4;
const RGB_FORMATS = new Set(['RGBA', 'RGBX', 'BGRA', 'BGRX']);

/** Simple lossless WebP (`RIFF....WEBPVP8L`, without extended `VP8X`/ICC chunks). */
export function isSimpleLosslessWebp(data: Uint8Array): boolean {
  if (data.length < 16) return false;
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  return view.getUint32(0) === 0x52494646 && view.getUint32(8) === 0x57454250 && view.getUint32(12) === 0x5650384c;
}

/** Decodes images with the host's `createImageBitmap`, off the calling thread. The caller keeps the
 * original bytes and decodes them in WASM whenever this gives up. */
export class HostImages {
  private active = 0;
  private readonly waiting: (() => void)[] = [];
  private readonly jpeg: boolean;

  constructor(jpeg: boolean) {
    this.jpeg = jpeg;
  }

  /** The format to decode here, by magic bytes: a custom loader may use any URL. */
  format(data: Uint8Array): Format | undefined {
    if (typeof createImageBitmap !== 'function' || typeof VideoFrame !== 'function' || data.length <= 12) return;
    const view = new DataView(data.buffer, data.byteOffset, data.length);
    if (view.getUint32(0) === 0x52494646 && view.getUint32(8) === 0x57454250) return 'image/webp'; // RIFF...WEBP
    if (this.jpeg && view.getUint16(0) === 0xffd8) return 'image/jpeg';
  }

  /** Straight RGBA8, or undefined if the host cannot decode the image or `signal` has aborted. */
  async decode(data: Uint8Array, type: Format, signal: AbortSignal): Promise<Pixels | undefined> {
    // Bound the frames held at once. A finished decode hands its slot to the next one.
    if (this.active >= MAX_DECODES) await new Promise<void>(resolve => this.waiting.push(resolve));
    else this.active++;
    try {
      if (!signal.aborted) return await decodeFrame(data, type);
    } catch {
      // Unsupported format, no RGBA conversion or a corrupt image.
    } finally {
      const next = this.waiting.shift();
      if (next) next();
      else this.active--;
    }
  }
}

// `ImageDecoder` hands out lossy images as subsampled YUV, and Chrome converts those to RGB more
// coarsely than libwebp does. A bitmap is already RGB. Reading it through a `VideoFrame` keeps the
// colors of translucent pixels, which a canvas would premultiply.
async function decodeFrame(data: Uint8Array, type: Format): Promise<Pixels | undefined> {
  const bitmap = await createImageBitmap(new Blob([data as BlobPart], { type }), {
    colorSpaceConversion: 'none', imageOrientation: 'none', premultiplyAlpha: 'none',
  });
  try {
    const frame = new VideoFrame(bitmap, { timestamp: 0 });
    try {
      // Only accept RGB-backed frames so no YUV conversion can alter elevation or pixel channels.
      if (!frame.format || !RGB_FORMATS.has(frame.format)) return undefined;
      const { width, height } = bitmap;
      // Not into WASM memory: a concurrent `memory.grow` would detach the view.
      const pixels = new Uint8Array(width * height * 4);
      const [plane] = await frame.copyTo(pixels, { format: 'RGBA', layout: [{ offset: 0, stride: width * 4 }] });
      return plane.offset === 0 && plane.stride === width * 4 ? { data: pixels, width, height } : undefined;
    } finally {
      frame.close();
    }
  } finally {
    bitmap.close();
  }
}
