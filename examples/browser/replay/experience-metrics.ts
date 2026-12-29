const budget = 1000 / 60;

export function motionStats(durations: number[], intervals: number[]) {
  const sorted = [...durations].sort((a, b) => a - b);
  const percentile = (p: number) => sorted[Math.ceil(sorted.length * p) - 1];
  return {
    frames: durations.length,
    p50: percentile(.5), p95: percentile(.95), p99: percentile(.99),
    overrun: durations.reduce((sum, ms) => sum + Math.max(0, ms - budget), 0),
    // Only rAF timestamps reveal missed opportunities between draws.
    missed: intervals.reduce((sum, ms) => sum + Math.max(0, Math.round(ms / budget) - 1), 0),
  };
}

// Track feature identities only while the camera is stationary.
export function labelStats(frames: Set<string>[]) {
  const shown = new Set<string>(), withdrawn = new Set<string>(), returned = new Set<string>();
  let previous = new Set<string>();
  for (const frame of frames) {
    for (const key of previous) if (!frame.has(key)) withdrawn.add(key);
    for (const key of frame) {
      shown.add(key);
      if (withdrawn.has(key)) returned.add(key);
    }
    previous = frame;
  }
  return { shown: shown.size, withdrawn: withdrawn.size, returned: returned.size, final: previous.size };
}
