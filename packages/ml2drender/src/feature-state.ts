import type { CoreState, FeatureState } from './api.ts';
import { capture } from './snapshot.ts';

type Selection = CoreState['featureState'];
type Change = FeatureState | (Omit<FeatureState, 'state'> & { state: null });

// Once we have checked uniqueness, a toggle that preserves key order needs
// no new index. Only private, immutable snapshots enter this set.
const unique = new WeakSet<readonly FeatureState[]>();

function inOrder(before: readonly FeatureState[], after: readonly FeatureState[]) {
  const edits: Change[] = [];
  for (let i = 0; i < before.length; i++) {
    const a = before[i], b = after[i];
    if (a === b) continue;
    if (a.source !== b.source || a.sourceLayer !== b.sourceLayer || a.id !== b.id) return;
    if (a.state !== b.state) edits.push(b);
  }
  return edits;
}

// One entry replaces all properties for its (scoped source, source layer, ID).
// Full snapshots can merge duplicate entries in order. Leave that to Rust.
function changes(before: readonly FeatureState[], after: readonly FeatureState[]): Change[] | undefined {
  if (!before.length || !after.length) return;
  if (before.length === after.length && unique.has(before)) {
    const ordered = inOrder(before, after);
    if (ordered) {
      unique.add(after);
      return ordered.length < after.length ? ordered : undefined;
    }
  }
  type Group = Map<string, FeatureState | null>;
  const sources = new Map<string, Map<string | undefined, Group>>();
  function group({ source, sourceLayer }: FeatureState) {
    let layers = sources.get(source);
    if (!layers) sources.set(source, layers = new Map());
    let entries = layers.get(sourceLayer);
    if (!entries) layers.set(sourceLayer, entries = new Map());
    return entries;
  }

  for (const entry of before) {
    const entries = group(entry);
    const id = String(entry.id);
    if (entries.has(id)) return;
    entries.set(id, entry);
  }
  const edits: Change[] = [];
  for (const entry of after) {
    const entries = group(entry);
    const id = String(entry.id);
    const old = entries.get(id);
    if (old === null) return;
    entries.set(id, null);
    if (!old || capture(entry.state, old.state) !== old.state) edits.push(entry);
  }
  unique.add(after);
  for (const layers of sources.values()) {
    for (const entries of layers.values()) {
      for (const old of entries.values()) {
        if (old) edits.push({ source: old.source, sourceLayer: old.sourceLayer, id: old.id, state: null });
      }
    }
  }
  return edits.length < after.length ? edits : undefined;
}

// A physical core may have drawn an earlier submission or another, interleaved
// render. Its last successful transfer is the only valid base for the next one.
const applied = new WeakMap<object, { value: Selection; revision: number }>();

export function forgetFeatureState(core: object) {
  applied.delete(core);
}

export function syncFeatureState(core: object, value: Selection, send: (base: number, json: string) => number) {
  const last = applied.get(core);
  if (last?.value === value) return;
  if (last?.revision && Array.isArray(last.value) && Array.isArray(value)) {
    const edits = changes(last.value, value);
    if (edits) {
      const revision = edits.length ? send(last.revision, JSON.stringify(edits)) : last.revision;
      if (revision) {
        applied.set(core, { value, revision });
        return;
      }
    }
  }

  // A fresh handle, a stale base or an older binary needs a full snapshot.
  const json = typeof value === 'string' ? value : value?.length ? JSON.stringify(value) : '';
  const revision = send(0, json);
  applied.set(core, { value, revision });
}
