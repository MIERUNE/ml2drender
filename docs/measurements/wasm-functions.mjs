// Compare the linked modules before using the name section to label production functions.
// Usage and size definitions are in wasm-functions.md.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

function reader(bytes) {
  let pos = 0;
  function uint() {
    let n = 0;
    for (let shift = 0; shift <= 28; shift += 7) {
      const b = bytes.readUInt8(pos++);
      n += (b & 127) * 2 ** shift;
      if (b < 128) return n;
    }
    throw new Error('Invalid u32');
  }
  function take(n) {
    const start = pos;
    pos += n;
    const part = bytes.subarray(start, pos);
    assert.equal(part.length, n);
    return part;
  }
  function* sections() {
    while (pos < bytes.length) yield [bytes.readUInt8(pos++), take(uint())];
  }
  return { uint, take, sections, remaining: () => bytes.length - pos };
}

function load(path) {
  const bytes = readFileSync(path);
  const module = new WebAssembly.Module(bytes);
  const sections = [...reader(bytes.subarray(8)).sections()].filter(([id]) => id !== 0);
  return { module, sections, size: bytes.length };
}

const [production, named] = process.argv.slice(2).map(load);
assert(production && named, 'Pass the stripped build followed by the build with names');
assert.equal(production.sections.length, named.sections.length);
for (const [i, [id, payload]] of production.sections.entries()) {
  const [otherId, other] = named.sections[i];
  assert(id === otherId && payload.equals(other), 'Mismatched Wasm section ' + id);
}

const names = new Map();
for (const section of WebAssembly.Module.customSections(named.module, 'name')) {
  for (const [id, payload] of reader(Buffer.from(section)).sections()) {
    if (id !== 1) continue;
    const r = reader(payload);
    for (let n = r.uint(); n > 0; n--) {
      const index = r.uint();
      names.set(index, r.take(r.uint()).toString());
    }
    assert.equal(r.remaining(), 0);
  }
}
assert(names.size, 'Missing Wasm function names');
const imports = WebAssembly.Module.imports(production.module).filter(i => i.kind === 'function').length;
const sections = new Map(production.sections);
const code = reader(sections.get(10));
const count = code.uint();
const rows = [];
let bodies = 0;
for (let i = 0; i < count; i++) {
  const index = imports + i;
  const size = code.uint();
  code.take(size);
  bodies += size;
  rows.push({ index, size, name: names.get(index) ?? '' });
}
assert.equal(code.remaining(), 0);
console.error({ bytes: production.size, code: sections.get(10).length, data: sections.get(11)?.length ?? 0,
  bodies, count, unnamed: rows.filter(r => !r.name).length });
for (const { index, size, name } of rows.sort((a, b) => b.size - a.size)) {
  console.log([size, index, name].join('\t'));
}
