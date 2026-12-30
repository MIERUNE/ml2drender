import { Core, loadCore, type Frame, type View } from '../src/core.ts';
import { Executor } from '../src/executor.ts';
import { features, middle, replace, style, toLngLat, view, type Parcel } from '../src/scene.ts';

const wasm = await loadCore('/ml2drender_wasm.wasm');
const gpu = async () => Executor.create(document.querySelector('canvas')!.cloneNode() as HTMLCanvasElement);

/** Where the parcels and their overlaps are, and where the dragged corner was and goes. */
const PROBES = [[170, 170], [230, 230], [255, 255], [270, 280], [310, 260], [325, 295], [380, 340], [290, 330], [350, 230], [20, 20]] as const;

interface Difference { pixels: number; max: number; hits: boolean }

/** Compare what is on screen with a fresh CPU render of the same scene. */
async function compare(executor: Executor, parcels: Parcel[], camera: View): Promise<Difference> {
  executor.redraw();
  const actual = await executor.pixels();
  const core = new Core(wasm, style(parcels), camera);
  const fresh = core.render();
  let pixels = 0, max = 0;
  for (let i = 0; i < actual.length; i += 4) {
    const d = Math.max(...[0, 1, 2, 3].map(k => Math.abs(actual[i + k]! - fresh.bytes[i + k]!)));
    if (d > 1) pixels++;
    max = Math.max(max, d);
  }
  const hits = PROBES.every(([x, y]) => executor.hits(x, y).join() === fresh.hits.at(x, y).join());
  fresh.hits.free();
  core.free();
  return { pixels, max, hits };
}

const all = (list: Parcel[], ...changed: Parcel[]) => list.map(f => changed.find(c => c.id === f.id) ?? f);
/** One parcel in the background, recognizably changed. */
const other = (list: Parcel[]): Parcel => {
  const f = list[0]!;
  const points = [[10, 10], [60, 10], [60, 60], [10, 60], [10, 10]].map(([x, y]) => toLngLat(x!, y!));
  return { ...f, geometry: { type: 'Polygon', coordinates: [points] } };
};

const tests = {
  async adapter() {
    const { vendor, architecture } = (await gpu()).info;
    return `${vendor} ${architecture}`;
  },

  async drag(count: number, sorted: boolean) {
    const scene = features(count);
    const core = new Core(wasm, style(scene, sorted), view());
    const executor = await gpu();
    const steps: (Difference & { uploaded: number; stale: Difference; top: number[] })[] = [];
    let last = scene.slice(0, -3);
    const show = async (parcels: Parcel[]) => {
      executor.prepare(core.gpuFrame());
      executor.present();
      const { uploaded } = executor;
      const now = await compare(executor, parcels, view());
      // A control: the previous scene must be told apart.
      steps.push({ ...now, uploaded, stale: await compare(executor, last, view()), top: executor.hits(325, 295) });
      last = parcels;
    };
    await show(scene);
    for (const [x, y] of [[340, 310], [355, 235], [270, 310], [330, 300]] as const) {
      const moved = middle(x, y);
      core.edit([replace(moved)]);
      await show(all(scene, moved));
    }
    return steps;
  },

  /** A frame that was prepared but not shown must change neither pixels nor hits. */
  async delayed() {
    const scene = features(2000);
    const core = new Core(wasm, style(scene), view());
    const executor = await gpu();
    executor.prepare(core.gpuFrame());
    executor.present();
    const before = middle(355, 235), after = middle(270, 310);
    core.edit([replace(before)]);
    executor.prepare(core.gpuFrame());
    const held = await compare(executor, scene, view());
    core.edit([replace(after)]);
    executor.prepare(core.gpuFrame());
    executor.present();
    return { held, shown: await compare(executor, all(scene, after), view()) };
  },

  async cancelAndReject() {
    const scene = features(2000);
    const core = new Core(wasm, style(scene), view());
    const executor = await gpu();
    const show = () => { executor.prepare(core.gpuFrame()); executor.present(); return executor.uploaded; };
    show();
    core.edit([replace(middle(355, 235))]);
    show();
    const kept = other(scene);
    core.edit([replace(kept)]);
    show();
    core.edit([replace(middle())]);
    show();
    const cancelled = await compare(executor, all(scene, kept), view());
    let message = '';
    try {
      core.edit([replace(middle(270, 310)), { type: 'paint', id: 'missing', property: 'fill-opacity', value: 1 }]);
    } catch (error) { message = String(error); }
    const uploaded = show();
    return { cancelled, rejected: await compare(executor, all(scene, kept), view()), message, uploaded };
  },

  async panAndFallback() {
    const scene = features(2000);
    const core = new Core(wasm, style(scene), view());
    const executor = await gpu();
    const show = () => { executor.prepare(core.gpuFrame()); executor.present(); return executor.uploaded; };
    show();
    core.setView(view(37));
    const uploaded = show();
    const panned = await compare(executor, scene, view(37));
    const turned = { ...view(37), bearing: 20 };
    core.setView(turned);
    let message = '';
    let cpu: Frame | undefined;
    try { core.gpuFrame(); } catch (error) { message = String(error); cpu = core.render(); }
    const fresh = new Core(wasm, style(scene), turned).render();
    const fallback = cpu!.bytes.every((v, i) => v === fresh.bytes[i]);
    core.setView(view(37));
    show();
    return { uploaded, panned, message, fallback, returned: await compare(executor, scene, view(37)) };
  },

  /** Median milliseconds of each stage of a change, and the mean of the first two, in one tile cover with everything loaded. */
  async stages(count: number, kind: 'move' | 'vertex' | 'pan' | 'recolor' | 'palette' | 'ramp' | 'plain' | 'hover', repeats: number, queries: boolean) {
    const core = new Core(wasm, style(features(count)), view(), queries);
    const executor = await gpu();
    // One color for all parcels, or a second one for the hovered parcel.
    const color = { plain: '#377eb8', hover: ['case', ['boolean', ['feature-state', 'hover'], false], '#e41a1c', '#999'] };
    if (kind === 'plain' || kind === 'hover') {
      core.edit([{ type: 'paint', id: 'parcels', property: 'fill-color', value: color[kind] }]);
    }
    executor.prepare(core.gpuFrame());
    executor.present();
    const first = executor.uploaded;
    const change = {
      move: (i: number) => core.edit([replace(middle(330 + (i % 2) * 5, 300))]),
      // A corner more on every other edit.
      vertex(i: number) {
        const parcel = middle(330 + i % 5, 300);
        if (i % 2) parcel.geometry.coordinates[0]!.splice(1, 0, toLngLat(260, 190));
        core.edit([replace(parcel)]);
      },
      pan: (i: number) => core.setView(view(1 + i % 2)),
      recolor: (i: number) => core.edit([{ type: 'paint', id: 'parcels', property: 'fill-opacity', value: 0.5 + (i % 2) * 0.1 }]),
      palette: (i: number) => core.edit([{ type: 'paint', id: 'parcels', property: 'fill-color',
        value: ['match', ['id'], 1, '#e41a1c', 2, '#377eb8', 3, '#4daf4a', i % 2 ? '#aaa' : '#999'] }]),
      ramp: (i: number) => core.edit([{ type: 'paint', id: 'parcels', property: 'fill-color',
        value: ['interpolate', ['linear'], ['id'], 0, i % 2 ? '#e41a1c' : '#ff7f00', 100_000, '#377eb8'] }]),
      plain: (i: number) => core.edit([{ type: 'paint', id: 'parcels', property: 'fill-opacity', value: 0.5 + (i % 2) * 0.1 }]),
      hover: (i: number) => core.setStates([{ source: 'parcels', id: 1 + i % 3, state: { hover: true } }]),
    }[kind];
    const rows: number[][] = [];
    for (let i = 0; i < repeats + 3; i++) {
      const t = [performance.now()];
      const mark = () => t.push(performance.now());
      change(i);
      mark();
      const frame = core.gpuFrame();
      mark();
      executor.prepare(frame);
      executor.present();
      mark();
      await executor.idle();
      mark();
      if (i >= 3) rows.push(t.slice(1).map((v, k) => v - t[k]!));
    }
    core.free();
    const median = (k: number) => +rows.map(r => r[k]!).sort((a, b) => a - b)[rows.length >> 1]!.toFixed(2);
    // The clock ticks in steps of 0.1 ms, which a mean sees through.
    const mean = +(rows.reduce((sum, r) => sum + r[0]! + r[1]!, 0) / rows.length).toFixed(3);
    return { mean, first, edit: median(0), prepare: median(1), submit: median(2), gpu: median(3), uploaded: executor.uploaded };
  },
};

export type Tests = typeof tests;
declare global { interface Window { tests: Tests } }
window.tests = tests;
