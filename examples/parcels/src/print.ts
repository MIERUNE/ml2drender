import {
  MapRenderer,
  type Crs,
  type GlyphLoader,
  type ProjectedBatch,
  type RenderedImage,
  type StyleSpecification,
  type View,
} from '../../../packages/ml2drender/src/index.ts';

export interface PrintExportResult {
  readonly dpi: number;
  readonly pixelRatio: number;
  readonly width: number;
  readonly height: number;
  readonly renderMs: number;
  readonly image: RenderedImage;
}

/**
 * Render the exact same logical extent and CSS-px style scale at a target print DPI
 * using the CPU `MapRenderer` (no edit index, no session state).
 *
 * 1 CSS px = 1/96 inch, so `pixelRatio = dpi / 96` sharpens output without
 * changing style zoom, line-width proportions, or label placement.
 */
export async function exportPrintCpu(
  style: StyleSpecification,
  crs: Crs,
  screenView: View,
  dpi: number,
  options: {
    wasm?: WebAssembly.Module;
    loadGlyphs?: GlyphLoader;
    batches?: Readonly<Record<string, ProjectedBatch>>;
  } = {},
): Promise<PrintExportResult> {
  const pixelRatio = dpi / 96;
  const renderer = await MapRenderer.init(style, {
    wasm: options.wasm,
    loadGlyphs: options.loadGlyphs,
    cache: { ttlMs: 0 },
  });
  try {
    const start = performance.now();
    const image = await renderer.projected(crs).renderView(
      { ...screenView, pixelRatio },
      options.batches ? { batches: options.batches } : undefined,
    );
    const renderMs = performance.now() - start;
    return {
      dpi,
      pixelRatio,
      width: image.width,
      height: image.height,
      renderMs,
      image,
    };
  } finally {
    renderer.dispose();
  }
}

export interface PrintParityMetrics {
  /** Fraction of logical CSS pixels whose box-downsampled RGB is within `tolerance` of 1x screen. */
  readonly withinToleranceRatio: number;
  /** Mean per-channel RGB difference (0..255) after area-averaging print pixels back to CSS pixels. */
  readonly meanAbsDiff: number;
  /** Maximum per-channel RGB difference across all CSS pixels. */
  readonly maxAbsDiff: number;
}

/**
 * Compare a high-DPI print image against a 96 dpi (1x) screen image of the same
 * logical CSS dimensions by area-averaging each CSS pixel footprint.
 */
export function comparePrintToScreen(
  screen: RenderedImage,
  print: RenderedImage,
  tolerance = 24,
): PrintParityMetrics {
  const sx = print.width / screen.width;
  const sy = print.height / screen.height;
  let totalDiff = 0;
  let maxDiff = 0;
  let within = 0;
  const pixels = screen.width * screen.height;

  for (let y = 0; y < screen.height; y++) {
    const y0 = Math.floor(y * sy);
    const y1 = Math.max(y0 + 1, Math.min(print.height, Math.ceil((y + 1) * sy)));
    for (let x = 0; x < screen.width; x++) {
      const x0 = Math.floor(x * sx);
      const x1 = Math.max(x0 + 1, Math.min(print.width, Math.ceil((x + 1) * sx)));
      let r = 0, g = 0, b = 0, count = 0;
      for (let py = y0; py < y1; py++) {
        for (let px = x0; px < x1; px++) {
          const i = (py * print.width + px) * 4;
          r += print.data[i];
          g += print.data[i + 1];
          b += print.data[i + 2];
          count++;
        }
      }
      const si = (y * screen.width + x) * 4;
      const dr = Math.abs(r / count - screen.data[si]);
      const dg = Math.abs(g / count - screen.data[si + 1]);
      const db = Math.abs(b / count - screen.data[si + 2]);
      const d = Math.max(dr, dg, db);
      totalDiff += (dr + dg + db) / 3;
      if (d > maxDiff) maxDiff = d;
      if (d <= tolerance) within++;
    }
  }

  return {
    withinToleranceRatio: within / pixels,
    meanAbsDiff: totalDiff / pixels,
    maxAbsDiff: maxDiff,
  };
}

/** Measure dark label-ink centroid in CSS coordinates inside a CSS-px box. */
export function measureLabelInkCentroid(
  image: RenderedImage,
  cssWidth: number,
  cssHeight: number,
  cssBox: readonly [x0: number, y0: number, x1: number, y1: number],
): { count: number; cssX: number; cssY: number } {
  const sx = image.width / cssWidth;
  const sy = image.height / cssHeight;
  const x0 = Math.max(0, Math.floor(cssBox[0] * sx));
  const y0 = Math.max(0, Math.floor(cssBox[1] * sy));
  const x1 = Math.min(image.width, Math.ceil(cssBox[2] * sx));
  const y1 = Math.min(image.height, Math.ceil(cssBox[3] * sy));
  let count = 0;
  let sumX = 0;
  let sumY = 0;
  for (let py = y0; py < y1; py++) {
    for (let px = x0; px < x1; px++) {
      const i = (py * image.width + px) * 4;
      // Label text color is #0f172a (r=15, g=23, b=42); outline is #1e293b.
      // Exclude the parcel fills (>200) and halo (255).
      if (image.data[i] < 60 && image.data[i + 1] < 70 && image.data[i + 2] < 90) {
        count++;
        sumX += (px + 0.5) / sx;
        sumY += (py + 0.5) / sy;
      }
    }
  }
  return count > 0 ? { count, cssX: sumX / count, cssY: sumY / count } : { count: 0, cssX: NaN, cssY: NaN };
}
