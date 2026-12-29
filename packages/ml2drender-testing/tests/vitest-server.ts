import type { TestProject } from 'vitest/node';
import { serve } from './server.ts';

declare module 'vitest' {
  interface ProvidedContext { origin: string }
}

const PORT = 4176;

export default async function setup(project: TestProject) {
  project.provide('origin', `http://127.0.0.1:${PORT}`);
  return serve(PORT);
}
