import { defineConfig, devices } from '@playwright/test';

// One test at a time: every test starts its own demo app, whose GnuPG homes are per process.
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
    // No DOM snapshots: they copy every resource into the trace, the 200 MB debug wasm too,
    // through WebKit's protocol pipe (slow, and under load a corrupt message fails the test).
    trace: { mode: 'retain-on-failure', snapshots: false, screenshots: true, sources: true },
    screenshot: 'only-on-failure',
    colorScheme: 'light',
    // With the fixtures' fixed `now`: the same days and hours wherever the tests run.
    timezoneId: 'Europe/Berlin',
  },
  projects: [
    { name: 'webkit', use: { ...devices['Desktop Safari'], viewport: { width: 1280, height: 800 } } },
  ],
});
