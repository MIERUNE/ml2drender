import { defineConfig } from '@playwright/test';

const PORT = Number(process.env.PORT ?? 4175);

export default defineConfig({
  testDir: 'tests',
  testMatch: '*.spec.ts',
  outputDir: 'test-results',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  reporter: process.env.CI ? [['list'], ['html', { open: 'never' }]] : 'list',
  use: {
    baseURL: `http://127.0.0.1:${PORT}`,
    // Compare with software WebGL everywhere, not with a developer's GPU.
    launchOptions: { executablePath: process.env.CHROMIUM_PATH, args: ['--use-angle=swiftshader', '--enable-unsafe-swiftshader'] },
  },
  webServer: { command: `node tests/server.ts ${PORT}`, url: `http://127.0.0.1:${PORT}/app.html` },
});
