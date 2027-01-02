// Controlled cold/warm benchmark for 1,000 and 10,000 four-vertex EPSG:6677 parcels.
// Compares full-scan vertex snapping against the editor-side VertexGrid on identical inputs.
// Run when no other builds are active:
//   node examples/parcels/tests/bench.ts
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  createMapSession,
  type MapSession,
  type PresentedMap,
  type View,
} from '../../../packages/ml2drender/src/index.ts';
import { CrsTransform, JAPAN_ZONE_IX, zoomForMapScale, type CrsPoint } from '../src/crs.ts';
import { ParcelEditor } from '../src/editor.ts';
import { loadParcelGlyphs } from '../src/glyphs.ts';
import { ParcelStore, type ParcelRecord } from '../src/store.ts';

const wasm = await WebAssembly.compile(
  readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)),
);

function median(values: readonly number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

function round(ms: number, digits = 3): number {
  return Number(ms.toFixed(digits));
}

function buildGridParcels(rows: number, cols: number): { parcels: ParcelRecord[]; corner: CrsPoint } {
  const parcels: ParcelRecord[] = [];
  const halfX = (cols * 10) / 2;
  const halfY = (rows * 10) / 2;
  for (let r = 0; r < rows; r++) {
    for (let c = 0; c < cols; c++) {
      const x0 = -6000 - halfX + c * 10;
      const y0 = -35000 - halfY + r * 10;
      parcels.push({
        id: `p-${r}-${c}`,
        chiban: `${r + 1}-${c + 1}`,
        ring: [
          [x0, y0],
          [x0 + 10, y0],
          [x0 + 10, y0 + 10],
          [x0, y0 + 10],
        ],
      });
    }
  }
  const corner: CrsPoint = [
    -6000 - halfX + Math.floor(cols / 2) * 10,
    -35000 - halfY + Math.floor(rows / 2) * 10,
  ];
  return { parcels, corner };
}

/** Baseline full-scan snap search using `presented.crsToScreen` over all vertices. */
function fullScanSnap(
  parcels: readonly ParcelRecord[],
  grabbed: ReadonlySet<string>,
  presented: PresentedMap,
  point: readonly [number, number],
  snapRadiusPx = 12,
): { parcelId: string; vertexIndex: number; distancePx: number } | undefined {
  let best: { parcelId: string; vertexIndex: number; distancePx: number } | undefined;
  for (const parcel of parcels) {
    for (let i = 0; i < parcel.ring.length; i++) {
      if (grabbed.has(`${parcel.id}:${i}`)) continue;
      const sp = presented.crsToScreen(parcel.ring[i]);
      if (!sp) continue;
      const d = Math.hypot(sp[0] - point[0], sp[1] - point[1]);
      if (d <= snapRadiusPx && (!best || d < best.distancePx)) {
        best = { parcelId: parcel.id, vertexIndex: i, distancePx: d };
      }
    }
  }
  return best;
}

function makeSession(): MapSession {
  return createMapSession({
    wasm,
    loadGlyphs: loadParcelGlyphs,
    queryable: true,
    progressive: false,
  });
}

async function runCase(rows: number, cols: number) {
  const { parcels, corner } = buildGridParcels(rows, cols);
  const transform = await CrsTransform.create(JAPAN_ZONE_IX, wasm);
  const view: View = {
    center: [...transform.crsToLngLat(corner)],
    zoom: zoomForMapScale(JAPAN_ZONE_IX, 500),
    width: 640,
    height: 480,
    pixelRatio: 1,
  };

  try {
    // 1. Initial EPSG:6677 -> GeoJSON conversion (1 cold + 5 warm runs)
    const initRuns = 5;
    const store = new ParcelStore(parcels);
    let t0 = performance.now();
    let editor = new ParcelEditor(store, JAPAN_ZONE_IX, transform);
    const initCold = performance.now() - t0;
    const initWarmSamples: number[] = [];
    for (let i = 0; i < initRuns; i++) {
      t0 = performance.now();
      editor = new ParcelEditor(store, JAPAN_ZONE_IX, transform);
      initWarmSamples.push(performance.now() - t0);
    }

    // 2. First submit + CPU render (1 cold + 5 warm runs on fresh sessions)
    const firstRenderRuns = 5;
    const snap0 = editor.buildSnapshot(view);
    const measureFreshRender = async () => {
      const s = makeSession();
      try {
        const start = performance.now();
        await s.submit(snap0);
        const f = await s.render();
        assert.ok(f);
        assert.equal(s.presentFrame(f, () => {}), true);
        return performance.now() - start;
      } finally {
        s.dispose();
      }
    };
    const firstCold = await measureFreshRender();
    const firstWarmSamples: number[] = [];
    for (let i = 0; i < firstRenderRuns; i++) {
      firstWarmSamples.push(await measureFreshRender());
    }

    // Keep one presented session for drag/snap/redraw measurements.
    const session = makeSession();
    try {
      await session.submit(snap0);
      const f0 = (await session.render())!;
      session.presentFrame(f0, () => {});
      const shown = session.presented.getSnapshot()!;
      const cornerPx = shown.crsToScreen(corner)!;
      const grabPt: readonly [number, number] = [cornerPx[0] + 1, cornerPx[1] - 1];

      // 3. beginDrag: cold includes lazy VertexGrid build; warm reuses the grid (9 runs)
      const beginWarmRuns = 9;
      t0 = performance.now();
      const drag0 = editor.beginDrag(shown, grabPt);
      const beginCold = performance.now() - t0;
      assert.ok(drag0 && drag0.grabbed.length === 4, 'Expected 4 shared parcels at interior grid corner');
      const grabbedSet = new Set(drag0.grabbed.map(g => `${g.parcelId}:${g.vertexIndex}`));
      const beginWarmSamples: number[] = [];
      for (let i = 0; i < beginWarmRuns; i++) {
        editor.cancelDrag();
        t0 = performance.now();
        const d = editor.beginDrag(shown, grabPt);
        beginWarmSamples.push(performance.now() - t0);
        assert.ok(d && d.grabbed.length === 4);
      }

      // Target pointer near an adjacent corner (10 m east = ~75.6 CSS px at 1:500)
      const neighborCorner: CrsPoint = [corner[0] + 10, corner[1]];
      const neighborPx = shown.crsToScreen(neighborCorner)!;
      const snapQueryPt: readonly [number, number] = [neighborPx[0] - 2, neighborPx[1] + 2];

      // 4. Full-scan snap search (1 cold + 15 warm runs)
      const fullScanRuns = 15;
      t0 = performance.now();
      const fullSnapRef = fullScanSnap(store.parcels, grabbedSet, shown, snapQueryPt);
      const fullScanCold = performance.now() - t0;
      assert.ok(fullSnapRef, 'Expected full-scan snap hit');
      const fullScanWarmSamples: number[] = [];
      for (let i = 0; i < fullScanRuns; i++) {
        t0 = performance.now();
        fullScanSnap(store.parcels, grabbedSet, shown, snapQueryPt);
        fullScanWarmSamples.push(performance.now() - t0);
      }

      // 5. Editor-side VertexGrid snap search (1 cold + 51 warm runs)
      const gridSnapRuns = 51;
      t0 = performance.now();
      const gridSnapRef = editor.moveDrag(shown, snapQueryPt);
      const gridSnapCold = performance.now() - t0;
      assert.ok(gridSnapRef.snappedTo, 'Expected grid snap hit');
      assert.equal(
        gridSnapRef.snappedTo.target.parcelId,
        fullSnapRef.parcelId,
        'Editor grid and full scan must agree on snap target',
      );
      const gridSnapWarmSamples: number[] = [];
      for (let i = 0; i < gridSnapRuns; i++) {
        t0 = performance.now();
        editor.moveDrag(shown, [snapQueryPt[0] + (i % 3) * 0.25, snapQueryPt[1]]);
        gridSnapWarmSamples.push(performance.now() - t0);
      }

      // 6. Drag FeatureSet update + submit + CPU redraw (1 cold + 9 warm runs)
      const redrawRuns = 9;
      editor.moveDrag(shown, [cornerPx[0] + 10, cornerPx[1] - 8]);
      t0 = performance.now();
      await session.submit(editor.buildSnapshot(view));
      const fd0 = (await session.render())!;
      session.presentFrame(fd0, () => {});
      const redrawCold = performance.now() - t0;

      const redrawWarmSamples: number[] = [];
      for (let i = 0; i < redrawRuns; i++) {
        const cur = session.presented.getSnapshot()!;
        editor.moveDrag(cur, [cornerPx[0] + 12 + i, cornerPx[1] - 6 - (i % 4)]);
        t0 = performance.now();
        await session.submit(editor.buildSnapshot(view));
        const fd = (await session.render())!;
        session.presentFrame(fd, () => {});
        redrawWarmSamples.push(performance.now() - t0);
      }

      return {
        parcels: parcels.length,
        vertices: parcels.length * 4,
        initConvertMs: { cold: round(initCold, 2), warmMedian: round(median(initWarmSamples), 2), runs: initRuns },
        firstRenderMs: { cold: round(firstCold, 2), warmMedian: round(median(firstWarmSamples), 2), runs: firstRenderRuns },
        beginDragMs: { coldWithGridBuild: round(beginCold, 3), warmMedian: round(median(beginWarmSamples), 3), runs: beginWarmRuns },
        moveDragFullScanMs: { cold: round(fullScanCold, 3), warmMedian: round(median(fullScanWarmSamples), 3), runs: fullScanRuns },
        moveDragEditorGridMs: { cold: round(gridSnapCold, 3), warmMedian: round(median(gridSnapWarmSamples), 3), runs: gridSnapRuns },
        dragRedrawMs: { cold: round(redrawCold, 2), warmMedian: round(median(redrawWarmSamples), 2), runs: redrawRuns },
      };
    } finally {
      session.dispose();
    }
  } finally {
    transform.dispose();
  }
}

const results = [
  await runCase(25, 40),
  await runCase(100, 100),
];
console.log(JSON.stringify(results, null, 2));
