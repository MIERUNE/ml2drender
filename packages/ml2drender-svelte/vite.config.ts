import { svelte } from '@sveltejs/vite-plugin-svelte';
import { defineConfig } from 'vite';

// For the tests.
export default defineConfig({ plugins: [svelte()] });
