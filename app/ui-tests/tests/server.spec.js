// The test server hands out app/ui/dist and nothing beside it.
import { test, expect } from '@playwright/test';
import { join } from 'node:path';
import { servedFile } from '../support/fixtures.js';

const root = join('/srv', 'dist');

test('the test server serves files inside dist only', () => {
  expect(servedFile(root, '/')).toBe(join(root, 'index.html'));
  expect(servedFile(root, '/assets/app.js')).toBe(join(root, 'assets', 'app.js'));
  expect(servedFile(root, '/../dist-secret/key')).toBeNull();
  expect(servedFile(root, '/%2e%2e/dist-secret/key')).toBeNull();
  expect(servedFile(root, '/..%2fdist2/x')).toBeNull();
  expect(servedFile(root, '/%2e%2e/%2e%2e/etc/passwd')).toBeNull();
});
