// Vitest browser mode: add '@ml2drender/testing/vitest' to `test.setupFiles`. For other options, call
// `install` in a setup file of your own.
import wasm from '@ml2drender/wasm/renderer.wasm?url';
import { install } from './install.ts';

install({ wasm });
