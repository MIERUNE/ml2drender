import type { SubmitOutcome } from '@ml2drender/wasm';
import type { Camera } from '../src/index.ts';

export interface HarnessOverlay {
  id: string;
  color?: string;
  order?: number;
  slot?: string;
}

export interface HarnessState {
  mounted: boolean;
  base: 'white' | 'black';
  globe: boolean;
  overlays: HarnessOverlay[];
  dot: boolean;
  locked: boolean;
  still: boolean;
  /** Leave the session and its outcomes to the defaults. */
  plain: boolean;
  retain: boolean;
  markerLng: number;
}

export interface HarnessStats {
  created: number;
  disposed: number;
  bystander: number;
  submitted: string[][];
  outcomes: SubmitOutcome[];
}

export interface HarnessApi {
  readonly stats: HarnessStats;
  camera(): Camera;
  set(next: Partial<HarnessState>): void;
  setView(next: Camera): void;
  useMutableStyle(color: string): void;
  mutateStyleColor(color: string): void;
  mutateCenterLng(lng: number): void;
  pixel(dx?: number, dy?: number, withAlpha?: boolean): string;
  hasMarker(): boolean;
  takesWheel(): boolean;
  wheel(...deltas: number[]): void;
  markerDrift(frames: number): Promise<{ drift: number; moved: number }>;
}

declare global {
  interface Window {
    harness: HarnessApi;
  }
}
