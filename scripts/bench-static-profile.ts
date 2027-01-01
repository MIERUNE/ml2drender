// Group samples in the V8 call tree. Rust v0 names contain length-prefixed identifiers.
// Keep unmatched samples visible when inlining, the toolchain or the renderer changes.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import type {Profiler} from 'node:inspector';

function group(stack: string[]): string {
  if (stack.includes('encode_png')) return 'PNG';
  if (stack.includes('renderer_free')) return 'renderer teardown';
  if (stack.some(name => /^(renderer_new|renderer_from_style|style_compile)/.test(name))) return 'renderer creation and style';
  if (stack.some(name => name.startsWith('renderer_provide'))) return 'resource delivery';
  if (stack.includes('renderer_needs')) return 'resource discovery';
  if (!stack.includes('renderer_render')) return 'host and other calls';

  const path = stack.join(' ');
  if (/4fill(?:3cpu4draw|9draw_fill)/.test(path)) {
    if (/10FillBucket(?:5build|3new)/.test(path)) return 'fill / bucket';
    if (path.includes('13boundary_lazy') || path.includes('6earcut')) return 'fill / boundary and triangulation';
    if (path.includes('draw_fill_outlines')) return 'fill / outlines';
    return 'fill / remaining draw';
  }
  if (/4line(?:3cpu4draw|9draw_line)/.test(path)) {
    if (path.includes('10LineBucket3new') || path.includes('10tessellate')) return 'line / bucket and tessellation';
    return 'line / remaining draw';
  }
  if (path.includes('6symbol6layout')) return 'symbol / layout';
  if (path.includes('6symbol9placement')) return 'symbol / placement';
  if (path.includes('6symbol4draw')) return 'symbol / draw';
  return 'remaining render';
}

const profile: Profiler.Profile = JSON.parse(readFileSync(process.argv[2], 'utf8'));
const nodes = new Map(profile.nodes.map(node => [node.id, node]));
const detail = process.argv.includes('--detail');
const groups = new Map<number, string[]>();
// These call paths overlap with the stage totals. Count each matching stack once per path.
const paths = {
  'VM runtime': /renderer_(render|needs) .*11ml_style_vm(5style5batch|4expr|6filter|8compiler)/,
  'path loading': /BucketPaths(?:16load_with_loader|18load_with_rounding)/,
  'triangle indices': /6earcut/,
  'line tessellation': /10tessellate/,
  'segment rasterization': /rasterize_segment/,
  'allocator': /8dlmalloc/,
};
function visit(id: number, stack: string[]) {
  const node = nodes.get(id)!;
  stack.push(node.callFrame.functionName);
  const label = group(stack);
  const path = stack.join(' ');
  groups.set(id, detail ? Object.entries(paths).filter(([, pattern]) => pattern.test(path)).map(([name]) => name) : [label]);
  for (const child of node.children ?? []) visit(child, stack);
  stack.pop();
}
visit(profile.nodes[0].id, []);
const counts = new Map<string, number>();
assert(profile.samples?.length, 'No CPU samples');
for (const id of profile.samples) {
  const keys = groups.get(id);
  assert(keys);
  for (const label of keys) {
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
}
assert([...nodes.values()].some(node => node.callFrame.functionName === 'renderer_render'), 'Expected named Wasm frames');
console.log('group,samples,pct');
for (const [name, count] of [...counts].sort()) {
  console.log([name, count, (count * 100 / profile.samples.length).toFixed(2)].join(','));
}
