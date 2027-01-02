import assert from 'node:assert/strict';

// Build a dictionary from recurring pairs of words, numbers and punctuation.
// Keeping numbers separate lets nearby UTM zones share long stretches of JSON.
export function pack(definitions: string[]) {
  const words = new Map<string, number>();
  let rows = definitions.map(text => {
    assert(!text.includes('~'), 'Reserved EPSG dictionary marker');
    const tokens = text.match(/[A-Za-z]+|[0-9]+|[^A-Za-z0-9]+/g);
    assert(tokens);
    return tokens.map(word => {
      if (!words.has(word)) words.set(word, words.size);
      return words.get(word)!;
    });
  });
  const symbols: (string | [number, number])[] = [...words.keys()];
  // In each pass merge repeated pairs, preferring the more common pair when
  // two overlap. Both children always precede their parent in the dictionary.
  for (;;) {
    const pairs = new Map<string, { count: number; id?: number }>();
    const counts = rows.map(row => row.slice(1).map((right, i) => {
      const key = row[i] + ',' + right;
      if (!pairs.has(key)) pairs.set(key, { count: 0 });
      const pair = pairs.get(key)!;
      pair.count++;
      return pair;
    }));
    const before = symbols.length;
    rows = rows.map((row, r) => {
      const next = [];
      for (let i = 0; i < row.length; i++) {
        const pair = counts[r][i];
        if (pair?.count > 1 && pair.count >= (counts[r][i + 1]?.count ?? 0)) {
          pair.id ??= symbols.push([row[i], row[i + 1]]) - 1;
          next.push(pair.id);
          i++;
        } else {
          next.push(row[i]);
        }
      }
      return next;
    });
    if (symbols.length === before) break;
  }

  // Inline small or rarely reused symbols. A reference costs three characters.
  // A 20-byte savings threshold keeps the dictionary small even after gzip.
  const uses = new Uint32Array(symbols.length);
  for (const row of [...rows, ...symbols]) {
    if (Array.isArray(row)) for (const id of row) uses[id]++;
  }
  const dictionary: string[] = [];
  const encoded: string[] = [];
  const join = (row: number[]) => row.map(id => encoded[id]).join('');
  for (const [id, symbol] of symbols.entries()) {
    const text = Array.isArray(symbol) ? join(symbol) : symbol;
    if ((text.length - 3) * (uses[id] - 1) > 20) {
      assert(dictionary.length < 36 ** 2, 'EPSG dictionary exceeds two base-36 digits');
      encoded.push('~' + dictionary.length.toString(36).padStart(2, '0'));
      dictionary.push(text);
    } else {
      encoded.push(text);
    }
  }
  return { dictionary, records: rows.map(join) };
}
