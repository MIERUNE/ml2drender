let segmenter: Intl.Segmenter | null | undefined;

/**
 * Replace the UTF-16 code units of a label with 1 where a word starts and 0 elsewhere. Return 0, and leave them,
 * if the host has no `Intl.Segmenter`. Called by the Wasm module, so it must not throw.
 */
export function markWordStarts(units: Uint16Array): number {
  try {
    // Loading the dictionaries takes time, so wait for a label that needs them.
    segmenter ??= typeof Intl === 'object' && Intl.Segmenter ? new Intl.Segmenter('und', { granularity: 'word' }) : null;
    if (!segmenter) return 0;
    let text = '';
    for (const unit of units) text += String.fromCharCode(unit);
    const starts = Array.from(segmenter.segment(text), (s) => s.index);
    units.fill(0);
    for (const i of starts) units[i] = 1;
    return 1;
  } catch {
    return 0;
  }
}
