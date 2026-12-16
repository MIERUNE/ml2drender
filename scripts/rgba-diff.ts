// Straight RGBA is what the API returns. Compare premultiplied values too:
// division by a small alpha can amplify a one-byte rounding difference.
type Pixels = Uint8Array | Uint8ClampedArray;

export function rgbaDiff(left: Pixels, right: Pixels) {
  if (left.length !== right.length || left.length % 4) throw new Error('RGBA size mismatch');
  const a = Buffer.from(left.buffer, left.byteOffset, left.byteLength);
  const b = Buffer.from(right.buffer, right.byteOffset, right.byteLength);
  const premul = (buf: Buffer, i: number, c: number) =>
    c === 3 ? buf[i + c] : Math.round(buf[i + c] * buf[i + 3] / 255);
  let changed = 0, maxRgba = 0, maxPremul = 0;
  if (!a.equals(b)) {
    for (let i = 0; i < a.length; i += 4) {
      if (a.readUInt32LE(i) === b.readUInt32LE(i)) continue;
      changed++;
      for (let c = 0; c < 4; c++) {
        maxRgba = Math.max(maxRgba, Math.abs(a[i + c] - b[i + c]));
        maxPremul = Math.max(maxPremul, Math.abs(premul(a, i, c) - premul(b, i, c)));
      }
    }
  }
  return {changed, maxRgba, maxPremul};
}
