// Counts the visible layers of style files that the prototype can draw, and what the others need.
// It reads declarations only: node coverage.mjs style.json...
import { readFileSync } from 'node:fs';
import { basename } from 'node:path';

const NEEDS = {
  fill: ['fill-pattern', 'fill-layer-opacity', 'fill-layer-blend'],
  line: ['line-pattern', 'line-gradient', 'line-layer-opacity', 'line-layer-blend'],
  background: ['background-pattern'],
};
/** Why labels cannot be drawn. A value that depends on the zoom counts as every value it can have. */
function symbolNeeds({ layout = {} }) {
  const needs = [];
  const drawn = [['text-field', 'text'], ['icon-image', 'icon']].filter(([key]) => layout[key] != null).map(([, part]) => part);
  if (JSON.stringify(layout['symbol-placement'] ?? 'point').includes('"line')
    && drawn.some(part => layout[`${part}-rotation-alignment`] !== 'viewport')) needs.push('labels along a line');
  if (drawn.some(part => layout[`${part}-rotate`])) needs.push('turned labels');
  return needs;
}
const all = new Map();
let layers = 0, drawn = 0;
const files = process.argv.slice(2);
for (const file of files) {
  const visible = JSON.parse(readFileSync(file, 'utf8')).layers.filter(l => l.layout?.visibility !== 'none');
  const own = new Map();
  let count = 0;
  visible.forEach((layer, i) => {
    const needs = layer.type === 'symbol' ? symbolNeeds(layer) : NEEDS[layer.type]?.filter(key => layer.paint?.[key] != null) ?? [layer.type];
    if (layer.type === 'background' && i) needs.push('background above others');
    if (!needs.length) count++;
    for (const need of needs) own.set(need, (own.get(need) ?? 0) + 1);
  });
  for (const [need, n] of own) {
    const [sum, styles] = all.get(need) ?? [0, 0];
    all.set(need, [sum + n, styles + 1]);
  }
  layers += visible.length;
  drawn += count;
  console.log(`${basename(file)}: ${count} of ${visible.length}`, Object.fromEntries(own));
}
console.log(`\n${drawn} of ${layers} layers`);
for (const [need, [n, styles]] of [...all].sort((a, b) => b[1][0] - a[1][0])) console.log(`${need}: ${n} layers in ${styles} of ${files.length} styles`);
