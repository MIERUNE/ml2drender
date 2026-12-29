// Shared by the offline WASM comparison and benchmarks.
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import type {FeatureState, RenderOptions, View} from '../packages/ml2drender/src/index.ts';

const worldPrefix = 'http://localhost:2901/';
export function worldTile(root: string, url: string): Response | undefined {
  if (!url.startsWith(worldPrefix)) return;
  const path = url.slice(worldPrefix.length);
  if (!/^[a-z]+\/\d+-\d+-\d+\.mvt$/.test(path)) throw new Error('Unexpected fixture URL: ' + url);
  // Missing real-world tiles are setup errors, not intentional 404 responses.
  return new Response(readFileSync(join(root, 'real-world', path)));
}

type Frame = {view: View; options: RenderOptions};
const passive = new Set(['wait', 'idle', 'sleep', 'redraw']);

// Read GL JS style.json and replay untimed camera and state changes at draw boundaries.
// Keep the previous static comparison for fixtures with only passive operations.
export function renderFixture(root: string, path: string) {
  let style = JSON.parse(readFileSync(path, 'utf8'));
  const test = style.metadata?.test ?? {};
  const ops = test.operations ?? [];
  if (style.pitch) return;
  const view: View = {
    center: style.center ?? [0, 0], zoom: style.zoom ?? 0, bearing: style.bearing ?? 0,
    width: test.width ?? 512, height: test.height ?? 512, pixelRatio: test.pixelRatio ?? 1,
  };
  if (ops.every(([op]: [string]) => passive.has(op))) return {style, frames: [{view, options: {}}]};
  if (test.fadeDuration || test.debug || test.collisionDebug || style.roll) return;
  const frames: Frame[] = [];
  const options: RenderOptions = {};
  const features: FeatureState[] = [];
  for (const [index, operation] of ops.entries()) {
    const [op, value, arg] = operation;
    switch (op) {
      case 'setStyle':
        if (index || operation.length !== 2 || typeof value !== 'string' ||
            !/^local:\/\/styles\/[\w-]+\.json$/.test(value) ||
            Object.keys(style).some(k => !['version', 'metadata', 'sources', 'layers'].includes(k)) ||
            style.layers.length || Object.keys(style.sources).length) return;
        style = JSON.parse(readFileSync(join(root, 'assets', value.slice('local://'.length)), 'utf8'));
        break;
      case 'setCenter':
      case 'setZoom':
      case 'setBearing':
        if (arg != null || operation.length > 3) return;
        if (op === 'setCenter' ? !Array.isArray(value) || value.length !== 2 || !value.every(Number.isFinite)
          : !Number.isFinite(value)) throw new Error('Invalid camera operation in ' + path);
        if (op === 'setCenter') view.center = value;
        else if (op === 'setZoom') view.zoom = value;
        else view.bearing = value;
        break;
      case 'setGlobalStateProperty':
        options.globalState = {...options.globalState, [value]: arg};
        if (arg === null) delete options.globalState[value];
        break;
      case 'setFeatureState':
      case 'removeFeatureState': {
        const matches = (f: FeatureState) => f.source === value.source &&
          (op === 'removeFeatureState' && value.sourceLayer === undefined || f.sourceLayer === value.sourceLayer) &&
          (value.id === undefined || String(f.id) === String(value.id));
        if (op === 'setFeatureState') {
          if (value.id == null) return;
          const feature = features.find(matches);
          if (feature) feature.state = {...feature.state, ...arg};
          else features.push({...value, state: {...arg}});
        } else {
          for (let i = features.length - 1; i >= 0; i--) {
            if (!matches(features[i])) continue;
            if (arg == null) features.splice(i, 1);
            else delete features[i].state[arg];
          }
        }
        options.featureState = features;
        break;
      }
      case 'wait':
        if (operation.length !== 1) return;
        frames.push(structuredClone({view, options}));
        break;
      default:
        return;
    }
  }
  if (ops.at(-1)[0] !== 'wait') frames.push({view, options});
  return {style, frames};
}
