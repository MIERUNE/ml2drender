import assert from 'node:assert/strict';
import type {
  InitOptions, MapOverlay, MapSession, MapSnapshot, RevisionToken,
  SessionDiagnosticCode, SnapshotOptions, StyleSpecification, View,
} from '../src/index.ts';

const view: View = { center: [0, 0], zoom: 2, width: 32, height: 32 };
const red = [255, 0, 0, 255];
const green = [0, 255, 0, 255];
const blue = [0, 0, 255, 255];
const clear = [0, 0, 0, 0];

async function centerPixel(session: MapSession) {
  const frame = await session.render();
  assert.ok(frame);
  const { data, width, height } = frame.image;
  const i = (width * (height / 2) + width / 2) * 4;
  return [...data.subarray(i, i + 4)];
}

function pointFeature(coords: [number, number], id = 1) {
  return { type: 'Feature' as const, id, properties: {}, geometry: { type: 'Point' as const, coordinates: coords } };
}

function pointStyle(coords: [number, number], color = '#ff0000', sourceId = 'pts'): StyleSpecification {
  return {
    version: 8,
    sources: { [sourceId]: { type: 'geojson', data: { type: 'FeatureCollection', features: [pointFeature(coords)] } } },
    layers: [{ id: 'dot', type: 'circle', source: sourceId, paint: { 'circle-color': color, 'circle-radius': 8 } }],
  };
}

function bgStyle(color: string): StyleSpecification {
  return { version: 8, sources: {}, layers: [{ id: 'bg', type: 'background', paint: { 'background-color': color } }] };
}

/** Verify non-fatal diagnostics for unsupported 2D features across submission paths. */
async function checkUnsupportedDiagnostics(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  const polygon = {
    type: 'Feature' as const,
    properties: {},
    geometry: { type: 'Polygon' as const, coordinates: [[[-10, -10], [10, -10], [10, 10], [-10, 10], [-10, -10]]] },
  };
  const unsupportedBase = (bgColor: string, extra?: Partial<StyleSpecification>): StyleSpecification => ({
    version: 8,
    terrain: { source: 'dem', exaggeration: 1.5 },
    sources: {
      dem: { type: 'raster-dem', tiles: ['test://dem/{z}/{x}/{y}'] },
      box: { type: 'geojson', data: polygon },
      vid: { type: 'video', urls: ['test://movie.mp4'], coordinates: [[-10, 10], [10, 10], [10, -10], [-10, -10]] },
    },
    layers: [
      { id: 'bg', type: 'background', paint: { 'background-color': bgColor } },
      // Keep the background visible for paint edits. Both the extrusion and its ref are unsupported.
      { id: 'extrude', type: 'fill-extrusion', source: 'box', layout: { visibility: 'none' }, paint: { 'fill-extrusion-color': '#00ff00', 'fill-extrusion-height': 10 } },
      { id: 'extrude-ref', ref: 'extrude', paint: { 'fill-extrusion-color': '#0000ff' } } as never,
    ],
    ...extra,
  });

  const expectedStyleDiags = [
    { path: 'style.terrain', code: 'unsupported' as SessionDiagnosticCode },
    { path: 'style.sources.vid.type', code: 'unsupported' as SessionDiagnosticCode },
    { path: 'style.layers[1].type', code: 'unsupported' as SessionDiagnosticCode },
    { path: 'style.layers[2].ref', code: 'unsupported' as SessionDiagnosticCode },
  ];
  const stripMsg = (ds: readonly { path: string; code: SessionDiagnosticCode; message: string }[]) =>
    ds.map(({ path, code, message }) => {
      assert.ok(message.length > 0);
      return { path, code };
    });

  // 1. Fresh session: unsupported features warn without blocking 2D rendering.
  const fresh = create({ loadResource: async () => null });
  try {
    const initial = await fresh.submit({ view, style: unsupportedBase('#ff0000') });
    assert.equal(initial.status, 'applied');
    assert.deepEqual(stripMsg(initial.diagnostics), expectedStyleDiags);
    assert.deepEqual(await centerPixel(fresh), red);

    // 2. Unchanged returns the same diagnostics.
    const same = await fresh.submit({ view, style: unsupportedBase('#ff0000') });
    assert.equal(same.status, 'unchanged');
    assert.deepEqual(same.diagnostics, initial.diagnostics);

    // 3. Incremental paint edit on a sibling layer preserves identical diagnostics.
    const painted = await fresh.submit({ view, style: unsupportedBase('#0000ff') });
    assert.equal(painted.status, 'applied');
    assert.deepEqual(stripMsg(painted.diagnostics), expectedStyleDiags);
    assert.deepEqual(await centerPixel(fresh), blue);

    // 4. Full style replacement preserves identical diagnostics.
    const replaced = await fresh.submit({ view, style: unsupportedBase('#00ff00', { name: 'v2' }) });
    assert.equal(replaced.status, 'applied');
    assert.deepEqual(stripMsg(replaced.diagnostics), expectedStyleDiags);
    assert.deepEqual(await centerPixel(fresh), green);

    // 5. Removing unsupported features clears diagnostics.
    const clean = await fresh.submit({ view, style: bgStyle('#ff0000') });
    assert.equal(clean.status, 'applied');
    assert.deepEqual(clean.diagnostics, []);

    // 6. Adding an extrusion warns and leaves the 2D background intact.
    const addedLayer: StyleSpecification = {
      version: 8,
      sources: { box: { type: 'geojson', data: polygon } },
      layers: [
        { id: 'bg', type: 'background', paint: { 'background-color': '#ff0000' } },
        { id: 'extrude', type: 'fill-extrusion', source: 'box', paint: { 'fill-extrusion-color': '#00ff00', 'fill-extrusion-height': 10 } },
      ],
    };
    const inc = await fresh.submit({ view, style: addedLayer });
    assert.equal(inc.status, 'applied');
    assert.deepEqual(stripMsg(inc.diagnostics), [{ path: 'style.layers[1].type', code: 'unsupported' }]);
    assert.deepEqual(await centerPixel(fresh), red);
  } finally {
    fresh.dispose();
  }

  // 7. view.pitch diagnostics: 0 is silent, non-zero warns and toggles cleanly, non-finite rejects.
  const pitchSession = create();
  try {
    const pitch0 = await pitchSession.submit({ view: { ...view, pitch: 0 } as View, style: bgStyle('#ff0000') });
    assert.equal(pitch0.status, 'applied');
    assert.deepEqual(pitch0.diagnostics, []);

    const pitch45 = await pitchSession.submit({ view: { ...view, pitch: 45 } as View, style: bgStyle('#ff0000') });
    assert.equal(pitch45.status, 'applied');
    assert.deepEqual(stripMsg(pitch45.diagnostics), [{ path: 'view.pitch', code: 'unsupported' }]);
    assert.deepEqual(await centerPixel(pitchSession), red);

    const pitch45Again = await pitchSession.submit({ view: { ...view, pitch: 45 } as View, style: bgStyle('#ff0000') });
    assert.equal(pitch45Again.status, 'unchanged');
    assert.deepEqual(pitch45Again.diagnostics, pitch45.diagnostics);

    const backTo0 = await pitchSession.submit({ view: { ...view, pitch: 0 } as View, style: bgStyle('#ff0000') });
    assert.equal(backTo0.status, 'applied');
    assert.deepEqual(backTo0.diagnostics, []);

    for (const badPitch of [NaN, Infinity, '45', null]) {
      const bad = await pitchSession.submit({ view: { ...view, pitch: badPitch } as unknown as View, style: bgStyle('#ff0000') });
      assert.equal(bad.status, 'rejected');
      assert.deepEqual(stripMsg(bad.diagnostics), [{ path: 'view', code: 'invalid' }]);
    }
  } finally {
    pitchSession.dispose();
  }

  // 8. Overlays report unsupported features alongside missing-source and base diagnostics.
  const overlaySession = create({ loadResource: async () => null });
  try {
    const overlay: MapOverlay = {
      scope: '3d',
      style: {
        sources: {
          box: { type: 'geojson', data: polygon },
          vid: { type: 'video', urls: ['test://ov.mp4'], coordinates: [[-1, 1], [1, 1], [1, -1], [-1, -1]] },
        },
        layers: [
          { id: 'extrude', type: 'fill-extrusion', source: 'box', paint: { 'fill-extrusion-color': '#00ff00', 'fill-extrusion-height': 5 } },
          { id: 'waiting', type: 'circle', source: 'absent', paint: { 'circle-color': '#0000ff' } },
        ],
      },
    };
    const combined = await overlaySession.submit({
      view: { ...view, pitch: 30 } as View,
      style: unsupportedBase('#ff0000'),
      overlays: [overlay],
    });
    assert.equal(combined.status, 'applied');
    assert.deepEqual(stripMsg(combined.diagnostics), [
      { path: 'view.pitch', code: 'unsupported' },
      ...expectedStyleDiags,
      { path: 'overlays[0].style.sources.vid.type', code: 'unsupported' },
      { path: 'overlays[0].style.layers[0].type', code: 'unsupported' },
      { path: 'overlays[0].style.layers[1].source', code: 'missing-source' },
    ]);
    assert.deepEqual(await centerPixel(overlaySession), red);
  } finally {
    overlaySession.dispose();
  }
}

/** Verify per-source RevisionToken capture skipping, scoping, fallback, and validation. */
async function checkSourceVersions(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  // 1. Base sourceVersions skips scanning unchanged sources across camera pans and paint edits,
  //    picks up mutations on token bump (number, string, symbol), and falls back when omitted.
  const session = create();
  try {
    let dataReads = 0;
    const features = [pointFeature([0, 0])];
    const makeSource = () => ({
      type: 'geojson' as const,
      get data() {
        dataReads++;
        return { type: 'FeatureCollection' as const, features };
      },
    });
    const makeStyle = (color: string): StyleSpecification => ({
      version: 8,
      sources: { pts: makeSource() },
      layers: [{ id: 'dot', type: 'circle', source: 'pts', paint: { 'circle-color': color, 'circle-radius': 8 } }],
    });

    assert.equal((await session.submit({ view, style: makeStyle('#ff0000'), sourceVersions: { pts: 1 } })).status, 'applied');
    assert.deepEqual(await centerPixel(session), red);
    const readsAfterInit = dataReads;
    assert.ok(readsAfterInit > 0);

    // Mutate inline coordinates in place while keeping token 1: must NOT scan `data`.
    features[0].geometry.coordinates = [90, 0];
    assert.equal((await session.submit({
      view: { ...view, center: [0.0001, 0] },
      style: makeStyle('#ff0000'),
      sourceVersions: { pts: 1 },
    })).status, 'applied');
    assert.equal(dataReads, readsAfterInit, 'version-matched source must not be scanned on camera pan');
    assert.deepEqual(await centerPixel(session), red);

    // Layer paint edit with the same source version also skips scanning `data`.
    assert.equal((await session.submit({
      view,
      style: makeStyle('#0000ff'),
      sourceVersions: { pts: 1 },
    })).status, 'applied');
    assert.equal(dataReads, readsAfterInit, 'version-matched source must not be scanned on paint edit');
    assert.deepEqual(await centerPixel(session), blue);

    // Bumping token (string) reads the updated coordinates (point moved off-screen).
    assert.equal((await session.submit({
      view,
      style: makeStyle('#0000ff'),
      sourceVersions: { pts: 'v2' },
    })).status, 'applied');
    assert.ok(dataReads > readsAfterInit);
    assert.deepEqual(await centerPixel(session), clear);

    // Bumping token (symbol) picks up returning point.
    const sym: RevisionToken = Symbol('v3');
    features[0].geometry.coordinates = [0, 0];
    assert.equal((await session.submit({
      view,
      style: makeStyle('#00ff00'),
      sourceVersions: { pts: sym },
    })).status, 'applied');
    assert.deepEqual(await centerPixel(session), green);

    // Omitting sourceVersions falls back to deep scanning and detects in-place mutation.
    features.push(pointFeature([0, 0], 2));
    features[0].geometry.coordinates = [90, 0];
    features[1].geometry.coordinates = [90, 0];
    assert.equal((await session.submit({ view, style: makeStyle('#00ff00') })).status, 'applied');
    assert.deepEqual(await centerPixel(session), clear);
  } finally {
    session.dispose();
  }

  // 2. Mixed versioned + unversioned sources in the same style.
  const mixed = create();
  try {
    let staticReads = 0;
    const staticFeatures = [pointFeature([0, 0])];
    const dynamicFeatures = [pointFeature([90, 0])];
    const makeMixed = (): StyleSpecification => ({
      version: 8,
      sources: {
        static: {
          type: 'geojson',
          get data() { staticReads++; return { type: 'FeatureCollection' as const, features: staticFeatures }; },
        },
        dynamic: {
          type: 'geojson',
          data: { type: 'FeatureCollection', features: dynamicFeatures },
        },
      },
      layers: [
        { id: 's', type: 'circle', source: 'static', paint: { 'circle-color': '#ff0000', 'circle-radius': 8 } },
        { id: 'd', type: 'circle', source: 'dynamic', paint: { 'circle-color': '#0000ff', 'circle-radius': 8 } },
      ],
    });
    await mixed.submit({ view, style: makeMixed(), sourceVersions: { static: 1 } });
    assert.deepEqual(await centerPixel(mixed), red);
    const baseReads = staticReads;
    // Mutate both sources in place; only `dynamic` is unversioned so only `dynamic` updates.
    staticFeatures[0].geometry.coordinates = [90, 0];
    dynamicFeatures[0].geometry.coordinates = [0, 0];
    await mixed.submit({ view, style: makeMixed(), sourceVersions: { static: 1 } });
    assert.equal(staticReads, baseReads);
    assert.deepEqual(await centerPixel(mixed), blue);
  } finally {
    mixed.dispose();
  }

  // 3. Overlay sourceVersions: scoped per overlay, no cross-scope collision, and preserves
  //    beforeId / globalState / featureState edits without re-scanning source data.
  const scoped = create();
  try {
    let aReads = 0;
    const aFeatures = [pointFeature([0, 0])];
    const makeOverlayA = (extra?: Partial<MapOverlay>): MapOverlay => ({
      scope: 'a',
      sourceVersions: { pts: 1 },
      style: {
        state: { tint: { default: '#ff0000' } },
        sources: {
          pts: {
            type: 'geojson',
            get data() { aReads++; return { type: 'FeatureCollection' as const, features: aFeatures }; },
          },
        },
        layers: [{ id: 'dot', type: 'circle', source: 'pts', paint: { 'circle-color': ['global-state', 'tint'], 'circle-radius': 8 } }],
      },
      ...extra,
    });
    const overlayB: MapOverlay = {
      scope: 'b',
      sourceVersions: { pts: 1 },
      style: {
        sources: { pts: { type: 'geojson', data: { type: 'FeatureCollection', features: [pointFeature([90, 0])] } } },
        layers: [{ id: 'dot', type: 'circle', source: 'pts', paint: { 'circle-color': '#00ff00', 'circle-radius': 8 } }],
      },
    };
    const baseStyle: StyleSpecification = {
      version: 8,
      sources: {},
      layers: [{ id: 'bg', type: 'background', paint: { 'background-color': '#000000' } }],
    };

    assert.equal((await scoped.submit({ view, style: baseStyle, overlays: [makeOverlayA(), overlayB] })).status, 'applied');
    assert.deepEqual(await centerPixel(scoped), red);
    const afterInit = aReads;

    // Identical submission is unchanged without reading overlay A's data.
    assert.equal((await scoped.submit({ view, style: baseStyle, overlays: [makeOverlayA(), overlayB] })).status, 'unchanged');
    assert.equal(aReads, afterInit);

    // Updating overlay A's globalState or beforeId works without reading `pts`.
    aFeatures[0].geometry.coordinates = [90, 0];
    assert.equal((await scoped.submit({
      view,
      style: baseStyle,
      overlays: [makeOverlayA({ globalState: { tint: '#0000ff' } }), overlayB],
    })).status, 'applied');
    assert.equal(aReads, afterInit);
    assert.deepEqual(await centerPixel(scoped), blue);

    // Putting overlay A before `bg` hides it behind the opaque background, still without reading `pts`.
    assert.equal((await scoped.submit({
      view,
      style: baseStyle,
      overlays: [makeOverlayA({ beforeId: 'bg', globalState: { tint: '#0000ff' } }), overlayB],
    })).status, 'applied');
    assert.equal(aReads, afterInit);
    assert.deepEqual(await centerPixel(scoped), [0, 0, 0, 255]);

    // Bumping overlay A's version picks up the moved point.
    assert.equal((await scoped.submit({
      view,
      style: baseStyle,
      overlays: [makeOverlayA({ sourceVersions: { pts: 2 }, globalState: { tint: '#0000ff' } }), overlayB],
    })).status, 'applied');
    assert.ok(aReads > afterInit);
    assert.deepEqual(await centerPixel(scoped), [0, 0, 0, 255]);
  } finally {
    scoped.dispose();
  }

  // 4. Rejection isolation + source removal/re-addition + pending queue + immutable mode.
  const edge = create();
  try {
    await edge.submit({ view, style: pointStyle([0, 0], '#ff0000'), sourceVersions: { pts: 1 } });
    assert.deepEqual(await centerPixel(edge), red);

    // A rejected submission with version 2 must not poison version 2 for the next valid submission.
    const invalidV2 = pointStyle([90, 0], '#0000ff');
    (invalidV2.layers[0].paint as Record<string, unknown>)['circle-opacity'] = -1;
    assert.equal((await edge.submit({ view, style: invalidV2, sourceVersions: { pts: 2 } })).status, 'rejected');
    assert.equal((await edge.submit({ view, style: pointStyle([90, 0], '#0000ff'), sourceVersions: { pts: 2 } })).status, 'applied');
    assert.deepEqual(await centerPixel(edge), clear);

    // Removing a source and re-adding it with the same token captures the fresh source.
    assert.equal((await edge.submit({ view, style: bgStyle('#000000'), sourceVersions: { pts: 2 } })).status, 'applied');
    assert.equal((await edge.submit({ view, style: pointStyle([0, 0], '#00ff00'), sourceVersions: { pts: 2 } })).status, 'applied');
    assert.deepEqual(await centerPixel(edge), green);

    // Returning to A(v2) while B(v3) is pending supersedes B and returns unchanged.
    const pendingRes = await Promise.all([
      edge.submit({ view, style: pointStyle([90, 0], '#ff0000'), sourceVersions: { pts: 3 } }),
      edge.submit({ view, style: pointStyle([0, 0], '#00ff00'), sourceVersions: { pts: 2 } }),
    ]);
    assert.deepEqual(pendingRes.map(r => r.status), ['superseded', 'unchanged']);
    assert.deepEqual(await centerPixel(edge), green);

    // Validation errors for malformed sourceVersions on base and overlay.
    for (const bad of [null, [], 'v1', { pts: NaN }, { pts: Infinity }, { pts: {} }] as unknown[]) {
      const baseRes = await edge.submit({
        view, style: pointStyle([0, 0]), sourceVersions: bad as MapSnapshot['sourceVersions'],
      });
      assert.equal(baseRes.status, 'rejected');
      assert.equal(baseRes.diagnostics[0].path, 'sourceVersions');
      assert.equal(baseRes.diagnostics[0].code, 'invalid');

      const ovRes = await edge.submit({
        view,
        style: bgStyle('#000000'),
        overlays: [{ scope: 'bad', style: { sources: {}, layers: [] }, sourceVersions: bad as MapOverlay['sourceVersions'] }],
      });
      assert.equal(ovRes.status, 'rejected');
      assert.equal(ovRes.diagnostics[0].path, 'overlays[0].sourceVersions');
      assert.equal(ovRes.diagnostics[0].code, 'invalid');
    }
  } finally {
    edge.dispose();
  }

  // 5. immutable: true + sourceVersions: unchanged immutable style hits O(1) fast-path,
  //    and bumping a token with a new source updates cleanly.
  const imm = create({ immutable: true });
  try {
    let layerReads = 0;
    const baseStyle = pointStyle([0, 0], '#ff0000');
    const s1 = { ...baseStyle };
    const layers = baseStyle.layers;
    Object.defineProperty(s1, 'layers', { enumerable: true, get() { layerReads++; return layers; } });
    const s2 = { ...baseStyle, sources: { pts: pointStyle([90, 0], '#ff0000').sources.pts } };
    assert.equal((await imm.submit({ view, style: s1, sourceVersions: { pts: 1 } })).status, 'applied');
    assert.deepEqual(await centerPixel(imm), red);
    const readsAfterInit = layerReads;
    const panned = { ...view, center: [0.0001, 0] as [number, number] };
    assert.equal((await imm.submit({ view: panned, style: s1, sourceVersions: { pts: 1 } })).status, 'applied');
    assert.equal(layerReads, readsAfterInit, 'immutable captureStyle should skip re-walking unchanged style');
    // Keeping token 1 with a different source object keeps the v1 source; bumping to 2 switches to s2.
    assert.equal((await imm.submit({ view: panned, style: s2, sourceVersions: { pts: 1 } })).status, 'unchanged');
    assert.equal((await imm.submit({ view, style: s2, sourceVersions: { pts: 2 } })).status, 'applied');
    assert.deepEqual(await centerPixel(imm), clear);
  } finally {
    imm.dispose();
  }
}

// A pending removal, omitted token or different version breaks the token chain,
// even when the next submission arrives before the pending one is applied.
async function checkTokenRestart(create: () => MapSession) {
  const empty: StyleSpecification = { version: 8, sources: {}, layers: [] };
  const camera = { ...view, width: 320 };
  for (const scoped of [false, true]) {
    function snapshot(style: StyleSpecification, token?: number): MapSnapshot {
      const sourceVersions = token === undefined ? undefined : { pts: token };
      return scoped
        ? { view: camera, style: empty, overlays: [{ scope: 'pins', style, sourceVersions }] }
        : { view: camera, style, sourceVersions };
    }
    for (const middle of [snapshot(empty), snapshot(pointStyle([25, 0])), snapshot(pointStyle([10, 0]), 2)]) {
      const session = create();
      try {
        await session.submit(snapshot(pointStyle([0, 0]), 1));
        assert.deepEqual(await centerPixel(session), red);
        const pending = session.submit(middle);
        const last = session.submit(snapshot(pointStyle([25, 0]), 1));
        const [, outcome] = await Promise.all([pending, last]);
        assert.equal(outcome.status, 'applied');
        const { data, width, height } = (await session.render())!.image;
        const pixel = (x: number) => {
          const i = (width * (height / 2) + x) * 4;
          return [...data.subarray(i, i + 4)];
        };
        assert.deepEqual(pixel(160), clear);
        assert.deepEqual(pixel(302), red); // 25 degrees east at zoom 2.
      } finally {
        session.dispose();
      }
    }
  }
}

export async function checkVersionsAndDiagnostics(create: (options?: InitOptions & SnapshotOptions) => MapSession) {
  await checkUnsupportedDiagnostics(create);
  await checkSourceVersions(create);
  await checkTokenRestart(create);
  console.log('ok: sourceVersions capture skipping and unsupported 2D diagnostics');
}
