import type { Change, Point } from './edit-engine.ts';

// Only for this fixture's numeric IDs, two finite coordinates, and JSON attributes.
// Always allocate our own buffers. The host keeps its original points for edits.
type Bytes = Uint8Array<ArrayBuffer>;
export type Input = Bytes | { triples: Float64Array<ArrayBuffer>; attributes?: Bytes };
const encode = (value: unknown) => new TextEncoder().encode(JSON.stringify(value));
const decode = (bytes: Bytes) => JSON.parse(new TextDecoder().decode(bytes));

export function encodeInput(change: Change, flat: boolean) {
  if (!flat || 'replace' in change) {
    const payload = encode(change);
    return { payload, transfer: [payload.buffer] };
  }

  const triples = new Float64Array(change.features.length * 3);
  let hasAttributes = false;
  for (let i = 0; i < change.features.length; i++) {
    const { id, geometry, properties } = change.features[i];
    const [x, y] = geometry.coordinates;
    triples[3 * i] = id;
    triples[3 * i + 1] = x;
    triples[3 * i + 2] = y;
    hasAttributes ||= Object.keys(properties).length !== 0;
  }
  const attributes = hasAttributes ? encode(change.features.map(f => f.properties)) : undefined;
  const transfer = [triples.buffer];
  if (attributes) transfer.push(attributes.buffer);
  return { payload: { triples, attributes }, transfer };
}

export function decodeInput(payload: Input): Change {
  if (payload instanceof Uint8Array) return decode(payload);
  const { triples, attributes } = payload;
  const properties = attributes ? decode(attributes) : undefined;
  const features = new Array<Point>(triples.length / 3);
  for (let i = 0; i < features.length; i++) {
    features[i] = {
      type: 'Feature',
      id: triples[3 * i],
      geometry: { type: 'Point', coordinates: [triples[3 * i + 1], triples[3 * i + 2]] },
      properties: properties?.[i] ?? {},
    };
  }
  return { features };
}
