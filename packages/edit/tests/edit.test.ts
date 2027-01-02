import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { describe, it } from 'node:test';
import epsg6677 from '../../../crates/epsg/data/6677.json' with { type: 'json' };
import {
  createMapSession,
  MapRenderer,
  type Crs,
  type PresentedMap,
  type StyleSpecification,
  type View,
} from '@ml2d/render';
import {
  ChunkedSpatialIndex,
  computeDragGuides,
  computeDrawGuides,
  constrainOrthogonal,
  GeometryDrawController,
  insertVertexOnEdge,
  removeVertex,
  renderDrawGuidesToCanvas2d,
  renderGuidesToCanvas2d,
  resolveSnap,
  VertexDragController,
  type Canvas2dLike,
  type CrsPoint,
  type EditableFeature,
  type ScreenPoint,
} from '../src/index.ts';

const wasm = await WebAssembly.compile(
  readFileSync(new URL('../../ml2drender/wasm/ml2drender_wasm.wasm', import.meta.url)),
);

const JAPAN_ZONE_IX: Crs = {
  name: 'EPSG:6677',
  projjson: epsg6677,
  tileMatrixSet: { origin: [-100_000, 100_000], extentAtZoom0: 262_144 },
};

const EMPTY_STYLE: StyleSpecification = { version: 8, sources: {}, layers: [] };

async function withPresented(
  centerCrs: CrsPoint,
  zoom: number,
  bearing: number,
  pixelRatio: number,
  fn: (presented: PresentedMap, moveTo: (c: CrsPoint, b?: number) => Promise<PresentedMap>) => Promise<void>,
): Promise<void> {
  const helper = await MapRenderer.init(EMPTY_STYLE, { wasm, cache: { ttlMs: 0 } });
  const proj = helper.projected(JAPAN_ZONE_IX);
  const session = createMapSession({ wasm, progressive: false });
  const present = async (c: CrsPoint, b: number) => {
    const view: View = {
      center: proj.unproject([c[0], c[1]])!,
      zoom,
      bearing: b,
      width: 640,
      height: 480,
      pixelRatio,
    };
    const out = await session.submit({ style: EMPTY_STYLE, crs: JAPAN_ZONE_IX, view });
    assert.equal(out.status, 'applied');
    const frame = (await session.render())!;
    assert.equal(session.presentFrame(frame, () => {}), true);
    return session.presented.getSnapshot()!;
  };
  try {
    const first = await present(centerCrs, bearing);
    await fn(first, (c, b = bearing) => present(c, b));
  } finally {
    session.dispose();
    helper.dispose();
  }
}

describe('@ml2d/edit public-API boundary', () => {
  it('imports only public @ml2d/render entry points', () => {
    const srcDir = new URL('../src/', import.meta.url);
    const importRe = /from\s+['"]([^'"]+)['"]/g;
    for (const file of readdirSync(srcDir)) {
      if (!file.endsWith('.ts')) continue;
      const text = readFileSync(new URL(file, srcDir), 'utf8');
      for (const m of text.matchAll(importRe)) {
        const spec = m[1];
        if (spec.startsWith('.')) continue;
        assert.equal(spec, '@ml2d/render', `Disallowed external import ${spec} in ${file}`);
      }
    }
  });
});

describe('ChunkedSpatialIndex', () => {
  it('matches a brute-force scan for vertices and edges under rotation, fractional density, dense polylines, and edits', async () => {
    const coastline: [number, number][] = [];
    for (let i = 0; i < 400; i++) {
      coastline.push([-6040 + i * 0.25, -35000 + Math.sin(i * 0.15) * 6]);
    }
    const features: EditableFeature[] = [
      {
        id: 'parcel-101',
        closed: true,
        coords: [[-6005, -34990], [-5980, -34990], [-5980, -35010], [-6005, -35010]],
      },
      {
        id: 'parcel-102',
        closed: true,
        coords: [[-5980, -34990], [-5955, -34990], [-5955, -35010], [-5980, -35010]],
      },
      { id: 'coastline', closed: false, coords: coastline },
      { id: 'survey-marker', closed: false, coords: [[-5990.125, -34995.375]] },
      { id: 'long-road', closed: false, coords: [[-6600, -35005], [-5400, -34995]] },
    ];
    const index = new ChunkedSpatialIndex(features, { cellSize: 25 });
    assert.ok(index.overflowCount >= 1, 'Long road should land in overflow without cell explosion');

    await withPresented([-5990, -35000], 12.2, 37, 1.25, async presented => {
      // Single-point survey marker is discoverable and exact.
      const markerPx = presented.crsToScreen([-5990.125, -34995.375])!;
      const markerHit = index.nearestVertices(presented, [markerPx[0] + 2, markerPx[1] - 1], { radiusPx: 8 });
      assert.equal(markerHit[0]?.featureId, 'survey-marker');
      assert.ok(Object.is(markerHit[0]?.xy[0], -5990.125) && Object.is(markerHit[0]?.xy[1], -34995.375));

      // Long road edge snap works despite overflow placement.
      const roadMidPx = presented.crsToScreen([-5990, -34999.916666666664])!;
      const roadEdge = index.nearestEdges(presented, roadMidPx, { radiusPx: 10 });
      assert.ok(roadEdge.some(e => e.featureId === 'long-road'), 'Expected overflow road edge hit');

      // Dense coastline incremental vertex update moves only touched chunks.
      const moved: CrsPoint = [-5995.5, -34988.25];
      index.updateVertex('coastline', 180, moved);
      const movedPx = presented.crsToScreen(moved)!;
      const movedHits = index.nearestVertices(presented, [movedPx[0] + 1, movedPx[1] + 1], { radiusPx: 8 });
      assert.equal(movedHits[0]?.featureId, 'coastline');
      assert.equal(movedHits[0]?.vertexIndex, 180);
      assert.ok(Object.is(movedHits[0]?.xy[0], moved[0]) && Object.is(movedHits[0]?.xy[1], moved[1]));

      // Feature removal clears candidates cleanly.
      assert.equal(index.removeFeature('survey-marker'), true);
      const afterRemove = index.nearestVertices(presented, markerPx, { radiusPx: 4 });
      assert.equal(afterRemove.some(v => v.featureId === 'survey-marker'), false);
    });
  });
});

describe('resolveSnap and VertexDragController', () => {
  it('supports shared-vertex drag, mid-drag pan, vertex/edge/midpoint snapping, orthogonal lock, cancel, commit, and aligned guides', async () => {
    const shared: CrsPoint = [-5980.0, -34990.0];
    const snapCorner: CrsPoint = [-5976.5, -34986.25];
    const features: EditableFeature[] = [
      {
        id: 'parcel-101',
        closed: true,
        coords: [[-6005.125, -34990.375], shared, [-5980.0, -35010.0], [-6005.3125, -35010.625]],
      },
      {
        id: 'parcel-102',
        closed: true,
        coords: [shared, [-5955.875, -34990.1875], [-5955.625, -35010.4375], [-5980.0, -35010.0]],
      },
      {
        id: 'parcel-103',
        closed: true,
        coords: [snapCorner, [-5955.25, -34986.25], [-5955.25, -34972.75], [-5976.5, -34972.75]],
      },
    ];

    const index = new ChunkedSpatialIndex(features, { cellSize: 25 });
    const controller = new VertexDragController(index);

    await withPresented([-5980, -34992], 12.0, 15, 1.5, async (presented, panTo) => {
      // 1. Grab shared corner -> both parcel-101:1 and parcel-102:0 are grabbed together.
      const sharedPx = presented.crsToScreen(shared)!;
      const drag = controller.begin(presented, [sharedPx[0] + 2, sharedPx[1] - 1], { baseRevision: 7 });
      assert.ok(drag);
      assert.deepEqual(drag.grabbed, [
        { featureId: 'parcel-101', vertexIndex: 1 },
        { featureId: 'parcel-102', vertexIndex: 0 },
      ]);

      // 2. Pan mid-drag and verify guides + snapping stay aligned to the newly presented frame.
      const panned = await panTo([-5972, -34988], 15);
      const targetPx = panned.crsToScreen(snapCorner)!;
      const moved = controller.move(panned, [targetPx[0] - 2, targetPx[1] + 2], {
        vertexRadiusPx: 10,
        edgeRadiusPx: 8,
      });
      assert.equal(moved.state.snap?.kind, 'vertex');
      assert.ok(
        Object.is(moved.state.currentXy[0], snapCorner[0]) && Object.is(moved.state.currentXy[1], snapCorner[1]),
        'Snapped coordinate must copy bit-exact target CRS values',
      );
      assert.equal(moved.moves.length, 2);

      // Guides computed against `panned` must place handle exactly on `targetPx` and produce 4 rubber-band segments (2 per parcel).
      const guides = computeDragGuides(index, panned, moved.state);
      assert.ok(guides.handle && guides.snapPoint);
      assert.ok(Math.hypot(guides.handle[0] - targetPx[0], guides.handle[1] - targetPx[1]) < 1e-9);
      assert.equal(guides.rubberBands.length, 4);

      // Render guides onto a mock 2D canvas context.
      let strokes = 0, fills = 0;
      const mockCtx: Canvas2dLike = {
        save() {}, restore() {}, beginPath() {}, moveTo() {}, lineTo() {}, arc() {}, setLineDash() {},
        stroke() { strokes++; },
        fill() { fills++; },
        strokeStyle: '', fillStyle: '', lineWidth: 1,
      };
      renderGuidesToCanvas2d(mockCtx, guides);
      assert.equal(strokes, 3, 'rubber bands + snap ring + handle border');
      assert.equal(fills, 1, 'handle fill');

      // 3. Cancel restores original CRS bits.
      const restoreMoves = controller.cancel();
      assert.equal(controller.active, undefined);
      assert.equal(restoreMoves.length, 2);
      assert.ok(Object.is(restoreMoves[0].to[0], shared[0]) && Object.is(restoreMoves[0].to[1], shared[1]));

      // 4. Midpoint snap along parcel-103's south edge (-5976.5 -> -5955.25 at y = -34986.25).
      const expectedMid: CrsPoint = [(-5976.5 + -5955.25) / 2, -34986.25];
      const midPx = panned.crsToScreen(expectedMid)!;
      const midSnap = resolveSnap(index, panned, [midPx[0] + 1, midPx[1] - 2], {
        vertexRadiusPx: 8,
        edgeRadiusPx: 10,
        midpointRadiusPx: 8,
      });
      assert.equal(midSnap?.snap?.kind, 'midpoint');
      assert.ok(Object.is(midSnap?.xy[0], expectedMid[0]) && Object.is(midSnap?.xy[1], expectedMid[1]));

      // 5. Orthogonal constraint snaps free pointer to dominant CRS axis.
      assert.deepEqual(constrainOrthogonal([110, 203], [100, 200]), [110, 200]);
      assert.deepEqual(constrainOrthogonal([102, 215], [100, 200]), [100, 215]);

      // 6. Drag again and commit -> single DragCommit payload with baseRevision.
      const drag2 = controller.begin(panned, panned.crsToScreen(shared)!, { baseRevision: 9 });
      assert.ok(drag2);
      controller.move(panned, targetPx);
      const commit = controller.commit();
      assert.equal(commit.baseRevision, 9);
      assert.equal(commit.moves.length, 2);
      assert.ok(Object.is(commit.moves[0].to[0], snapCorner[0]));
    });
  });

  it('returns null gracefully when frame has no explicit CRS', () => {
    const index = new ChunkedSpatialIndex([{ id: 'p', closed: false, coords: [[0, 0], [10, 0]] }]);
    const noCrsFrame = { crsToScreen: () => null, screenToCrs: () => null };
    const pt: ScreenPoint = [10, 10];
    assert.deepEqual(index.nearestVertices(noCrsFrame, pt, { radiusPx: 10 }), []);
    assert.deepEqual(index.nearestEdges(noCrsFrame, pt, { radiusPx: 10 }), []);
    assert.equal(resolveSnap(index, noCrsFrame, pt), null);
  });
});

describe('insertVertexOnEdge and removeVertex', () => {
  it('splits a shared boundary edge across adjacent parcels at exact midpoint and preserves untouched bits', async () => {
    const northShared: CrsPoint = [-5980.0, -34990.0];
    const southShared: CrsPoint = [-5980.0, -35010.0];
    const features: EditableFeature[] = [
      {
        id: 'parcel-101',
        closed: true,
        // Shared edge is vertex 1 -> 2 (north -> south)
        coords: [[-6005.125, -34990.375], northShared, southShared, [-6005.3125, -35010.625]],
      },
      {
        id: 'parcel-102',
        closed: true,
        // Shared edge is vertex 3 -> 0 (south -> north, reversed orientation)
        coords: [northShared, [-5955.875, -34990.1875], [-5955.625, -35010.4375], southShared],
      },
    ];
    const index = new ChunkedSpatialIndex(features, { cellSize: 25 });

    await withPresented([-5980, -35000], 12.0, 22, 1.25, async presented => {
      const midExpected: CrsPoint = [-5980.0, -35000.0];
      const midPx = presented.crsToScreen(midExpected)!;
      const inserted = insertVertexOnEdge(index, presented, [midPx[0] + 1, midPx[1] - 1], {
        baseRevision: 5,
        edgeRadiusPx: 10,
        midpointRadiusPx: 8,
      });
      assert.equal(inserted.status, 'ok');
      if (inserted.status !== 'ok') throw new Error('unreachable');
      assert.equal(inserted.snappedMidpoint, true);
      assert.ok(Object.is(inserted.insertedXy[0], midExpected[0]) && Object.is(inserted.insertedXy[1], midExpected[1]));
      assert.equal(inserted.commit.baseRevision, 5);
      assert.equal(inserted.commit.updates.length, 2, 'Both parcels sharing the reversed edge must be split together');

      const p101 = inserted.commit.updates.find(u => u.featureId === 'parcel-101')!;
      const p102 = inserted.commit.updates.find(u => u.featureId === 'parcel-102')!;
      assert.equal(p101.coords.length, 5);
      assert.equal(p102.coords.length, 5);
      assert.deepEqual(p101.coords[2], midExpected);
      assert.deepEqual(p102.coords[4], midExpected);
      // Untouched corners remain bit-identical.
      assert.ok(Object.is(p101.coords[0][0], -6005.125) && Object.is(p101.coords[0][1], -34990.375));
      assert.ok(Object.is(p102.coords[1][0], -5955.875) && Object.is(p102.coords[1][1], -34990.1875));

      // Apply updates to index, then remove the newly inserted shared vertex in one atomic step.
      for (const u of inserted.commit.updates) {
        index.upsertFeature({ id: u.featureId, closed: true, coords: u.coords });
      }
      const removed = removeVertex(index, presented, midPx, { baseRevision: 6 });
      assert.equal(removed.status, 'ok');
      if (removed.status !== 'ok') throw new Error('unreachable');
      assert.equal(removed.commit.updates.length, 2);
      assert.deepEqual(removed.commit.updates.find(u => u.featureId === 'parcel-101')!.coords, features[0].coords);
      assert.deepEqual(removed.commit.updates.find(u => u.featureId === 'parcel-102')!.coords, features[1].coords);
    });
  });

  it('atomically rejects vertex removal if any sharing feature would fall below minimum vertices', async () => {
    const shared: CrsPoint = [-5980.0, -34990.0];
    const index = new ChunkedSpatialIndex([
      {
        id: 'quad',
        closed: true,
        coords: [[-6005, -34990], shared, [-5980, -35010], [-6005, -35010]],
      },
      {
        id: 'triangle',
        closed: true,
        coords: [shared, [-5960, -34990], [-5970, -35010]],
      },
    ]);

    await withPresented([-5980, -34995], 12.0, 0, 1, async presented => {
      const sharedPx = presented.crsToScreen(shared)!;
      const res = removeVertex(index, presented, sharedPx, { baseRevision: 1 });
      assert.deepEqual(res, { status: 'rejected', reason: 'min-vertices', featureId: 'triangle' });
    });
  });
});

describe('GeometryDrawController and draw guides', () => {
  it('draws a polygon with snapping, orthogonal lock, mid-draw pan, backspace undo, start-vertex closing, and canvas guides', async () => {
    const existingCorner: CrsPoint = [-5980.0, -34990.0];
    const index = new ChunkedSpatialIndex([
      {
        id: 'parcel-101',
        closed: true,
        coords: [[-6005, -34990], existingCorner, [-5980, -35010], [-6005, -35010]],
      },
    ]);
    const draw = new GeometryDrawController(index);

    await withPresented([-5980, -34992], 12.0, 10, 1.25, async (presented, panTo) => {
      draw.begin('polygon');

      // 1. First vertex snaps cleanly to existingCorner.
      const cornerPx = presented.crsToScreen(existingCorner)!;
      const r1 = draw.addPoint(presented, [cornerPx[0] + 2, cornerPx[1] - 1]);
      assert.equal(r1.status, 'continued');
      assert.ok(Object.is(r1.state.vertices[0][0], existingCorner[0]) && Object.is(r1.state.vertices[0][1], existingCorner[1]));

      // 2. Second vertex uses orthogonal lock (eastward from existingCorner, no snap near pointer).
      const eastFree = presented.crsToScreen([-5962, -34988.5])!;
      const r2 = draw.addPoint(presented, eastFree, {
        vertexRadiusPx: 0,
        edgeRadiusPx: 0,
        orthogonal: true,
      });
      assert.equal(r2.status, 'continued');
      assert.ok(Object.is(r2.state.vertices[1][1], existingCorner[1]), 'Orthogonal lock must keep northing equal to anchor');

      // 3. Place an unintended vertex, then undo it with Backspace.
      draw.addPoint(presented, presented.crsToScreen([-5960, -34975])!, { vertexRadiusPx: 0, edgeRadiusPx: 0 });
      assert.equal(draw.active?.vertices.length, 3);
      draw.undoLastVertex();
      assert.equal(draw.active?.vertices.length, 2);

      // 4. Pan mid-draw, place 3rd vertex, and verify preview guides stay aligned with the panned frame.
      const panned = await panTo([-5970, -34985], 10);
      const thirdCrs: CrsPoint = [-5965, -34978];
      const r3 = draw.addPoint(panned, panned.crsToScreen(thirdCrs)!, { vertexRadiusPx: 0, edgeRadiusPx: 0 });
      assert.equal(r3.status, 'continued');
      assert.equal(r3.state.vertices.length, 3);

      // Hover near starting vertex on the panned frame -> closingStart activates.
      const startOnPanned = panned.crsToScreen(existingCorner)!;
      const hoverState = draw.pointerMove(panned, [startOnPanned[0] - 2, startOnPanned[1] + 2]);
      assert.equal(hoverState.closingStart, true);

      const guides = computeDrawGuides(panned, hoverState);
      assert.equal(guides.vertices.length, 3);
      assert.equal(guides.placedSegments.length, 2);
      assert.equal(guides.previewSegments.length, 1);
      assert.ok(guides.snapPoint && Math.hypot(guides.snapPoint[0] - startOnPanned[0], guides.snapPoint[1] - startOnPanned[1]) < 1e-9);

      let strokes = 0, fills = 0;
      const mockCtx: Canvas2dLike = {
        save() {}, restore() {}, beginPath() {}, moveTo() {}, lineTo() {}, arc() {}, setLineDash() {},
        stroke() { strokes++; },
        fill() { fills++; },
        strokeStyle: '', fillStyle: '', lineWidth: 1,
      };
      renderDrawGuidesToCanvas2d(mockCtx, guides);
      assert.equal(fills, 3, 'one fill per placed vertex');
      assert.equal(strokes, 6, 'placed + preview + 3 vertex borders + snap ring');

      // 5. Clicking start vertex closes and finishes the polygon with exact starting coordinates.
      const closed = draw.addPoint(panned, [startOnPanned[0] - 2, startOnPanned[1] + 2]);
      assert.equal(closed.status, 'finished');
      if (closed.status !== 'finished') throw new Error('unreachable');
      assert.equal(closed.geometry.closed, true);
      assert.equal(closed.geometry.coords.length, 3);
      assert.ok(Object.is(closed.geometry.coords[0][0], existingCorner[0]));
      assert.equal(draw.active, undefined);

      // 6. Polyline finishes cleanly at 2 vertices.
      draw.begin('polyline');
      draw.addPoint(panned, panned.crsToScreen([-5975, -34980])!, { vertexRadiusPx: 0, edgeRadiusPx: 0 });
      assert.equal(draw.finish(), undefined, '1 vertex is not enough for a polyline');
      draw.addPoint(panned, panned.crsToScreen([-5968, -34980])!, { vertexRadiusPx: 0, edgeRadiusPx: 0 });
      const line = draw.finish();
      assert.ok(line && line.closed === false && line.coords.length === 2);
    });
  });
});
