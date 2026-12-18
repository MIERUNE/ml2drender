// Classify the workload by what the style exercises, regardless of runtime or viewport size.
export function workload(style: string): 'realistic' | 'micro' {
  switch (style) {
    case 'bright':
    case 'basic':
    case 'dem':
    case 'satellite':
    case 'americana':
    case 'omt-liberty':
    case 'omt-bright':
    case 'omt-positron':
      return 'realistic';
    case 'fill':
    case 'line':
    case 'lengths':
    case 'lines':
    case 'lines32':
    case 'labels':
    case 'japanese':
    case 'akihabara':
    case 'icons':
      return 'micro';
    default:
      throw new Error(`Unclassified benchmark style: ${style}`);
  }
}

export const median = (xs: number[]) => {
  const s = [...xs].sort((a, b) => a - b);
  return s.length % 2 ? s[s.length >> 1] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
};

export function pairedChanges(base: number[], head: number[]): number[] {
  return head.map((time, i) => time / base[i] - 1);
}

const percentOf = (ratio: number) => Number((ratio * 100).toFixed(1));

// Use the displayed precision for labels. The CI gate uses the unrounded ratio.
export function change(ratio: number, pairs: number[]): string {
  const percent = percentOf(ratio);
  const delta = `${percent >= 0 ? '+' : ''}${percent.toFixed(1)}%`;
  const magnitude = Math.abs(percent);
  if (magnitude < 1) return `${delta} ⚪`;
  // Compare adjacent runs in each round. Ties provide no evidence in either direction.
  const agreeing = pairs.filter((d) => Math.sign(percent) * percentOf(d) >= 1).length;
  if (pairs.length < 5 || agreeing < Math.ceil(pairs.length * 0.8)) return `${delta} ≈`;
  const mark = percent < 0 ? (magnitude >= 5 ? '🚀' : '🟢') : (magnitude >= 5 ? '🔴' : '🟠');
  return `${delta} ${mark}`;
}

export const legend = '⚪ under 1% change · 🟢 faster · 🚀 at least 5% faster · 🟠 slower · 🔴 at least 5% slower. '
  + '≈ inconclusive. Color requires at least 5 rounds and a change of at least 1% in the same direction in 80% or more of pairs. '
  + 'Spread is the largest IQR/median across variants.';
