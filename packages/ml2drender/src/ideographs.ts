import type TinySDF from '@mapbox/tiny-sdf';

// GL JS draws at twice the 24 px em of PBF glyphs, with three texels of padding at 1x.
const SCALE = 2;
const PADDING = 3 * SCALE;
const HEADER = 48;
// About 3 KB each. Renderers on one thread share the glyphs they draw.
const MAX_GLYPHS = 4096;

type Draw = Pick<TinySDF, 'draw'>;
export type CreateRasterizer = (options: ConstructorParameters<typeof TinySDF>[0]) => Draw;

const WEIGHTS: [RegExp, number][] = ([
  ['thin|hairline', 100], ['extra light|ultra light', 200], ['light', 300], ['normal|regular', 400], ['medium', 500],
  ['semibold|demibold', 600], ['bold', 700], ['extra bold|ultra bold', 800], ['black|heavy', 900],
  ['extra black|ultra black', 950],
] as const).map(([names, weight]) => [new RegExp(`\\b(${names})\\b`, 'i'), weight]);

/** The CSS font GL JS draws a stack with: its names, then the fallback family. */
export function cssFont(stack: string, fallback: string) {
  const names = stack.split(',').map(name => name.trim()).filter(Boolean);
  const first = names[0] ?? '';
  let weight: string | undefined;
  for (const [name, value] of WEIGHTS) if (name.test(first)) weight = String(value);
  return {
    // Quote each name of the stack, which may contain digits or spaces. The fallback is already CSS.
    fontFamily: [...names.map(name => `"${name.replace(/["\\]/g, '\\$&')}"`), fallback].join(','),
    fontWeight: weight,
    fontStyle: /italic/i.test(first) ? 'italic' : /oblique/i.test(first) ? 'oblique' : 'normal',
  };
}

export function canDrawIdeographs(): boolean {
  try {
    return typeof OffscreenCanvas !== 'undefined' && !!new OffscreenCanvas(1, 1).getContext('2d');
  } catch {
    return false;
  }
}

/** Han characters have regional shapes. GL JS follows the page, which a worker cannot see. */
export function defaultLang(): string | undefined {
  return (typeof document !== 'undefined' && document.documentElement?.lang) || globalThis.navigator?.language || undefined;
}

export interface IdeographFont {
  family: string;
  lang?: string;
}

/** Draws ideographs with the device's fonts, in the record format of `renderer_provide_local_glyphs`. */
export class Ideographs {
  private readonly rasterizers = new Map<string, Draw>();
  private readonly glyphs = new Map<string, Uint8Array>();
  private readonly create: CreateRasterizer;

  constructor(create: CreateRasterizer) {
    this.create = create;
  }

  draw(stack: string, { family, lang }: IdeographFont, codepoints: readonly number[]): Uint8Array<ArrayBuffer> {
    const font = `${lang ?? ''}\0${family}\0${stack}`;
    const records = codepoints.map(cp => {
      const key = `${cp}\0${font}`;
      let record = this.glyphs.get(key);
      if (record) this.glyphs.delete(key);
      else record = this.rasterize(font, { ...cssFont(stack, family), lang }, cp);
      this.glyphs.set(key, record);
      return record;
    });
    for (const key of this.glyphs.keys()) {
      if (this.glyphs.size <= MAX_GLYPHS) break;
      this.glyphs.delete(key);
    }
    const out = new Uint8Array(records.reduce((n, record) => n + record.length, 0));
    let offset = 0;
    for (const record of records) {
      out.set(record, offset);
      offset += record.length;
    }
    return out;
  }

  private rasterize(font: string, css: ReturnType<typeof cssFont> & { lang?: string }, cp: number): Uint8Array {
    let sdf = this.rasterizers.get(font);
    if (!sdf) {
      sdf = this.create({ fontSize: 24 * SCALE, buffer: PADDING, radius: 8 * SCALE, cutoff: 0.25, ...css });
      this.rasterizers.set(font, sdf);
    }
    const glyph = sdf.draw(String.fromCodePoint(cp));
    const record = new Uint8Array(HEADER + glyph.data.length);
    const view = new DataView(record.buffer);
    view.setUint32(0, cp, true);
    view.setUint32(4, glyph.data.length, true);
    // The offsets and the advance of a glyph without a measured width follow GL JS.
    [
      (glyph.width - 2 * PADDING) / SCALE,
      (glyph.height - 2 * PADDING) / SCALE,
      glyph.glyphLeft / SCALE + 0.5,
      glyph.glyphTop / SCALE - 27.5,
      glyph.glyphAdvance / SCALE || 24,
    ].forEach((value, i) => view.setFloat64(8 + 8 * i, value, true));
    record.set(glyph.data, HEADER);
    return record;
  }
}

let shared: Promise<Ideographs> | undefined;

/** Load `@mapbox/tiny-sdf` on demand so environments without `OffscreenCanvas` never import it. */
export function loadIdeographs(): Promise<Ideographs> {
  return shared ??= import('@mapbox/tiny-sdf').then(({ default: TinySDF }) => new Ideographs(options => new TinySDF(options)));
}
