import assert from 'node:assert/strict';
import type { MapSession } from '../src/index.ts';

// An 8 CSS px red square and a synthetic glyph. No network or font dependencies.
export async function symbolResources(session: MapSession) {
  const result = await session.submit({
    view: { center: [0, 0], width: 8, height: 8, zoom: 0 },
    style: { version: 8, sources: {}, layers: [
      { id: 'red', type: 'background', paint: { 'background-color': 'red' } },
    ] },
  });
  assert.equal(result.status, 'applied');
  const frame = await session.render();
  assert.ok(frame);
  const png = await frame.image.toPng();
  session.dispose();
  const sheet = new TextEncoder().encode(JSON.stringify({
    square: { x: 0, y: 0, width: 8, height: 8, pixelRatio: 1 },
  }));
  // Glyph A, 4×4 with a 3 px SDF border. Each field fits a one-byte length.
  const field = (tag: number, bytes: number[]) => [tag * 8 + 2, bytes.length, ...bytes];
  const glyph = new Uint8Array(field(1, field(3, [
    8, 65, ...field(2, Array(100).fill(255)), 24, 4, 32, 4, 40, 6, 48, 20, 56, 10,
  ])));
  return async (url: string) => {
    if (url.endsWith('.json')) return sheet;
    if (url.endsWith('.png')) return png;
    if (url.endsWith('/0-255.pbf')) return glyph;
    throw new Error('Unexpected symbol resource ' + url);
  };
}
