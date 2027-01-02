// Draws prepared frames with the executor of the package. render-tests.ts calls it.
import { Executor } from '../../../packages/ml2drender/src/webgpu/executor.ts';

let executor: Executor | undefined;
let trouble = '';

async function open() {
  trouble = '';
  const canvas = document.createElement('canvas');
  return Executor.create(canvas, error => { trouble ||= error.message; });
}

/** Draw the frame of a case and hand over its straight-alpha pixels, or why there are none. */
async function draw(id: string): Promise<string | undefined> {
  const path = `/frames/${encodeURIComponent(id)}`;
  const { samples, sizes } = await (await fetch(`${path}?json`)).json() as { samples: 1 | 4; sizes: number[] };
  const bytes = new Uint8Array(await (await fetch(path)).arrayBuffer());
  const gpu = executor ??= await open();
  try {
    gpu.setSceneSamples(samples);
    const pictures: Uint8Array[] = [];
    let start = 0;
    for (const size of sizes) {
      gpu.reset();
      gpu.prepare({ bytes: bytes.slice(start, start += size) });
      gpu.present();
      if (gpu.skipped.length) return `skipped ${gpu.skipped.map(({ layer, reason }) => `${layer}: ${reason}`).join('; ')}`;
      pictures.push(await gpu.pixels());
      await gpu.idle();
      if (trouble) throw new Error(trouble);
    }
    const pixels = pictures.length === 1 ? pictures[0]!
      : Uint8Array.from(pictures[0]!, (_, i) => Math.round(pictures.reduce((sum, p) => sum + p[i]!, 0) / pictures.length));
    // The canvas holds premultiplied colors. The references do not.
    for (let i = 0; i < pixels.length; i += 4) {
      const alpha = pixels[i + 3]!;
      if (alpha && alpha < 255) for (let k = i; k < i + 3; k++) pixels[k] = Math.min(255, Math.round(pixels[k]! * 255 / alpha));
    }
    await fetch(path, { method: 'POST', body: pixels as Uint8Array<ArrayBuffer> });
  } catch (error) {
    // The next case starts on another device.
    gpu.destroy();
    executor = undefined;
    return error instanceof Error ? error.message : String(error);
  }
}

declare global { interface Window { draw: typeof draw; adapter(): Promise<string> } }
window.draw = draw;
window.adapter = async () => {
  const { vendor, architecture, description } = (executor ??= await open()).info;
  return [vendor, architecture, description].filter(Boolean).join(' ');
};
