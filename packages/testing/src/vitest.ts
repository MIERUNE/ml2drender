// Vitest browser mode: add '@ml2d/testing/vitest' to `test.setupFiles`. For other options, call
// `install` in a setup file of your own.
import wasm from '@ml2d/render/renderer.wasm?url';
import { install } from './install.ts';

install({ wasm });
