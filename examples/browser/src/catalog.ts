import type { StyleSpecification } from 'maplibre-gl';
import { loadCrs, type Projection, projectionOf, projections } from './crs.ts';
import { stylePresets } from './styles.ts';
import { TileWorker } from './worker-client.ts';

const SIZE = 256;

/** Draws the default parameter set of every projection with ml2drender, in the order of the cards. */
async function drawThumbnails(wasm: Promise<WebAssembly.Module>, cards: Map<Projection, HTMLCanvasElement>) {
  const worker = new TileWorker(1);
  try {
    worker.setModule(await wasm);
    const style: StyleSpecification = JSON.parse(await stylePresets[0].load());
    // Only land and water. Lines and labels are too fine for the size.
    await worker.init({ ...style, layers: style.layers.filter(({ type }) => type === 'background' || type === 'fill') });
    const { signal } = new AbortController();
    for (const [{ name, presets: [{ key }] }, canvas] of cards) {
      try {
        const crs = key ? await loadCrs(key) : undefined;
        // Around a small area, enough of the surroundings to recognize it.
        const width = crs && Math.max(crs.area, crs.extent / 20);
        const { bitmap } = await worker.render({ z: 0, x: 0, y: 0, tileSize: SIZE, pixelRatio: 1, margin: 0 }, crs && {
          name: `thumbnail:${key}`, projjson: crs.definition,
          tileMatrixSet: {
            origin: [crs.origin[0] + (crs.extent - width!) / 2, crs.origin[1] - (crs.extent - width!) / 2],
            extentAtZoom0: width!,
          },
        }, signal);
        canvas.getContext('bitmaprenderer')!.transferFromImageBitmap(bitmap);
      } catch (error) {
        console.warn(`No thumbnail for ${name}`, error);
      }
    }
  } finally {
    worker.dispose();
  }
}

/** Fills `panel` with a card for each projection. */
export function createCatalog(panel: HTMLElement, wasm: Promise<WebAssembly.Module>, choose: (projection: Projection) => void) {
  const canvases = new Map<Projection, HTMLCanvasElement>();
  const buttons = new Map<Projection, HTMLButtonElement>();
  const card = (projection: Projection) => {
    const button = document.createElement('button');
    button.type = 'button';
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = SIZE;
    const title = document.createElement('b');
    title.textContent = projection.name;
    const small = document.createElement('small');
    small.textContent = projection.property;
    button.append(canvas, title, small);
    button.onclick = () => choose(projection);
    canvases.set(projection, canvas);
    buttons.set(projection, button);
    return button;
  };
  for (const [group, members] of Map.groupBy(projections, projection => projection.group)) {
    const section = document.createElement('section');
    const heading = document.createElement('h2');
    heading.textContent = group;
    const cards = document.createElement('div');
    cards.append(...members.map(card));
    section.append(heading, cards);
    panel.append(section);
  }
  let drawn = false;
  return {
    /** Marks the projection of the current CRS. */
    select(key: string) {
      const current = projectionOf(key);
      for (const [projection, button] of buttons) button.ariaPressed = String(projection === current);
    },
    /** Shows the current projection, and draws the thumbnails the first time. */
    opened(key: string) {
      buttons.get(projectionOf(key))?.scrollIntoView({ block: 'nearest' });
      if (drawn) return;
      drawn = true;
      drawThumbnails(wasm, canvases).catch(error => { drawn = false; console.warn(error); });
    },
  };
}
