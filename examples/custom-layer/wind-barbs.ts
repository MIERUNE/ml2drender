// The layer of wind-barbs.rs in TypeScript. Both return the same bytes.
const STAFF = 26, FULL = 11, STEP = 4;

export function build(input: Uint8Array): Uint8Array {
  const view = new DataView(input.buffer, input.byteOffset, input.byteLength);
  const number = (i: number) => view.getFloat32(4 * i, true);
  const points = view.getUint32(4, true);
  const column = (k: number, i: number) => 4 + 2 * points + k * points + i;
  const words: number[] = [];
  const colors: number[] = [];
  for (let i = 0; i < points; i++) {
    const angle = number(column(0, i)) * (Math.PI / 180);
    const sin = Math.sin(angle), cos = Math.cos(angle);
    const half = number(column(2, i)) / 2;
    const color = view.getUint32(4 * column(3, i), true);
    const shape = (...corners: [number, number][]) => {
      words.push(number(4 + 2 * i), number(5 + 2 * i));
      for (const [x, y] of corners) {
        for (const v of [x * cos - y * sin, x * sin + y * cos]) words.push(Math.floor(v * 256 + 0.5) / 256);
      }
      colors.push(color);
    };
    let left = Math.floor(number(column(1, i)) / 5 + 0.5);
    if (left <= 0) {
      shape([-2.5, -2.5], [2.5, -2.5], [2.5, 2.5], [-2.5, 2.5]);
      continue;
    }
    shape([-half, -STAFF], [half, -STAFF], [half, 0], [-half, 0]);
    let y = -STAFF;
    for (; left >= 10; left -= 10, y += 2 * STEP) {
      shape([0, y], [FULL, y], [0, y + 1.5 * STEP], [0, y + 1.5 * STEP]);
    }
    for (; left >= 2; left -= 2, y += STEP) {
      shape([0, y], [FULL, y - STEP], [FULL, y - STEP + 2 * half], [0, y + 2 * half]);
    }
    if (left === 1) {
      if (y === -STAFF) y += STEP;
      shape([0, y], [FULL / 2, y - STEP / 2], [FULL / 2, y - STEP / 2 + 2 * half], [0, y + 2 * half]);
    }
  }
  const out = new DataView(new ArrayBuffer(8 + 48 * colors.length));
  out.setUint32(0, 1, true);
  out.setUint32(4, colors.length, true);
  colors.forEach((color, i) => {
    const at = 8 + 48 * i;
    for (let k = 0; k < 10; k++) out.setFloat32(at + 4 * k, words[10 * i + k], true);
    out.setUint32(at + 40, color, true);
    out.setUint32(at + 44, 1, true);
  });
  return new Uint8Array(out.buffer);
}
