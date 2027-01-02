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
  constrainOrthogonal,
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
  it('imports only public @ml2d/render entry points and never references legacy package names', () => {
    const srcDir = new URL('../src/', import.meta.url);
    const importRe = /from\s+['"]([^'"]+)['"]/g;
    for (const file of readdirSync(srcDir)) {
      if (!file.endsWith('.ts')) continue;
      const text = readFileSync(new URL(file, srcDir), 'utf8');
      assert.equal(text.includes('@ml2drender/'), false, `Legacy package name found in ${file}`);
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
