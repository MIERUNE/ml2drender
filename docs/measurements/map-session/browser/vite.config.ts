import { compile } from 'svelte/compiler';

export default {
  base: './',
  worker: { format: 'es' },
  plugins: [{
    name: 'svelte-probe',
    transform(code: string, filename: string) {
      if (filename.endsWith('.svelte')) return compile(code, { filename, css: 'injected' }).js.code;
    },
  }],
};
