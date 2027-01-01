// Classify the workload by what the style exercises, regardless of runtime or viewport size.
export function workload(style: string): 'realistic' | 'micro' {
  if (style.startsWith('real-world/')) return 'realistic';
  switch (style) {
    case 'bright':
    case 'basic':
    case 'dem':
    case 'satellite':
    case 'globe':
    case 'americana':
    case 'omt-liberty':
    case 'omt-bright':
    case 'omt-positron':
      return 'realistic';
    case 'halfCovered':
    case 'wideLines':
    case 'smallRings':
    case 'comb':
    case 'fill':
    case 'line':
    case 'buildings':
    case 'buildings, shadows and ambient occlusion':
    case 'globe-fill':
    case 'lengths':
    case 'lines':
    case 'lines32':
    case 'lineLabels':
    case 'labels':
    case 'uniqueLabels':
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

// CPU clocks can tick in whole milliseconds. Repeat a sample that takes `ms` until it takes about `target` ms,
// so that one tick stays a small part of it. A coarse clock can also report zero.
export const repeatsFor = (target: number, ms: number) => Math.max(1, Math.round(target / Math.max(1, ms)));

const percentOf = (ratio: number) => Number((ratio * 100).toFixed(1));

export function isConclusive(ratio: number, pairs: number[]): boolean {
  const percent = percentOf(ratio);
  if (Math.abs(percent) < 1) return true;
  // Compare adjacent runs in each round. Ties provide no evidence in either direction.
  const agreeing = pairs.filter((d) => Math.sign(percent) * percentOf(d) >= 1).length;
  return pairs.length >= 5 && agreeing >= Math.ceil(pairs.length * 0.8);
}

// Use the displayed precision for labels. The CI gate uses the unrounded ratio.
export function change(ratio: number, pairs: number[]): string {
  const percent = percentOf(ratio);
  const delta = `${percent >= 0 ? '+' : ''}${percent.toFixed(1)}%`;
  const magnitude = Math.abs(percent);
  if (magnitude < 1) return `${delta} ⚪`;
  if (!isConclusive(ratio, pairs)) return `${delta} ≈`;
  const mark = percent < 0 ? (magnitude >= 5 ? '🚀' : '🟢') : (magnitude >= 5 ? '🔴' : '🟠');
  return `${delta} ${mark}`;
}

export const MEMORY_REGRESSION_MIN_BYTES = 1024 * 1024;

export function memoryRegressed(
  baseBytes: number,
  headBytes: number,
  threshold: number,
  minDeltaBytes = MEMORY_REGRESSION_MIN_BYTES,
): boolean {
  if (!(baseBytes > 0 && headBytes > baseBytes)) return false;
  return headBytes - baseBytes >= minDeltaBytes && (headBytes - baseBytes) / baseBytes > threshold;
}

export function memoryChange(baseBytes: number, headBytes: number): string {
  if (!(baseBytes > 0 && headBytes > 0)) return '-';
  const ratio = headBytes / baseBytes - 1;
  const percent = percentOf(ratio);
  const delta = `${percent >= 0 ? '+' : ''}${percent.toFixed(1)}%`;
  const magnitude = Math.abs(percent);
  if (magnitude < 1) return `${delta} ⚪`;
  const mark = percent < 0 ? (magnitude >= 5 ? '🚀' : '🟢') : (magnitude >= 5 ? '🔴' : '🟠');
  return `${delta} ${mark}`;
}

export const legend = '⚪ under 1% change · 🟢 faster · 🚀 at least 5% faster · 🟠 slower · 🔴 at least 5% slower. '
  + '≈ inconclusive. Color requires at least 5 rounds and a change of at least 1% in the same direction in 80% or more of pairs. '
  + 'Spread is the largest IQR/median across variants.';
