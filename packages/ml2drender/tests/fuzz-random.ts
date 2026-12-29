/** A reproducible stream of integers below n (splitmix32). */
export function randomInt(seed: number) {
  let state = seed | 0;
  return (n: number) => {
    state = (state + 0x9e3779b9) | 0;
    let x = Math.imul(state ^ (state >>> 16), 0x21f0aaad);
    x = Math.imul(x ^ (x >>> 15), 0x735a2d97);
    return ((x ^ (x >>> 15)) >>> 0) % n;
  };
}
