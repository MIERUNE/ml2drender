/** A runtime icon or pattern. Pass encoded PNG, JPEG or WebP bytes without
 * dimensions, or straight RGBA8 with dimensions (including ImageData). */
export type MapImage = (
  | { data: Uint8Array; width?: never; height?: never }
  | { data: Uint8Array | Uint8ClampedArray; width: number; height: number }
) & {
  /** Image pixels per CSS pixel. Defaults to 1. */
  pixelRatio?: number;
  /** Treat the alpha channel as a signed distance field for icon styling. */
  sdf?: boolean;
};

interface CapturedImage {
  data: Uint8Array;
  width?: number;
  height?: number;
  pixelRatio: number;
  sdf: boolean;
}

export type ImageSet = Readonly<Record<string, CapturedImage>>;

export function equalBytes(a: Uint8Array | Uint8ClampedArray, b: Uint8Array) {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  let i = 0;
  if ((a.byteOffset & 3) === 0 && (b.byteOffset & 3) === 0) {
    const words = a.length >>> 2;
    const a32 = new Uint32Array(a.buffer, a.byteOffset, words);
    const b32 = new Uint32Array(b.buffer, b.byteOffset, words);
    for (let j = 0; j < words; j++) if (a32[j] !== b32[j]) return false;
    i = words << 2;
  }
  for (; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

function equalImage(a: CapturedImage, b: CapturedImage | undefined) {
  return a === b || (!!b && a.width === b.width && a.height === b.height &&
    a.pixelRatio === b.pixelRatio && a.sdf === b.sdf && equalBytes(a.data, b.data));
}

export function equalImages(a?: ImageSet, b?: ImageSet) {
  return a === b || (!!a && !!b && Object.keys(a).length === Object.keys(b).length &&
    Object.keys(a).every(name => equalImage(a[name], b[name])));
}

// Keep binary inputs out of JSON capture. A Buffer.slice() can still alias
// its caller, so always copy new bytes into a plain Uint8Array.
export function captureImages(
  images?: Readonly<Record<string, MapImage>>, base?: ImageSet, immutable?: WeakMap<object, unknown>,
): ImageSet | undefined {
  if (images === undefined) return;
  if (base && immutable?.get(images) === base) return base;
  if (!images || typeof images !== 'object' || Array.isArray(images) ||
    (Object.getPrototypeOf(images) !== null && Object.getPrototypeOf(images) !== Object.prototype)) {
    throw new TypeError('Expected images keyed by name');
  }
  const names = Object.keys(images);
  if (!names.length) return;
  let same = !!base && names.length === Object.keys(base).length;
  const result: Record<string, CapturedImage> = Object.create(null);
  for (const name of names) {
    const image = images[name], old = base?.[name];
    if (old && immutable?.get(image) === old) {
      result[name] = old;
      continue;
    }
    if (!name || !image) throw new TypeError('Expected an image with a non-empty name');
    const { data, width, height, pixelRatio = 1, sdf = false } = image;
    const raw = width !== undefined || height !== undefined;
    if (!(data instanceof Uint8Array || (raw && data instanceof Uint8ClampedArray)) || !data.length ||
      !Number.isFinite(pixelRatio) || pixelRatio <= 0 || typeof sdf !== 'boolean') {
      throw new TypeError(`Invalid data, pixelRatio or sdf for image "${name}"`);
    }
    if (raw && (!width || !height || !Number.isInteger(width) || !Number.isInteger(height) ||
      width < 1 || height < 1 || width * height * 4 !== data.length)) {
      throw new RangeError(`Invalid RGBA dimensions for image "${name}"`);
    }
    const bytes = old && equalBytes(data, old.data) ? old.data : new Uint8Array(data);
    const owned = { data: bytes, width, height, pixelRatio, sdf };
    result[name] = old && old.data === bytes && equalImage(owned, old) ? old : owned;
    immutable?.set(image, result[name]);
    if (result[name] !== old) same = false;
  }
  const captured = same ? base! : result;
  immutable?.set(images, captured);
  return captured;
}

// Only a successful transfer to this particular core can serve as a base.
const applied = new WeakMap<object, { images: ImageSet; revision: number }>();
type Send = (base: number, json: string, data: Uint8Array) => number;

export function syncImages(core: object, next: ImageSet | undefined, send: Send) {
  const last = applied.get(core);
  if (next === last?.images) return;
  let revision = last ? transfer(send, next, last.revision, last.images) : 0;
  if (!revision) revision = transfer(send, next, 0);
  if (next) applied.set(core, { images: next, revision });
  else applied.delete(core);
}

// Renderer::sync_images_json consumes [name, [length, size, pixelRatio, sdf]]
// and the corresponding bytes in order. Null entries remove overrides.
function transfer(send: Send, next: ImageSet | undefined, base: number, previous?: ImageSet) {
  const entries = [];
  const parts = [];
  let length = 0;
  for (const name of Object.keys(previous ?? {})) {
    if (!next?.[name]) entries.push([name, null]);
  }
  for (const [name, image] of Object.entries(next ?? {})) {
    if (image === previous?.[name]) continue;
    const { data, width, height, pixelRatio, sdf } = image;
    entries.push([name, [data.length, width === undefined ? null : [width, height], pixelRatio, sdf]]);
    parts.push(data);
    length += data.length;
  }
  const bytes = parts.length === 1 ? parts[0] : new Uint8Array(length);
  if (parts.length > 1) {
    let offset = 0;
    for (const part of parts) {
      bytes.set(part, offset);
      offset += part.length;
    }
  }
  return send(base, JSON.stringify(entries), bytes);
}
