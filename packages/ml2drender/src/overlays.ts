import {
  type Backend, type FeatureState, type StyleSpecification,
  validateState,
} from './api.ts';
import type { MapSnapshot, RevisionToken, SessionDiagnostic } from './session.ts';
import { capture } from './snapshot.ts';

/** An independently owned Style Spec fragment. All IDs and state keys are local. */
export interface MapOverlay {
  /** Stable nonempty identity, unique in this snapshot. */
  scope: string;
  style: Pick<StyleSpecification, 'sources' | 'layers' | 'state'>;
  /** Optional per-source version tokens for `style.sources` in this scope. When a source's
   * token matches the previous submission's token for the same source ID, capture reuses the
   * previously captured source without scanning its inline data. Change the token for any
   * data or option change. Immutable inputs still require new objects and arrays. */
  sourceVersions?: Readonly<Record<string, RevisionToken>>;
  /** A layer ID in the base style. Append while the anchor is absent. */
  beforeId?: string;
  globalState?: Record<string, unknown>;
  featureState?: readonly FeatureState[];
}

export class OverlayError extends Error {
  readonly path: string;
  constructor(path: string, message: string) {
    super(message);
    this.path = path;
  }
}

// A tuple cannot collide with a separator in a user ID. Escape the same
// prefix on the base, including references to currently undeclared keys.
export function name(scope: string, id: string): string {
  if (!scope) return id.startsWith('@') ? '@' + id : id;
  return '@' + JSON.stringify([scope, id]);
}

/** Inverse of name(), only for styles that actually went through composition. */
export function localName(value: string): [scope: string, id: string] {
  if (!value.startsWith('@')) return ['', value];
  return value.startsWith('@@') ? ['', value.slice(1)] : JSON.parse(value.slice(1));
}

// Only expression-bearing fields enter here. Keep literal data, match
// labels, geographic objects, sprite names and feature property keys intact.
function expressions<T>(value: T, scope: string): T {
  if (!value || typeof value !== 'object') return value;
  if (Array.isArray(value)) {
    const [op, key] = value;
    if (op === 'literal' || op === 'within' || op === 'distance') return value;
    if (op === 'global-state' && value.length === 2 && typeof key === 'string') {
      const scoped = name(scope, key);
      return scoped === key ? value : [op, scoped] as T;
    }
    let copy: unknown[] | undefined;
    for (let i = 0; i < value.length; i++) {
      if (op === 'match' && i >= 2 && i % 2 === 0 && i < value.length - 1) continue;
      const item = expressions(value[i], scope);
      if (item !== value[i]) (copy ??= value.slice())[i] = item;
    }
    return (copy ?? value) as T;
  }
  let copy: Record<string, unknown> | undefined;
  for (const [key, field] of Object.entries(value)) {
    const item = expressions(field, scope);
    if (item !== field) (copy ??= Object.assign(Object.create(null), value))[key] = item;
  }
  return (copy ?? value) as T;
}

type Layer = StyleSpecification['layers'][number];

// Captured objects are immutable and private to the session, so each keeps its renamed form while it
// stays in the same scope. A change to one fragment must not rename the others again.
const renamed = new WeakMap<object, { scope: string; value: object }>();

function scoped<T extends object>(original: T, scope: string, rename: (original: T, scope: string) => T): T {
  // Leave a malformed declaration for the validator.
  if (!original || typeof original !== 'object') return original;
  const known = renamed.get(original);
  if (known?.scope === scope) return known.value as T;
  const value = rename(original, scope);
  renamed.set(original, { scope, value });
  return value;
}

function renameLayer(layer: Layer, scope: string): Layer {
  const mapped: Record<string, unknown> = { ...layer, id: name(scope, layer.id) };
  for (const key of ['source', 'ref'] as const) {
    const id = mapped[key];
    if (typeof id === 'string') mapped[key] = name(scope, id);
  }
  for (const key of ['layout', 'paint', 'filter']) {
    if (key in mapped) mapped[key] = expressions(mapped[key], scope);
  }
  return mapped as Layer;
}

function append<T>(target: Record<string, T>, scope: string, fields?: Record<string, T>) {
  for (const [key, value] of Object.entries(fields ?? {})) target[name(scope, key)] = value;
}

// Retain the original source objects, especially large inline GeoJSON.
function reuse<T>(next: Record<string, T>, old?: Record<string, T>) {
  const keys = Object.keys(next);
  return old && keys.length === Object.keys(old).length && keys.every(key => next[key] === old[key]) ? old : next;
}

const SUPPORTED_LAYERS = new Set([
  'background', 'fill', 'line', 'circle', 'symbol', 'raster', 'heatmap', 'hillshade', 'color-relief',
]);
const SUPPORTED_SOURCES = new Set(['vector', 'raster', 'raster-dem', 'geojson', 'image']);

function unsupportedDiagnostics(
  style: Pick<StyleSpecification, 'sources' | 'layers'> & { terrain?: unknown },
  prefix: string,
  diagnostics: SessionDiagnostic[],
): void {
  if ('terrain' in style && style.terrain !== undefined && style.terrain !== null) {
    diagnostics.push(Object.freeze({
      path: `${prefix}.terrain`,
      message: 'Terrain is not supported in 2D rendering',
      code: 'unsupported' as const,
    }));
  }
  if (style.sources && typeof style.sources === 'object' && !Array.isArray(style.sources)) {
    for (const [id, source] of Object.entries(style.sources)) {
      if (source && typeof source === 'object' && typeof source.type === 'string' && !SUPPORTED_SOURCES.has(source.type)) {
        diagnostics.push(Object.freeze({
          path: `${prefix}.sources.${id}.type`,
          message: `Unsupported source type "${source.type}"`,
          code: 'unsupported' as const,
        }));
      }
    }
  }
  if (Array.isArray(style.layers)) {
    let byId: Map<string, Layer> | undefined;
    for (const [i, layer] of style.layers.entries()) {
      if (!layer || typeof layer !== 'object') continue;
      let type = (layer as { type?: unknown }).type;
      let field = 'type';
      if (typeof type !== 'string' && 'ref' in layer && typeof layer.ref === 'string') {
        byId ??= new Map(
          style.layers.filter((l): l is Layer => !!l && typeof l.id === 'string').map(l => [l.id, l]),
        );
        type = (byId.get(layer.ref) as { type?: unknown } | undefined)?.type;
        field = 'ref';
      }
      if (typeof type === 'string' && !SUPPORTED_LAYERS.has(type)) {
        diagnostics.push(Object.freeze({
          path: `${prefix}.layers[${i}].${field}`,
          message: `Unsupported layer type "${type}"`,
          code: 'unsupported' as const,
        }));
      }
    }
  }
}

function checkShape({ style, beforeId }: MapOverlay, path: string) {
  if (!style || !Array.isArray(style.layers) || !style.sources || typeof style.sources !== 'object' || Array.isArray(style.sources)) {
    throw new OverlayError(path + '.style', 'Expected sources and a layers array');
  }
  if (beforeId !== undefined && typeof beforeId !== 'string') {
    throw new OverlayError(path + '.beforeId', 'Expected a base layer ID');
  }
}

export function composeStyle(input: MapSnapshot, previous?: StyleSpecification) {
  const { style: base, overlays } = input;
  const diagnostics: SessionDiagnostic[] = [];
  unsupportedDiagnostics(base, 'style', diagnostics);
  if (!overlays?.length) return { style: base, diagnostics: Object.freeze(diagnostics) };
  const sources: StyleSpecification['sources'] = Object.create(null);
  const state: NonNullable<StyleSpecification['state']> = Object.create(null);
  append(sources, '', base.sources);
  append(state, '', base.state);
  const anchors = new Set(base.layers.map(layer => layer.id));
  const groups = new Map<string | undefined, { layer: Layer; scope: string }[]>();
  const scopes = new Set<string>();
  for (const [index, overlay] of overlays.entries()) {
    const path = `overlays[${index}]`;
    if (!overlay || typeof overlay.scope !== 'string' || !overlay.scope || scopes.has(overlay.scope)) {
      throw new OverlayError(path + '.scope', 'Expected a unique, nonempty overlay scope');
    }
    const { scope, style, beforeId } = overlay;
    scopes.add(scope);
    checkShape(overlay, path);
    unsupportedDiagnostics(style, `${path}.style`, diagnostics);
    append(sources, scope, style.sources);
    append(state, scope, style.state);
    const anchor = beforeId !== undefined && anchors.has(beforeId) ? beforeId : undefined;
    const group = groups.get(anchor) ?? [];
    groups.set(anchor, group);
    const byId = new Map<string, Layer>();
    for (const [i, layer] of style.layers.entries()) {
      if (!layer || typeof layer.id !== 'string' || byId.has(layer.id)) {
        throw new OverlayError(`${path}.style.layers[${i}].id`, 'Expected a unique layer ID within the scope');
      }
      byId.set(layer.id, layer);
    }
    for (const [i, layer] of style.layers.entries()) {
      const parent = 'ref' in layer && typeof layer.ref === 'string' ? byId.get(layer.ref) : layer;
      if (parent && parent.type !== 'background' && 'source' in parent && typeof parent.source === 'string'
        && !Object.hasOwn(style.sources, parent.source)) {
        diagnostics.push(Object.freeze({
          path: `${path}.style.layers[${i}].${parent === layer ? 'source' : 'ref'}`,
          message: `Layer "${layer.id}" is waiting for source "${parent.source}" in scope "${scope}"`,
          code: 'missing-source' as const,
        }));
        continue;
      }
      group.push({ layer, scope });
    }
  }

  const layers: Layer[] = [];
  let byId: Map<string, Layer> | undefined;
  function insert(anchor?: string) {
    for (const { layer: original, scope } of groups.get(anchor) ?? []) {
      const layer = scoped(original, scope, renameLayer);
      let old = previous?.layers[layers.length];
      if (previous && old?.id !== layer.id) {
        byId ??= new Map(previous.layers.map(l => [l.id, l]));
        old = byId.get(layer.id);
      }
      // Share the parts that did not change, so that the planner can skip them.
      const shared = old?.id === layer.id ? capture(layer, old) as Layer : layer;
      if (shared !== layer) renamed.set(original, { scope, value: shared });
      layers.push(shared);
    }
  }
  for (const layer of base.layers) {
    insert(layer.id);
    layers.push(scoped(layer, '', renameLayer));
  }
  insert();
  const old = previous ?? base;
  const style: StyleSpecification = {
    ...base, sources: reuse(sources, old.sources), layers,
  };
  if (base.state || Object.keys(state).length) style.state = reuse(state, old.state);
  if (base.projection) style.projection = scoped(base.projection, '', expressions);
  if (base.sky) style.sky = scoped(base.sky, '', expressions);
  if (base.light) style.light = scoped(base.light, '', expressions);
  if (base.terrain?.source?.startsWith('@')) style.terrain = scoped(base.terrain, '', renameSource);
  return { style, diagnostics: Object.freeze(diagnostics) };
}

function renameSource<T extends { source: string }>(item: T, scope: string): T {
  return { ...item, source: name(scope, item.source) };
}

export function composeState(
  input: MapSnapshot,
  parts: { global: boolean; feature: boolean } = { global: true, feature: true },
) {
  if (!input.overlays?.length) return input;
  const globalState: Record<string, unknown> | undefined = parts.global ? Object.create(null) : undefined;
  const featureState: FeatureState[] | undefined = parts.feature ? [] : undefined;
  function add(scope: string, fragment: MapSnapshot | MapOverlay) {
    if (globalState && featureState) {
      validateState(fragment);
    } else if (globalState) {
      validateState({ globalState: fragment.globalState });
    } else if (featureState) {
      validateState({ featureState: fragment.featureState });
    }
    if (globalState) append(globalState, scope, fragment.globalState);
    if (featureState) {
      for (const entry of fragment.featureState ?? []) {
        featureState.push(scope || entry.source.startsWith('@') ? scoped(entry, scope, renameSource) : entry);
      }
    }
  }
  add('', input);
  for (const [index, overlay] of input.overlays.entries()) {
    try {
      add(overlay.scope, overlay);
    } catch (error) {
      throw new OverlayError(`overlays[${index}]`, (error as Error).message);
    }
  }
  return { globalState, featureState };
}

// Inline data can be large. Leave out what a published revision already checked.
function checkable(style: StyleSpecification, previous?: Pick<StyleSpecification, 'sources'>): string {
  const checked = new Set<unknown>(Object.values(previous?.sources ?? {}));
  const sources = style.sources && Object.fromEntries(Object.entries(style.sources).map(([id, source]) =>
    [id, checked.has(source) && source.type === 'geojson' && typeof source.data !== 'string'
      ? { ...source, data: { type: 'FeatureCollection', features: [] } } : source]));
  return JSON.stringify({ ...style, sources });
}

/** Check the base in its own namespace, so that a diagnostic names the caller's IDs. */
export function validateBase(backend: Backend, style: StyleSpecification, previous?: StyleSpecification) {
  backend.validateStyle(checkable(style, previous));
}

// The ordinary renderer accepts lenient full styles. Check overlay declarations
// separately before a replacement, or when an inactive layer evades edit validation.
export function validateOverlays(backend: Backend, next: MapSnapshot, previous?: MapSnapshot) {
  const checked = new Map(previous?.overlays?.map(overlay => [overlay.scope, overlay.style]));
  for (const [index, overlay] of (next.overlays ?? []).entries()) {
    const old = checked.get(overlay.scope);
    if (old === overlay.style) continue;
    try {
      checkStyle(backend, overlay.style, old);
    } catch (error) {
      throw new OverlayError(`overlays[${index}].style`, (error as Error).message);
    }
  }
}

function checkStyle(backend: Backend, { sources, layers, state }: MapOverlay['style'], old?: MapOverlay['style']) {
  backend.validateOverlay(checkable({ version: 8, sources, layers, state }, old));
}

function checkOverlay(backend: Backend, overlay: MapOverlay, path: string, prior?: MapOverlay): FailedOverlay | undefined {
  let field = path;
  try {
    checkShape(overlay, path);
    validateState(overlay);
    if (overlay.style !== prior?.style) {
      field += '.style';
      checkStyle(backend, overlay.style, prior?.style);
    }
    return undefined;
  } catch (error) {
    // Only declaration errors can be attributed to this scope. A backend failure
    // (e.g. a trap) must reject the request, even if it happened during validation.
    if (!(error instanceof Error)) throw error;
    if (field !== path && !error.message.startsWith('style error:')) throw error;
    const at = error instanceof OverlayError ? error.path : field;
    return { overlay, field: at.slice(path.length), message: error.message };
  }
}

/** An overlay that failed in the latest submission. Kept apart from the applied declaration. */
export interface FailedOverlay {
  overlay: MapOverlay;
  /** Path within the overlay, starting with a dot, or empty for the whole overlay. */
  field: string;
  message: string;
}

/** Resolve each scope against the last applied declaration before composing a single edit batch.
 * The verdict on an overlay depends only on its content, so `failed` skips checking it again. */
export function recoverOverlays(
  backend: Backend, next: MapSnapshot, previous?: MapSnapshot, failed?: ReadonlyMap<string, FailedOverlay>,
) {
  const old = new Map(previous?.overlays?.map(o => [o.scope, o]));
  const seen = new Set<string>();
  const failures = new Map<string, FailedOverlay>();
  const diagnostics: SessionDiagnostic[] = [];
  const overlays: MapOverlay[] = [];
  const indices: number[] = [];
  for (const [index, overlay] of (next.overlays ?? []).entries()) {
    const scope = overlay?.scope;
    const path = `overlays[${index}]`;
    if (!scope || typeof scope !== 'string' || seen.has(scope)) {
      throw new OverlayError(path + '.scope', 'Expected a unique, nonempty overlay scope');
    }
    seen.add(scope);
    const prior = old.get(scope);
    const known = failed?.get(scope);
    const failure = overlay === prior ? undefined
      : known?.overlay === overlay ? known : checkOverlay(backend, overlay, path, prior);
    if (failure) {
      failures.set(scope, failure);
      diagnostics.push(Object.freeze({
        code: 'invalid', scope, path: path + failure.field, message: failure.message,
        recovery: prior ? 'retained' : 'omitted',
      }));
      if (!prior) continue;
    }
    overlays.push(failure ? prior! : overlay);
    indices.push(index);
  }
  if (!failures.size) return { input: next, failures, diagnostics, indices };
  const same = overlays.length === (previous?.overlays?.length ?? 0)
    && overlays.every((o, i) => o === previous?.overlays?.[i]);
  return {
    input: { ...next, overlays: same ? previous?.overlays : overlays.length ? overlays : undefined },
    failures, diagnostics, indices,
  };
}
