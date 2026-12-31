export interface Rows<T = unknown> {
  /** Pairs of a position in the previous array, or -1 for `added`, and a number of rows. */
  readonly runs: number[];
  readonly added: T[];
}

/** Describe `next` by the rows it shares with `previous`. Any two arrays give a correct result. */
export function diffRows<T>(previous: readonly T[], next: readonly T[]): Rows<T> {
  const runs: number[] = [];
  const added: T[] = [];
  const push = (at: number) => {
    const last = runs.length - 2;
    if (last >= 0 && (at < 0 ? runs[last] < 0 : runs[last] >= 0 && runs[last] + runs[last + 1] === at)) runs[last + 1]++;
    else runs.push(at, 1);
  };
  let at = 0;
  let searches = 0;
  let positions: Map<unknown, number> | undefined;
  for (let i = 0; i < next.length; i++) {
    const row = next[i];
    if (at < previous.length && previous[at] === row) {
      push(at++);
      continue;
    }
    // Search unless the next rows line up, as when this one was replaced in place.
    // A few searches cost less than a table of all rows.
    let found = -1;
    if (previous.length && (i + 1 >= next.length || previous[at + 1] !== next[i + 1])) {
      if (searches++ < 4) found = previous.indexOf(row);
      else found = (positions ??= new Map(previous.map((r, j) => [r, j]))).get(row) ?? -1;
    }
    if (found >= 0) {
      push(found);
      at = found + 1;
    } else {
      push(-1);
      added.push(row);
      // Replaced, unless the next row shows that this one was inserted.
      if (i + 1 >= next.length || previous[at] !== next[i + 1]) at++;
    }
  }
  return { runs, added };
}

export function joinRows<T>(previous: readonly T[], { runs, added }: Rows<T>): T[] {
  const out: T[] = [];
  let next = 0;
  for (let r = 0; r < runs.length; r += 2) {
    const from = runs[r] < 0 ? added : previous;
    let at = runs[r] < 0 ? next : runs[r];
    const end = at + runs[r + 1];
    if (runs[r] < 0) next = end;
    while (at < end) out.push(from[at++]);
  }
  return out;
}
