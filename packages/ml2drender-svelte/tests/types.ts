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
  crs: 'none' | 'ortho';
  overlays: HarnessOverlay[];
  dot: boolean;
  locked: boolean;
  still: boolean;
  /** Leave the session and its outcomes to the defaults. */
  plain: boolean;
  webgpu?: 'main' | 'worker';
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
  /** Show a deep `$state` style with a FeatureSet of `count` points around one at the center. */
  useFeatureSet(count: number): void;
  /** Move the center point to `lng` by assigning the new data in place. */
  moveSite(lng: number): void;
  /** Return to the set before the last move. */
  undoSite(): void;
  /** How often anything has read all the features. */
  featureReads(): number;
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
