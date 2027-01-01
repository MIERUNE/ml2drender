// Edit a renderer's backend as a session does, to test edits apart from a session's own choice between an edit,
// a new style and a new backend.
import { type LayerEdit, prepareStyle, serializeStylePatch, type StyleSpecification } from '../src/api.ts';
import type { MapRenderer } from '../src/index.ts';
import type { WasmBackend } from '../src/wasm-backend.ts';
import type { ContinuousRenderer } from '../internal/continuous.ts';

export type { LayerEdit };
type Renderer = MapRenderer | ContinuousRenderer;

const backendOf = (renderer: Renderer) => (renderer as unknown as { backend: WasmBackend }).backend;

/** Replace the style, keeping compatible tiles, sprites and glyphs. */
export async function setStyle(renderer: Renderer, style: StyleSpecification): Promise<void> {
  const backend = backendOf(renderer);
  backend.setStyle(...prepareStyle(style, backend.sourceFilters));
}

/** Apply layer edits atomically. */
export async function editLayers(renderer: Renderer, edits: readonly LayerEdit[]): Promise<void> {
  const backend = backendOf(renderer);
  const patch = serializeStylePatch(edits, backend.snapshot.revision);
  backend.editLayers(patch, JSON.parse(patch).edits);
}

/** `null` restores the default. */
export const setPaintProperty = (renderer: Renderer, id: string, property: string, value: unknown) =>
  editLayers(renderer, [{ type: 'paint', id, property, value }]);

/** `null` restores the default. */
export const setLayoutProperty = (renderer: Renderer, id: string, property: string, value: unknown) =>
  editLayers(renderer, [{ type: 'layout', id, property, value }]);

/** `null` removes the filter. */
export const setFilter = (renderer: Renderer, id: string, filter: unknown) =>
  editLayers(renderer, [{ type: 'filter', id, filter }]);

/** `null` removes that bound. */
export const setLayerZoomRange = (renderer: Renderer, id: string, min: number | null, max: number | null) =>
  editLayers(renderer, [{ type: 'zoom-range', id, min, max }]);
