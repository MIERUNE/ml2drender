const budget = 1000 / 60;

function percentiles(durations: number[]) {
  const sorted = [...durations].sort((a, b) => a - b);
  const percentile = (p: number) => sorted[Math.ceil(sorted.length * p) - 1];
  return { p50: percentile(.5), p95: percentile(.95), p99: percentile(.99) };
}

// A frame answers every outstanding input up to its camera, including any
// intermediate cameras coalesced by the worker proxy. Ignore fade-only redraws.
export function panResponse(inputs: number[], frames: { index: number; at: number }[]) {
  const delays: number[] = [];
  let displayed = 0;
  for (const { index, at } of frames) {
    if (index < delays.length - 1 || index >= inputs.length) throw Error('Unexpected camera order');
    if (index < delays.length) continue;
    displayed++;
    while (delays.length <= index) {
      const ms = at - inputs[delays.length];
      if (ms < 0) throw Error('Frame precedes input');
      delays.push(ms);
    }
  }
  if (!inputs.length || delays.length !== inputs.length) throw Error('Missing final pan frame');
  return { inputs: inputs.length, displayed, ...percentiles(delays) };
}

export function motionStats(durations: number[], intervals: number[]) {
  return {
    frames: durations.length,
    ...percentiles(durations),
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
