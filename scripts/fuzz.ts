// Coverage-guided fuzzing with libFuzzer on the pinned toolchain. Instrument the crate under test.
// Run: FUZZ_TARGET=resource LIBFUZZER=<LLVM libclang_rt.fuzzer archive> node scripts/fuzz.ts -max_total_time=60
// Pass a file instead of options to replay one input.
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

const target = process.env.FUZZ_TARGET ?? 'resource';
if (!['resource', 'style', 'webp', 'projection', 'font', 'edits'].includes(target)) {
  throw new Error('Unknown FUZZ_TARGET: ' + target);
}
const { pkg, externs, overflow, source } = target === 'projection'
  ? { pkg: 'ml2d-projection', externs: ['ml2d_projection'], overflow: 'on', source: 'fuzz/projection.rs' }
  : target === 'webp'
  ? { pkg: 'ml2d-webp', externs: ['ml2d_webp'], overflow: 'on', source: 'crates/webp/tests/fuzz/webp.rs' }
  : { pkg: 'ml2d-render', externs: ['ml2d_render', 'serde_json'], overflow: 'off', source: `fuzz/${target}.rs` };
const runtime = process.env.LIBFUZZER;
if (!runtime) throw new Error('Set LIBFUZZER to the LLVM libclang_rt.fuzzer archive.');
const root = join(process.env.CARGO_TARGET_DIR ?? 'target', 'fuzz');
const out = join(root, target);
const corpus = join(out, 'corpus');
const seeds = join(out, 'seeds');
mkdirSync(corpus, { recursive: true });
mkdirSync(seeds, { recursive: true });

const messages = execFileSync('cargo', [
  'rustc', '--locked', '--release', '--target-dir', root, '-p', pkg, '--lib',
  ...(target === 'font' ? ['--features', 'font-faces'] : []),
  '--message-format=json-render-diagnostics', '--', '-Cdebug-assertions=on', `-Coverflow-checks=${overflow}`, '-Cpasses=sancov-module',
  '-Cllvm-args=-sanitizer-coverage-level=3', '-Cllvm-args=-sanitizer-coverage-inline-8bit-counters',
  '-Cllvm-args=-sanitizer-coverage-pc-table', '-Cllvm-args=-sanitizer-coverage-trace-compares',
], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'], maxBuffer: 1 << 28 });
const flags = new Set<string>();
for (const line of messages.trim().split('\n')) {
  const message = JSON.parse(line);
  if (message.reason !== 'compiler-artifact') continue;
  for (const path of message.filenames) {
    // Dependencies include procedural macros, which are dynamic libraries.
    flags.add(`-Ldependency=${dirname(path)}`);
    // Cargo may keep the metadata outside the .rlib, so rustc needs both files.
    if (externs.includes(message.target.name) && /\.(rlib|rmeta)$/.test(path)) flags.add(`--extern=${message.target.name}=${path}`);
  }
}
const binary = join(out, target);
execFileSync('rustc', [
  '--edition=2024', '-O', '-Cpanic=abort', `-Clink-arg=${runtime}`,
  process.platform === 'darwin' ? '-Clink-arg=-lc++' : '-Clink-arg=-lstdc++',
  ...flags, source, '-o', binary,
], { stdio: 'inherit' });

const files = (dir: string, pattern: RegExp) => {
  try {
    return readdirSync(dir, { recursive: true, encoding: 'utf8' }).filter(path => pattern.test(path)).sort().map(path => join(dir, path));
  } catch {
    return [];
  }
};
const seed = (name: string, data: Uint8Array) => writeFileSync(join(seeds, name), data);
if (target === 'webp') {
  const data = 'crates/webp/tests/data';
  for (const name of readdirSync(data).filter(name => name.endsWith('.webp')).sort()) {
    seed(name, readFileSync(join(data, name)));
  }
  seed('rgba', Buffer.from([0, 1, 2, 3, 0, 1, 2, 3, 255]));
  seed('runs', Buffer.from([1, 64, 1, 2, 3, 255, 0, 0, 0, 0, 0]));
} else if (target === 'projection') {
  for (const code of [4326, 3857, 32654, 2056, 2154]) {
    const json = readFileSync(`crates/epsg/data/${code}.json`);
    seed(String(code), json);
    const point = Buffer.alloc(16);
    point.writeDoubleLE(179.99);
    point.writeDoubleLE(-89.99, 8);
    seed(`polar-${code}`, Buffer.concat([point, json]));
  }
  for (const method of ['Orthographic', 'Equal Earth', 'Mollweide']) {
    seed(method, Buffer.from(JSON.stringify({type: 'ProjectedCRS', base_crs: {datum: {ellipsoid: {radius: 6378137}}},
      conversion: {method: {name: method}, parameters: []}})));
  }
} else if (target === 'font') {
  for (const [i, path] of files('fixtures/render/assets/fonts', /\.(woff2|ttf)$/).entries()) {
    const bytes = readFileSync(path);
    if (bytes.length <= 262144) seed('face-' + i, bytes);
  }
} else if (target === 'edits') {
  const paint = {type: 'paint', id: 'l', property: 'line-width', value: 8};
  seed('paint', Buffer.from(JSON.stringify([paint])));
  seed('rollback', Buffer.from(JSON.stringify([paint, {...paint, id: 'missing'}])));
  const feature = {type: 'Feature', id: 1, properties: {name: 'a'},
    geometry: {type: 'LineString', coordinates: [[-10, 20], [30, -15]]}};
  seed('geometry', Buffer.from(JSON.stringify([{type: 'update-geojson', id: 's', upsert: [feature]}])));
} else if (target === 'style') {
  // A subset keeps the first pass short. Every seed must fit in -max_len.
  const styles = files('fixtures/render/tests', /style\.json$/).filter(path => readFileSync(path).length < 4096);
  for (const [i, path] of styles.filter((_, i) => i % 8 === 0).entries()) seed(`fixture-${i}`, readFileSync(path));
  seed('minimal', Buffer.from('{"version":8,"sources":{},"layers":[]}'));
} else {
  // The indexes of CASES in fuzz/resource.rs.
  const kinds: [number, RegExp][] = [[0, /\.(mvt|pbf)$/], [1, /\.geojson$/], [2, /\.geojson$/], [3, /\.(png|jpe?g|webp)$/],
    [4, /(terrain|dem|hillshade).*\.png$/i], [5, /\.(png|jpe?g|webp)$/], [8, /sprites?.*\.png$/], [7, /sprites?.*\.json$/], [9, /glyphs.*\.pbf$/]];
  const assets = files('fixtures/render/assets', /./);
  for (const [kind, pattern] of kinds) {
    const found = assets.filter(path => pattern.test(path) && readFileSync(path).length < 32768).slice(0, 12);
    for (const [i, path] of found.entries()) seed(`${kind}-${i}`, Buffer.concat([Buffer.from([kind]), readFileSync(path)]));
  }
  const text = (kind: number, value: unknown) => seed(`${kind}-text`, Buffer.concat([Buffer.from([kind]), Buffer.from(JSON.stringify(value))]));
  const feature = { type: 'Feature', id: 1, properties: { name: 'x' }, geometry: { type: 'LineString', coordinates: [[-90, 0], [90, 40]] } };
  text(1, { type: 'FeatureCollection', features: [feature] });
  text(2, { type: 'FeatureCollection', features: [{ ...feature, geometry: { type: 'Point', coordinates: [1, 2] } }] });
  text(6, { tiles: ['/{z}/{x}/{y}'], minzoom: 0, maxzoom: 2, bounds: [-90, -45, 90, 45], scheme: 'tms' });
  text(7, { i: { x: 0, y: 0, width: 8, height: 8, pixelRatio: 1, stretchX: [[1, 3]], stretchY: [[1, 3]], content: [1, 1, 7, 7] } });
}
const args = process.argv.slice(2);
if (args.every(arg => arg.startsWith('-'))) args.push(corpus, seeds);
const run = spawnSync(binary, [`-artifact_prefix=${out}/`, '-timeout=10', '-rss_limit_mb=2048', target === 'font' ? '-max_len=262144' : '-max_len=32768', ...args], { stdio: 'inherit' });
if (run.error) throw run.error;
process.exitCode = run.status ?? 1;
