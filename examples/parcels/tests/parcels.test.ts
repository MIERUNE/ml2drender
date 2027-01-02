// Verification of ADR 0010 ("Before adoption") + screen-to-CPU print parity
// in Japanese Plane Rectangular CS IX (EPSG:6677), using only public entry points.
//
// Run: node examples/parcels/tests/parcels.test.ts
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import {
  createMapSession,
  type MapSession,
  type MapSnapshot,
  type RenderedFeature,
  type StyleSpecification,
  type View,
} from '../../../packages/ml2drender/src/index.ts';
import { CrsTransform, JAPAN_ZONE_IX, zoomForMapScale, type CrsPoint } from '../src/crs.ts';
import { ParcelEditor } from '../src/editor.ts';
import { loadParcelGlyphs } from '../src/glyphs.ts';
import { comparePrintToScreen, exportPrintCpu, measureLabelInkCentroid } from '../src/print.ts';
import { createTokyoSampleParcels, parcelLabelPoint, ParcelStore, type ParcelRecord } from '../src/store.ts';

const wasm = await WebAssembly.compile(
  readFileSync(new URL('../../../packages/ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)),
);

// 1. Static check: every file under examples/parcels imports only the public entry point.
function assertPublicEntryPointsOnly(): void {
  const dirs = [
    new URL('../src/', import.meta.url),
    new URL('../tests/', import.meta.url),
  ];
  const importRe = /from\s+['"]([^'"]+)['"]/g;
  for (const dir of dirs) {
    for (const file of readdirSync(dir)) {
      if (!file.endsWith('.ts')) continue;
      const text = readFileSync(new URL(file, dir), 'utf8');
      for (const match of text.matchAll(importRe)) {
        const spec = match[1];
        if (!spec.includes('packages/ml2drender')) continue;
        assert.equal(
          spec,
          '../../../packages/ml2drender/src/index.ts',
          `Non-public import ${spec} found in ${file}`,
        );
      }
    }
  }
}

function makeSession(): MapSession {
  return createMapSession({
    wasm,
    loadGlyphs: loadParcelGlyphs,
    queryable: true,
    progressive: false,
  });
}

function summarizeHits(features: readonly RenderedFeature[]) {
  return features.map(f => ({
    source: f.source,
    layer: f.layer.id,
    type: f.layer.type,
    id: f.id,
  }));
}

async function applyAndPresent(session: MapSession, snapshot: MapSnapshot) {
  const outcome = await session.submit(snapshot);
  assert.ok(
    outcome.status === 'applied' || outcome.status === 'unchanged',
    `Expected applied/unchanged, got ${JSON.stringify(outcome)}`,
  );
  const frame = await session.render();
  assert.ok(frame, 'Expected rendered frame');
  assert.equal(session.presentFrame(frame, () => {}), true, 'Expected frame to present');
  const presented = session.presented.getSnapshot();
  assert.ok(presented, 'Expected presented map');
  return { frame, presented, outcome };
}

/**
 * ADR 0010 check: settled pixels and ordered hits match a fresh session after every step.
 */
async function assertMatchesFreshSession(
  label: string,
  session: MapSession,
  snapshot: MapSnapshot,
  probePoints: readonly (readonly [number, number])[],
): Promise<void> {
  const frame = await session.render();
  assert.ok(frame, `[${label}] expected frame`);
  const shown = session.presented.getSnapshot();
  assert.ok(shown, `[${label}] expected presented frame`);

  const fresh = makeSession();
  try {
    const freshBatches = snapshot.batches
      ? Object.fromEntries(
        Object.entries(snapshot.batches).map(([id, { baseRevision: _base, ...batch }]) => [id, batch]),
      )
      : undefined;
    const freshOut = await fresh.submit({ ...snapshot, ...(freshBatches ? { batches: freshBatches } : {}) });
    assert.equal(freshOut.status, 'applied', `[${label}] fresh submit`);
    const freshFrame = await fresh.render();
    assert.ok(freshFrame, `[${label}] fresh frame`);
    assert.equal(fresh.presentFrame(freshFrame, () => {}), true);
    const freshShown = fresh.presented.getSnapshot()!;

    assert.equal(frame.width, freshFrame.width, `[${label}] width`);
    assert.equal(frame.height, freshFrame.height, `[${label}] height`);
    assert.deepEqual(frame.image.data, freshFrame.image.data, `[${label}] RGBA pixels must match fresh session`);

    for (const pt of probePoints) {
      const actual = summarizeHits(shown.queryRenderedFeatures(pt).features);
      const expected = summarizeHits(freshShown.queryRenderedFeatures(pt).features);
      assert.deepEqual(actual, expected, `[${label}] ordered hits at ${JSON.stringify(pt)}`);
    }
  } finally {
    fresh.dispose();
  }
}

/**
 * ADR 0010 check: coordinates of untouched vertices are bit-identical (IEEE 754) to the source.
 */
function assertUntouchedBitIdentical(
  label: string,
  initial: readonly ParcelRecord[],
  current: readonly ParcelRecord[],
  touched: ReadonlySet<string>,
): void {
  assert.equal(current.length, initial.length, `[${label}] parcel count`);
  for (let p = 0; p < initial.length; p++) {
    assert.equal(current[p].id, initial[p].id);
    assert.equal(current[p].ring.length, initial[p].ring.length);
    for (let v = 0; v < initial[p].ring.length; v++) {
      const key = `${initial[p].id}:${v}`;
      if (touched.has(key)) continue;
      const a = initial[p].ring[v];
      const b = current[p].ring[v];
      assert.ok(
        Object.is(a[0], b[0]) && Object.is(a[1], b[1]),
        `[${label}] untouched vertex ${key} drifted: expected ${JSON.stringify(a)}, got ${JSON.stringify(b)}`,
      );
    }
  }
}

assertPublicEntryPointsOnly();

const transform = await CrsTransform.create(JAPAN_ZONE_IX, wasm);
const session = makeSession();

try {
  const initialParcels = createTokyoSampleParcels();
  const store = new ParcelStore(initialParcels);
  const editor = new ParcelEditor(store, JAPAN_ZONE_IX, transform);

  // 1:500 cadastral map viewport (320 x 240 CSS px ~= 84.7 mm x 63.5 mm at 96 dpi).
  const scale500Zoom = zoomForMapScale(JAPAN_ZONE_IX, 500);
  const initialCenterCrs: CrsPoint = [-5980, -34991];
  const baseView: View = {
    center: [...transform.crsToLngLat(initialCenterCrs)],
    zoom: scale500Zoom,
    width: 320,
    height: 240,
    pixelRatio: 1,
  };

  const makeProbes = (presented: ReturnType<MapSession['presented']['getSnapshot']>, parcels: readonly ParcelRecord[]) => {
    assert.ok(presented);
    const pts: (readonly [number, number])[] = [
      [12, 12], // empty paper corner
    ];
    for (const parcel of parcels) {
      const c = editor.crsToScreen(presented, parcelLabelPoint(parcel.ring));
      if (c) pts.push(c);
      const corner = editor.crsToScreen(presented, parcel.ring[0]);
      if (corner) pts.push(corner);
    }
    return pts;
  };

  // --- Step 0: Initial settled state ---
  const snap0 = editor.buildSnapshot(baseView);
  const step0 = await applyAndPresent(session, snap0);
  await assertMatchesFreshSession('step0-initial', session, snap0, makeProbes(step0.presented, store.parcels));

  // Verify parcel fills and lot-number labels are all pickable on the presented frame.
  for (const parcel of store.parcels) {
    const lp = editor.crsToScreen(step0.presented, parcelLabelPoint(parcel.ring))!;
    const hits = step0.presented.queryRenderedFeatures(lp).features;
    assert.ok(
      hits.some(f => f.layer.id === 'parcels-fill' && f.id === parcel.id),
      `Expected fill hit for ${parcel.id}`,
    );
    assert.ok(
      hits.some(f => f.layer.id === 'parcels-labels' && f.id === parcel.id),
      `Expected label hit for ${parcel.id}`,
    );
  }

  // --- Step 1: Begin drag on corner shared by parcel-101 and parcel-102 ---
  const sharedCorner: CrsPoint = [-5980.0, -34990.0];
  const sharedScreen = editor.crsToScreen(step0.presented, sharedCorner)!;
  const drag1 = editor.beginDrag(step0.presented, [sharedScreen[0] + 2, sharedScreen[1] - 1]);
  assert.ok(drag1, 'Expected to grab shared corner');
  assert.deepEqual(
    drag1.grabbed,
    [
      { parcelId: 'parcel-101', vertexIndex: 1 },
      { parcelId: 'parcel-102', vertexIndex: 0 },
    ],
    'Shared corner must grab both parcels',
  );

  // --- Step 2: Free drag move (preview) ---
  const moved1 = editor.moveDrag(step0.presented, [sharedScreen[0] + 18, sharedScreen[1] - 14]);
  assert.equal(moved1.snappedTo, undefined);
  const snapDrag = editor.buildSnapshot(baseView);
  const step2 = await applyAndPresent(session, snapDrag);
  await assertMatchesFreshSession('step2-drag-preview', session, snapDrag, makeProbes(step2.presented, editor.effectiveParcels()));

  // --- Step 3: Pan the camera during the active drag ---
  const pannedView: View = {
    ...baseView,
    center: [...transform.crsToLngLat([-5976, -34992])],
  };
  const panOutcome = await session.submitView(pannedView);
  assert.equal(panOutcome.status, 'applied');
  const panFrame = (await session.render())!;
  assert.equal(session.presentFrame(panFrame, () => {}), true);
  const pannedPresented = session.presented.getSnapshot()!;
  await assertMatchesFreshSession(
    'step3-pan-during-drag',
    session,
    editor.buildSnapshot(pannedView),
    makeProbes(pannedPresented, editor.effectiveParcels()),
  );

  // --- Step 4: Snap to parcel-103's south-west corner while panned ---
  const snapTargetXy: CrsPoint = [-5976.5, -34986.25];
  const snapTargetScreen = editor.crsToScreen(pannedPresented, snapTargetXy)!;
  const snapped1 = editor.moveDrag(pannedPresented, [snapTargetScreen[0] - 3, snapTargetScreen[1] + 2]);
  assert.ok(snapped1.snappedTo, 'Expected snap to parcel-103 corner');
  assert.equal(snapped1.snappedTo.target.parcelId, 'parcel-103');
  assert.ok(
    Object.is(snapped1.currentXy[0], snapTargetXy[0]) && Object.is(snapped1.currentXy[1], snapTargetXy[1]),
    'Snapped coordinate must copy the target vertex bits verbatim without screen round-trip',
  );
  const snapSnapped = editor.buildSnapshot(pannedView);
  const step4 = await applyAndPresent(session, snapSnapped);
  await assertMatchesFreshSession('step4-snapped-preview', session, snapSnapped, makeProbes(step4.presented, editor.effectiveParcels()));

  // --- Step 5: Cancel drag ---
  editor.cancelDrag();
  assert.equal(store.revision, 1, 'Cancellation must not advance revision');
  assert.equal(store.canUndo(), false, 'Cancellation must not push history');
  assertUntouchedBitIdentical('step5-cancel', initialParcels, store.parcels, new Set());
  const snapCancelled = editor.buildSnapshot(baseView);
  const step5 = await applyAndPresent(session, snapCancelled);
  await assertMatchesFreshSession('step5-cancelled', session, snapCancelled, makeProbes(step5.presented, store.parcels));
  // Cancelled render must be pixel-identical to Step 0.
  assert.deepEqual(step5.frame.image.data, step0.frame.image.data, 'Cancelled image must match initial image');

  // --- Step 6: Drag again, snap, and commit ---
  const drag2 = editor.beginDrag(step5.presented, sharedScreen);
  assert.ok(drag2);
  const targetScreen2 = editor.crsToScreen(step5.presented, snapTargetXy)!;
  editor.moveDrag(step5.presented, [targetScreen2[0] + 2, targetScreen2[1] - 2]);
  const commit = editor.commitDrag();
  assert.deepEqual(commit, { status: 'committed', revision: 2 });
  assert.equal(store.canUndo(), true);

  const touched = new Set(['parcel-101:1', 'parcel-102:0']);
  assertUntouchedBitIdentical('step6-commit', initialParcels, store.parcels, touched);
  assert.ok(
    Object.is(store.getParcel('parcel-101')!.ring[1][0], snapTargetXy[0])
      && Object.is(store.getParcel('parcel-101')!.ring[1][1], snapTargetXy[1]),
    'Committed shared vertex in parcel-101 must match snap target bits',
  );
  assert.ok(
    Object.is(store.getParcel('parcel-102')!.ring[0][0], snapTargetXy[0])
      && Object.is(store.getParcel('parcel-102')!.ring[0][1], snapTargetXy[1]),
    'Committed shared vertex in parcel-102 must match snap target bits',
  );

  const snapCommitted = editor.buildSnapshot(baseView);
  const step6 = await applyAndPresent(session, snapCommitted);
  await assertMatchesFreshSession('step6-committed', session, snapCommitted, makeProbes(step6.presented, store.parcels));

  // --- Step 7: Rejected edit (invalid style / overlay) leaves presented map & store intact ---
  const invalidStyle: StyleSpecification = {
    ...snapCommitted.style,
    layers: snapCommitted.style.layers.map(layer =>
      layer.id === 'parcels-fill' && layer.type === 'fill'
        ? { ...layer, paint: { ...layer.paint, 'fill-opacity': -0.5 } }
        : layer,
    ),
  };
  const rejected = await session.submit({ ...snapCommitted, style: invalidStyle });
  assert.equal(rejected.status, 'rejected', 'Invalid style edit must be rejected');
  if (rejected.status !== 'rejected') throw new Error('unreachable');
  assert.ok(rejected.diagnostics.length > 0);
  // Session still renders and picks the last valid committed revision.
  await assertMatchesFreshSession('step7-after-rejected', session, snapCommitted, makeProbes(step6.presented, store.parcels));

  // --- Step 8: Stale revision edit is rejected by the store without mutating state ---
  const staleResult = store.commitVertexMoves(1, [
    { parcelId: 'parcel-101', vertexIndex: 1, to: [-5990, -34995] },
  ]);
  assert.deepEqual(staleResult, { status: 'stale', expectedRevision: 1, currentRevision: 2 });
  assertUntouchedBitIdentical('step8-stale', initialParcels, store.parcels, touched);
  assert.deepEqual(store.getParcel('parcel-101')!.ring[1], snapTargetXy);

  // --- Step 9: Undo ---
  const undone = store.undo();
  assert.ok(undone && undone.revision === 3);
  assert.equal(store.canUndo(), false);
  assert.equal(store.canRedo(), true);
  assertUntouchedBitIdentical('step9-undo', initialParcels, store.parcels, new Set());
  const snapUndone = editor.buildSnapshot(baseView);
  const step9 = await applyAndPresent(session, snapUndone);
  await assertMatchesFreshSession('step9-undone', session, snapUndone, makeProbes(step9.presented, store.parcels));
  assert.deepEqual(step9.frame.image.data, step0.frame.image.data, 'Undone image must match initial image');

  // --- Step 10: Redo ---
  const redone = store.redo();
  assert.ok(redone && redone.revision === 4);
  assertUntouchedBitIdentical('step10-redo', initialParcels, store.parcels, touched);
  const snapRedone = editor.buildSnapshot(baseView);
  const step10 = await applyAndPresent(session, snapRedone);
  await assertMatchesFreshSession('step10-redone', session, snapRedone, makeProbes(step10.presented, store.parcels));
  assert.deepEqual(step10.frame.image.data, step6.frame.image.data, 'Redone image must match committed image');

  // --- Step 11: Independent CPU print export (96 / 300 / 600 dpi) parity ---
  // Both MapSession and MapRenderer draw the exact same EPSG:6677 f64 parcel batch directly.
  const committedStyle = editor.buildCommittedStyle();
  const committedBatches = { parcels: editor.buildCommittedBatch() };
  const print96 = await exportPrintCpu(committedStyle, JAPAN_ZONE_IX, baseView, 96, {
    wasm,
    loadGlyphs: loadParcelGlyphs,
    batches: committedBatches,
  });
  // Independent 96 dpi MapRenderer must be byte-identical to the MapSession frame.
  assert.deepEqual(
    print96.image.data,
    step10.frame.image.data,
    'Independent 96 dpi CPU render must match presented MapSession pixel-for-pixel',
  );

  const print300 = await exportPrintCpu(committedStyle, JAPAN_ZONE_IX, baseView, 300, {
    wasm,
    loadGlyphs: loadParcelGlyphs,
    batches: committedBatches,
  });
  const print600 = await exportPrintCpu(committedStyle, JAPAN_ZONE_IX, baseView, 600, {
    wasm,
    loadGlyphs: loadParcelGlyphs,
    batches: committedBatches,
  });

  assert.deepEqual([print300.width, print300.height], [1000, 750], '300 dpi physical dimensions');
  assert.deepEqual([print600.width, print600.height], [2000, 1500], '600 dpi physical dimensions');

  const parity300 = comparePrintToScreen(print96.image, print300.image);
  const parity600 = comparePrintToScreen(print96.image, print600.image);
  assert.ok(parity300.withinToleranceRatio > 0.96, `300 dpi parity too low: ${JSON.stringify(parity300)}`);
  assert.ok(parity600.withinToleranceRatio > 0.96, `600 dpi parity too low: ${JSON.stringify(parity600)}`);
  assert.ok(parity300.meanAbsDiff < 3.0, `300 dpi mean diff too high: ${parity300.meanAbsDiff}`);
  assert.ok(parity600.meanAbsDiff < 3.0, `600 dpi mean diff too high: ${parity600.meanAbsDiff}`);

  // Verify every parcel lot-number label stays present and unmoved in CSS coordinates at 300 & 600 dpi.
  // At 96 dpi (pixelRatio 1), whole-pixel snapping quantizes glyph rows by up to ~1 CSS px;
  // 300 dpi and 600 dpi converge well below 0.3 CSS px of each other.
  const labelDriftReport: Record<string, { vs96At300: number; vs96At600: number; dpi300Vs600: number }> = {};
  for (const parcel of store.parcels) {
    const center = editor.crsToScreen(step10.presented, parcelLabelPoint(parcel.ring))!;
    // Tight box around the text label well inside the parcel interior (away from the dark outline).
    const box: readonly [number, number, number, number] = [
      center[0] - 26,
      center[1] - 12,
      center[0] + 26,
      center[1] + 12,
    ];
    const c96 = measureLabelInkCentroid(print96.image, baseView.width, baseView.height, box);
    const c300 = measureLabelInkCentroid(print300.image, baseView.width, baseView.height, box);
    const c600 = measureLabelInkCentroid(print600.image, baseView.width, baseView.height, box);
    assert.ok(c96.count > 20, `Expected label ink at 96 dpi for ${parcel.chiban}`);
    assert.ok(c300.count > c96.count * 5, `Expected higher-resolution label ink at 300 dpi for ${parcel.chiban}`);
    assert.ok(c600.count > c300.count * 2.5, `Expected higher-resolution label ink at 600 dpi for ${parcel.chiban}`);
    const vs96At300 = Math.hypot(c300.cssX - c96.cssX, c300.cssY - c96.cssY);
    const vs96At600 = Math.hypot(c600.cssX - c96.cssX, c600.cssY - c96.cssY);
    const dpi300Vs600 = Math.hypot(c600.cssX - c300.cssX, c600.cssY - c300.cssY);
    labelDriftReport[parcel.chiban] = {
      vs96At300: Number(vs96At300.toFixed(3)),
      vs96At600: Number(vs96At600.toFixed(3)),
      dpi300Vs600: Number(dpi300Vs600.toFixed(3)),
    };
    assert.ok(vs96At300 < 1.1, `300 dpi label ${parcel.chiban} drifted ${vs96At300} CSS px vs 96 dpi`);
    assert.ok(vs96At600 < 1.1, `600 dpi label ${parcel.chiban} drifted ${vs96At600} CSS px vs 96 dpi`);
    assert.ok(dpi300Vs600 < 0.3, `600 dpi label ${parcel.chiban} drifted ${dpi300Vs600} CSS px vs 300 dpi`);
  }

  // Also verify that a 300 dpi queryable MapSession preserves exact rendered feature hits and label count.
  const printSession = makeSession();
  try {
    const hiView: View = { ...baseView, pixelRatio: 300 / 96 };
    const hiRes = await applyAndPresent(printSession, {
      style: committedStyle,
      crs: JAPAN_ZONE_IX,
      batches: committedBatches,
      view: hiView,
    });
    assert.deepEqual(
      hiRes.frame.image.data,
      print300.image.data,
      '300 dpi MapSession and independent MapRenderer must be byte-identical',
    );
    const hits96 = summarizeHits(step10.presented.queryRenderedFeatures().features);
    const hits300 = summarizeHits(hiRes.presented.queryRenderedFeatures().features);
    assert.deepEqual(hits300, hits96, '300 dpi viewport feature/label set must match 96 dpi');
  } finally {
    printSession.dispose();
  }

  console.log('PASS: ADR 0010 parcel editing workflow + CPU print parity (EPSG:6677)');
  console.log(JSON.stringify({
    scale: '1:500',
    logicalCssPx: [baseView.width, baseView.height],
    exports: [
      { dpi: 96, size: [print96.width, print96.height], renderMs: Number(print96.renderMs.toFixed(2)) },
      {
        dpi: 300,
        size: [print300.width, print300.height],
        renderMs: Number(print300.renderMs.toFixed(2)),
        withinToleranceRatio: Number(parity300.withinToleranceRatio.toFixed(4)),
        meanAbsDiff: Number(parity300.meanAbsDiff.toFixed(3)),
      },
      {
        dpi: 600,
        size: [print600.width, print600.height],
        renderMs: Number(print600.renderMs.toFixed(2)),
        withinToleranceRatio: Number(parity600.withinToleranceRatio.toFixed(4)),
        meanAbsDiff: Number(parity600.meanAbsDiff.toFixed(3)),
      },
    ],
    labelCentroidDriftCssPx: labelDriftReport,
  }, null, 2));
} finally {
  session.dispose();
  transform.dispose();
}
