// The documentation's screenshots (scripts/screenshots.sh): the same browser and demo app as
// the UI tests, but only the specs in screenshots/, never part of a normal test run.
import { defineConfig } from '@playwright/test';
import base from './playwright.config.js';

export default defineConfig({
  ...base,
  testDir: 'screenshots',
  outputDir: 'output/screenshot-results',
  reporter: [['list']],
});
