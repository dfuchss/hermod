import { defineConfig, devices } from '@playwright/test';

// The demo app keeps its GnuPG homes at fixed paths, so the tests run one at a time.
export default defineConfig({
  testDir: 'tests',
  outputDir: 'output/results',
  workers: 1,
  fullyParallel: false,
  timeout: 90_000,
  expect: { timeout: 10_000 },
  reporter: [['list'], ['html', { outputFolder: 'output/report', open: 'never' }]],
  use: {
    viewport: { width: 1280, height: 800 },
    // A click that cannot happen (covered, disabled) fails with its reason, not the test timeout.
    actionTimeout: 15_000,
    // No transitions: a check right after a theme switch would see colours half-way.
    reducedMotion: 'reduce',
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    colorScheme: 'light',
  },
  projects: [
    { name: 'webkit', use: { ...devices['Desktop Safari'], viewport: { width: 1280, height: 800 } } },
  ],
});
