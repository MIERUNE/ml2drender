// Use the displayed precision for labels. The CI gate uses the unrounded ratio.
export function change(ratio: number, spreadPercent: number): string {
  const percent = Number((ratio * 100).toFixed(1));
  const delta = `${percent >= 0 ? '+' : ''}${percent.toFixed(1)}%`;
  const magnitude = Math.abs(percent);
  if (magnitude < 1) return `${delta} ⚪`;
  const mark = percent < 0 ? (magnitude >= 5 ? '🚀' : '🟢') : (magnitude >= 5 ? '🔴' : '🟠');
  return `${delta} ${mark}${magnitude <= spreadPercent ? ' ≈' : ''}`;
}

export const legend = '⚪ under 1% change · 🟢 faster · 🚀 at least 5% faster · 🟠 slower · 🔴 at least 5% slower. '
  + '≈ flags a colored change within the measured spread (largest IQR/median across variants).';
