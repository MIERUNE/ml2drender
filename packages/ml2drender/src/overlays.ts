import {
  type FeatureState, type StyleSpecification, type StyleValidator,
  validateState,
} from './api.ts';
import type { MapSnapshot, RevisionToken, SessionDiagnostic } from './session.ts';
import { capture, indexedDiff, stringifyCapturedStyle } from './snapshot.ts';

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
  /** Base style source IDs that layers in this overlay may read from.
   * Local sources in `style.sources` cannot share an ID with `baseSources`.
   * Layers referencing a declared base source suspend with a diagnostic while the base lacks it. */
  baseSources?: readonly string[];
  /** Named drawing slot resolved through `MapSnapshot.slots`. Cannot be combined with `beforeId`.
   * Appends while the slot or its target base layer is absent. */
  slot?: string;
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
// stays in the same scope and source binding. A change to one fragment must not rename the others again.
const renamed = new WeakMap<object, { scope: string; baseSource: boolean; value: object }>();

function scoped<T extends object>(
  original: T,
  scope: string,
  rename: (original: T, scope: string, baseSource: boolean) => T,
  baseSource = false,
): T {
  // Leave a malformed declaration for the validator.
  if (!original || typeof original !== 'object') return original;
  const known = renamed.get(original);
  if (known?.scope === scope && known.baseSource === baseSource) return known.value as T;
  const value = rename(original, scope, baseSource);
  renamed.set(original, { scope, baseSource, value });
  return value;
}

function renameLayer(layer: Layer, scope: string, baseSource = false): Layer {
  const mapped: Record<string, unknown> = { ...layer, id: name(scope, layer.id) };
  for (const key of ['source', 'ref'] as const) {
    const id = mapped[key];
    if (typeof id === 'string') mapped[key] = key === 'source' && baseSource ? name('', id) : name(scope, id);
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
  'background', 'fill', 'fill-extrusion', 'line', 'circle', 'symbol', 'raster', 'heatmap', 'hillshade', 'color-relief',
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

function validateSlots(slots: MapSnapshot['slots']): MapSnapshot['slots'] {
  if (slots === undefined) return undefined;
  if (!slots || typeof slots !== 'object' || Array.isArray(slots)) {
    throw new OverlayError('slots', 'Expected a record of named slot targets');
  }
  for (const [slotName, target] of Object.entries(slots)) {
    if (!slotName) throw new OverlayError('slots', 'Expected nonempty slot names');
    if (typeof target === 'string') {
      if (!target) throw new OverlayError(`slots.${slotName}`, 'Expected a nonempty base layer ID');
    } else if (Array.isArray(target)) {
      if (!target.length || target.some(id => typeof id !== 'string' || !id)) {
        throw new OverlayError(`slots.${slotName}`, 'Expected a nonempty list of base layer IDs');
      }
    } else {
      throw new OverlayError(`slots.${slotName}`, 'Expected a base layer ID or list of candidate IDs');
    }
  }
  return slots;
}

function resolveAnchor(
  overlay: MapOverlay,
  path: string,
  anchors: ReadonlySet<string>,
  slots: MapSnapshot['slots'],
): string | undefined {
  const { slot, beforeId } = overlay;
  if (beforeId !== undefined && typeof beforeId !== 'string') {
    throw new OverlayError(path + '.beforeId', 'Expected a base layer ID');
  }
  if (slot !== undefined) {
    if (typeof slot !== 'string' || !slot) {
      throw new OverlayError(path + '.slot', 'Expected a nonempty slot name');
    }
    if (beforeId !== undefined) {
      throw new OverlayError(path + '.slot', 'Specify either slot or beforeId, not both');
    }
    const target = slots && Object.hasOwn(slots, slot) ? slots[slot] : undefined;
    if (typeof target === 'string') return anchors.has(target) ? target : undefined;
    if (Array.isArray(target)) return target.find(id => anchors.has(id));
    return undefined;
  }
  return beforeId !== undefined && anchors.has(beforeId) ? beforeId : undefined;
}

function readBaseSources(
  overlay: MapOverlay,
  path: string,
  localSources: StyleSpecification['sources'],
): Set<string> | undefined {
  const { baseSources, scope } = overlay;
  if (baseSources === undefined) return undefined;
  if (!Array.isArray(baseSources)) {
    throw new OverlayError(path + '.baseSources', 'Expected an array of base source IDs');
  }
  const set = new Set<string>();
  for (const id of baseSources) {
    if (typeof id !== 'string' || !id || set.has(id)) {
      throw new OverlayError(path + '.baseSources', 'Expected unique, nonempty base source IDs');
    }
    if (Object.hasOwn(localSources, id)) {
      throw new OverlayError(path + '.baseSources', `Base source "${id}" conflicts with a local source in scope "${scope}"`);
    }
    set.add(id);
  }
  return set.size ? set : undefined;
}

function checkShape(overlay: MapOverlay, path: string, anchors: ReadonlySet<string>, slots: MapSnapshot['slots']) {
  const { style } = overlay;
  if (!style || !Array.isArray(style.layers) || !style.sources || typeof style.sources !== 'object' || Array.isArray(style.sources)) {
    throw new OverlayError(path + '.style', 'Expected sources and a layers array');
  }
  return {
    anchor: resolveAnchor(overlay, path, anchors, slots),
    borrowed: readBaseSources(overlay, path, style.sources),
  };
}

export function composeStyle(input: MapSnapshot, previous?: StyleSpecification) {
  const { style: base, overlays } = input;
  const slots = validateSlots(input.slots);
  const diagnostics: SessionDiagnostic[] = [];
  unsupportedDiagnostics(base, 'style', diagnostics);
  if (!overlays?.length) return { style: base, diagnostics: Object.freeze(diagnostics) };
  const sources: StyleSpecification['sources'] = Object.create(null);
  const state: NonNullable<StyleSpecification['state']> = Object.create(null);
  append(sources, '', base.sources);
  append(state, '', base.state);
  const anchors = new Set(base.layers.map(layer => layer.id));
  const groups = new Map<string | undefined, { layer: Layer; scope: string; baseSource: boolean }[]>();
  const scopes = new Set<string>();
  for (const [index, overlay] of overlays.entries()) {
    const path = `overlays[${index}]`;
    if (!overlay || typeof overlay.scope !== 'string' || !overlay.scope || scopes.has(overlay.scope)) {
      throw new OverlayError(path + '.scope', 'Expected a unique, nonempty overlay scope');
    }
    const { scope, style } = overlay;
    scopes.add(scope);
    const { anchor, borrowed } = checkShape(overlay, path, anchors, slots);
    unsupportedDiagnostics(style, `${path}.style`, diagnostics);
    append(sources, scope, style.sources);
    append(state, scope, style.state);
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
      let baseSource = false;
      if (parent && parent.type !== 'background' && 'source' in parent && typeof parent.source === 'string') {
        if (borrowed?.has(parent.source)) {
          baseSource = parent === layer;
          if (!base.sources || !Object.hasOwn(base.sources, parent.source)) {
            diagnostics.push(Object.freeze({
              path: `${path}.style.layers[${i}].${parent === layer ? 'source' : 'ref'}`,
              message: `Layer "${layer.id}" is waiting for base source "${parent.source}" in scope "${scope}"`,
              code: 'missing-source' as const,
            }));
            continue;
          }
        } else if (!Object.hasOwn(style.sources, parent.source)) {
          diagnostics.push(Object.freeze({
            path: `${path}.style.layers[${i}].${parent === layer ? 'source' : 'ref'}`,
            message: `Layer "${layer.id}" is waiting for source "${parent.source}" in scope "${scope}"`,
            code: 'missing-source' as const,
          }));
          continue;
        }
      }
      group.push({ layer, scope, baseSource });
    }
  }

  const layers: Layer[] = [];
  let byId: Map<string, Layer> | undefined;
  function insert(anchor?: string) {
    for (const { layer: original, scope, baseSource } of groups.get(anchor) ?? []) {
      const layer = scoped(original, scope, renameLayer, baseSource);
      let old = previous?.layers[layers.length];
      if (previous && old?.id !== layer.id) {
        byId ??= new Map(previous.layers.map(l => [l.id, l]));
        old = byId.get(layer.id);
      }
      // Share the parts that did not change, so that the planner can skip them.
      const shared = old?.id === layer.id ? capture(layer, old) as Layer : layer;
      if (shared !== layer) renamed.set(original, { scope, baseSource, value: shared });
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
  previous?: { input: MapSnapshot; entries: readonly FeatureState[] },
) {
  if (!input.overlays?.length) return input;
  const globalState: Record<string, unknown> | undefined = parts.global ? Object.create(null) : undefined;
  const featureState: FeatureState[] | undefined = parts.feature ? [] : undefined;
  // The prior selection is flat. Earlier fragments may have gained or lost entries.
  let oldOffset = 0;
  function add(scope: string, fragment: MapSnapshot | MapOverlay, before?: MapSnapshot | MapOverlay) {
    if (globalState && featureState) {
      validateState(fragment);
    } else if (globalState) {
      validateState({ globalState: fragment.globalState });
    } else if (featureState) {
      validateState({ featureState: fragment.featureState });
    }
    if (globalState) append(globalState, scope, fragment.globalState);
    if (featureState) {
      const entries = fragment.featureState ?? [];
      const old = before?.featureState;
      for (let i = 0; i < entries.length; i++) {
        const entry = entries[i];
        if (previous && old?.[i] === entry) {
          featureState.push(previous.entries[oldOffset + i]);
        } else {
          featureState.push(scope || entry.source.startsWith('@') ? scoped(entry, scope, renameSource) : entry);
        }
      }
      oldOffset += old?.length ?? 0;
    }
  }
  add('', input, previous?.input);
  for (const [index, overlay] of input.overlays.entries()) {
    try {
      add(overlay.scope, overlay, previous?.input.overlays?.[index]);
    } catch (error) {
      throw new OverlayError(`overlays[${index}]`, (error as Error).message);
    }
  }
  return { globalState, featureState };
}

// Inline data can be large. Leave out what a published revision already checked.
function checkable(style: StyleSpecification, previous?: Pick<StyleSpecification, 'sources'>): string {
  const checked = new Set<unknown>(Object.values(previous?.sources ?? {}));
  const sources = style.sources && Object.fromEntries(Object.entries(style.sources).map(([id, source]) => {
    if (source?.type === 'geojson' && typeof source.data === 'object') {
      // The validator checks each feature independently. Keep all source options
      // and send every new or changed row, including malformed geometry.
      const old = previous?.sources?.[id];
      const features = checked.has(source) ? []
        : old?.type === 'geojson' && typeof old.data === 'object' ? indexedDiff(old.data, source.data)?.upsert : undefined;
      if (features) return [id, { ...source, data: { type: 'FeatureCollection', features } }];
    }
    return [id, source];
  }));
  return stringifyCapturedStyle({ ...style, sources });
}

/** Check the base in its own namespace, so that a diagnostic names the caller's IDs. */
export function validateBase(backend: StyleValidator, style: StyleSpecification, previous?: StyleSpecification) {
  backend.validateStyle(checkable(style, previous));
}

function checkStyle(
  backend: StyleValidator,
  overlay: MapOverlay,
  baseSources: StyleSpecification['sources'],
  old?: MapOverlay['style'],
) {
  const { sources, layers, state } = overlay.style;
  let mergedSources = sources;
  if (overlay.baseSources?.length) {
    mergedSources = Object.assign(Object.create(null), sources);
    for (const id of overlay.baseSources) {
      if (Object.hasOwn(baseSources, id)) {
        const src = baseSources[id];
        // Base sources are validated separately by validateBase; strip inline GeoJSON data.
        mergedSources[id] = src.type === 'geojson' && typeof src.data !== 'string'
          ? { ...src, data: { type: 'FeatureCollection', features: [] } } : src;
      }
    }
  }
  backend.validateOverlay(checkable({ version: 8, sources: mergedSources, layers, state }, old));
}

function sameBorrowedSources(
  overlay: MapOverlay,
  old: MapOverlay | undefined,
  baseSources: StyleSpecification['sources'],
  prevBaseSources: StyleSpecification['sources'],
): boolean {
  const borrowed = overlay.baseSources;
  return (!borrowed?.length && !old?.baseSources?.length)
    || (old?.baseSources === borrowed && borrowed!.every(id =>
      (Object.hasOwn(baseSources, id) ? baseSources[id] : undefined)
      === (Object.hasOwn(prevBaseSources, id) ? prevBaseSources[id] : undefined)));
}

// The ordinary renderer accepts lenient full styles. Check overlay declarations
// separately before a replacement, or when an inactive layer evades edit validation.
export function validateOverlays(backend: StyleValidator, next: MapSnapshot, previous?: MapSnapshot) {
  const checked = new Map(previous?.overlays?.map(overlay => [overlay.scope, overlay]));
  const baseSources = next.style.sources ?? {};
  const prevBaseSources = previous?.style.sources ?? {};
  for (const [index, overlay] of (next.overlays ?? []).entries()) {
    const old = checked.get(overlay.scope);
    if (old && old.style === overlay.style && sameBorrowedSources(overlay, old, baseSources, prevBaseSources)) continue;
    try {
      checkStyle(backend, overlay, baseSources, old?.style);
    } catch (error) {
      throw new OverlayError(`overlays[${index}].style`, (error as Error).message);
    }
  }
}

/** An overlay that failed in the latest submission. Kept apart from the applied declaration. */
export interface FailedOverlay {
  overlay: MapOverlay;
  /** Why the backend refused its style, with the base sources seen by that check. */
  style?: { error: Error; baseSources: StyleSpecification['sources'] };
}

/** Resolve each scope against the last applied declaration before composing a single edit batch.
 * `failed` holds the invalid overlays of the latest submission. Checking a style can be slow, so
 * an unchanged one keeps its verdict. */
export function recoverOverlays(
  backend: StyleValidator, next: MapSnapshot, previous?: MapSnapshot, failed?: ReadonlyMap<string, FailedOverlay>,
) {
  const slots = validateSlots(next.slots);
  const anchors = new Set(next.style.layers.map(layer => layer.id));
  const baseSources = next.style.sources ?? {};
  const prevBaseSources = previous?.style.sources ?? {};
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
    const sameBorrowed = sameBorrowedSources(overlay, prior, baseSources, prevBaseSources);
    const known = failed?.get(scope);
    let field = path;
    try {
      if (overlay !== prior || !sameBorrowed) {
        checkShape(overlay, path, anchors, slots);
        validateState(overlay);
        if (overlay.style !== prior?.style || !sameBorrowed) {
          field += '.style';
          if (known?.style && known.overlay.style === overlay.style
            && sameBorrowedSources(overlay, known.overlay, baseSources, known.style.baseSources)) throw known.style.error;
          checkStyle(backend, overlay, baseSources, prior?.style);
        }
      }
      overlays.push(overlay);
    } catch (error) {
      // Only declaration errors can be attributed to this scope. A backend failure
      // (e.g. a trap) must reject the request, even if it happened during validation.
      if (!(error instanceof Error)) throw error;
      if (field !== path && !error.message.startsWith('style error:')) throw error;
      // A valid fallback can become invalid when the base switches source types.
      // Check the fallback's own bindings, which may differ from the new ones.
      let retainable = prior;
      if (prior && !sameBorrowedSources(prior, prior, baseSources, prevBaseSources)) {
        if (overlay === prior) {
          retainable = undefined;
        } else {
          try {
            checkStyle(backend, prior, baseSources, prior.style);
          } catch (fallbackError) {
            if (!(fallbackError instanceof Error) || !fallbackError.message.startsWith('style error:')) throw fallbackError;
            retainable = undefined;
          }
        }
      }
      failures.set(scope, { overlay, style: field === path ? undefined : { error, baseSources } });
      diagnostics.push(Object.freeze({
        code: 'invalid', scope, path: error instanceof OverlayError ? error.path : field,
        message: error.message, recovery: retainable ? 'retained' : 'omitted',
      }));
      if (!retainable) continue;
      overlays.push(retainable);
    }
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
