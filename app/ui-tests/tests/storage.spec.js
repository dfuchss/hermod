// Flow: download options and local storage. Work downloads headers only and leaves Receipts
// out (saved to the accounts file); Free space drops the body of the large attachment mail
// after showing what it frees; the local search no longer finds its text, the search on the
// server does, and opening it fetches the body again. Receipts is greyed and synced on demand.
// Moving the mail data: the demo answers the folder dialog with a new folder of its own.
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, mailbox, messageList, openMessage, reader, row, toast, waitForInbox } from '../support/ui.js';

/** The demo's accounts file, or '' before it is written. */
function accountsFile(testInfo) {
  try {
    return readFileSync(join(outputDir, 'run', testInfo.testId, 'hermod-demo', 'accounts.toml'), 'utf8');
  } catch {
    return '';
  }
}

test('download options, free space and search on the server', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Storage' }).click();
  await expect(settings.getByRole('heading', { level: 2, name: 'Storage' })).toBeVisible();
  await expect(settings.getByRole('table').getByRole('rowheader', { name: 'Work' })).toBeVisible();

  // Headers only, and Receipts left out: saved for the account at once.
  const headers = settings.getByRole('button', { name: 'Headers only' });
  await headers.click();
  await expect(headers).toHaveAttribute('aria-pressed', 'true');
  await expect(settings.getByRole('combobox', { name: 'Whole if younger than' })).toBeHidden();
  const receiptsSync = settings.getByRole('checkbox', { name: 'Sync Receipts' });
  await receiptsSync.uncheck();
  await expect(receiptsSync).not.toBeChecked();
  await expect(settings.getByRole('checkbox', { name: 'Sync Inbox' })).toBeDisabled();
  // Each click saves on its own, so wait for the last one: the first save alone has no Receipts yet.
  await expect
    .poll(() => accountsFile(testInfo))
    .toMatch(/\[\[download\.folder\]\]\s*name = "Receipts"\s*sync = false/);
  const saved = accountsFile(testInfo);
  expect(saved).toContain('bodies = "headers"');
  expect(saved).toContain('[[download]]');
  await shoot(page, 'settings-storage');

  // Free space: nothing a year old; then everything of 1 MB or more, shown before it is done.
  const check = settings.getByRole('button', { name: 'Show what it frees' });
  await check.click();
  await expect(settings.getByText('Nothing to free with these limits')).toBeVisible();
  await settings.getByRole('combobox', { name: 'Older than' }).selectOption({ label: 'Any age' });
  await settings.getByRole('combobox', { name: 'Or larger than' }).selectOption({ label: '1 MB' });
  await check.click();
  const confirm = dialog(page);
  await expect(confirm.getByRole('heading', { name: 'Free space for Work?' })).toBeVisible();
  await expect(confirm.getByText(/^Frees about [\d.]+ MB from 1 message$/)).toBeVisible();
  await shoot(page, 'settings-free-space');
  await confirm.getByRole('button', { name: 'Free space', exact: true }).click();
  await expect(toast(page, /Freed [\d.]+ MB from 1 message/)).toBeVisible();
  await expect(confirm).toBeHidden();
  await settings.getByRole('button', { name: 'Close settings' }).click();

  // Receipts is greyed; opening it syncs it once.
  const receipts = mailbox(page, 'Work', 'Receipts');
  await expect(receipts).toHaveClass(/unsynced/);
  await receipts.click();
  await expect.poll(() => app.bridge.callsOf('sync_folder').length).toBe(1);

  // The dropped body is no longer searched here, but on the server.
  const search = page.getByRole('searchbox', { name: 'Search mail' });
  await search.fill('widths');
  await search.press('Enter');
  await expect(page.getByRole('button', { name: 'On the server' })).toBeVisible();
  await expect(row(page, /revised floor plan/)).toHaveCount(0);
  await page.getByRole('button', { name: 'On the server' }).click();
  await expect(row(page, /revised floor plan/)).toBeVisible();
  // One message row (the stacked layout's column header row is not one).
  await expect(messageList(page).getByRole('row').filter({ hasNot: page.getByRole('columnheader') })).toHaveCount(1);
  await shoot(page, 'search-on-server');

  // Opened, the body comes back from the server.
  await openMessage(page, /revised floor plan/);
  await expect(reader(page)).toContainText('fire escape widths');
  await expect(reader(page)).toContainText('Atlas-floor-plan-rev4.pdf');
});

test('the mail data moves to another folder, the old copy stays', async ({ app }, testInfo) => {
  const page = app.main;
  const demo = join(outputDir, 'run', testInfo.testId, 'hermod-demo');
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Storage' }).click();
  await expect(settings.getByText(/hermod-demo[\\/]data$/)).toBeVisible();
  await expect(settings.getByRole('button', { name: 'Reset to default location' })).toHaveCount(0);
  await expect(settings.getByRole('button', { name: 'Show in', exact: false })).toBeVisible();

  // The chosen folder, what the copy needs and the free space, before anything happens.
  await settings.getByRole('button', { name: 'Move…' }).click();
  const confirm = dialog(page);
  await expect(confirm.getByRole('heading', { name: 'Move mail data here?' })).toBeVisible();
  await expect(confirm.getByText(/Hermod data$/)).toBeVisible();
  await expect(confirm.getByText(/^Needs about [\d.]+ \S+; [\d.]+ \S+ are free there\.$/)).toBeVisible();
  await shoot(page, 'settings-move-data');
  await confirm.getByRole('button', { name: 'Cancel' }).click();
  await expect(confirm).toBeHidden();
  expect(existsSync(join(demo, 'storage.toml'))).toBe(false);

  // Moved: copied and checked, then named in the location file; the old copy is kept.
  await settings.getByRole('button', { name: 'Move…' }).click();
  await confirm.getByRole('button', { name: 'Move', exact: true }).click();
  await expect(confirm.getByRole('heading', { name: 'Mail data moved' })).toBeVisible();
  await expect(confirm.getByText('Hermod uses the new folder from its next start.')).toBeVisible();
  const location = readFileSync(join(demo, 'storage.toml'), 'utf8');
  expect(location).toMatch(/^data_dir = ["'].*Hermod data["']$/m);
  expect(location).toMatch(/^previous = ["'].*hermod-demo[\\/]+data["']$/m);
  expect(existsSync(join(demo, 'files', 'Hermod data', 'index.sqlite'))).toBe(true);
  expect(existsSync(join(demo, 'files', 'Hermod data', '.hermod-unfinished'))).toBe(false);
  expect(existsSync(join(demo, 'data', 'index.sqlite'))).toBe(true);
  await confirm.getByRole('button', { name: 'OK' }).click();
  await expect(settings.getByText(/^Hermod uses .*Hermod data from its next start\.$/)).toBeVisible();
  await expect(settings.getByRole('button', { name: 'Move…' })).toBeDisabled();

  // The old copy is still the one in use until the restart: removing it is refused.
  await settings.getByRole('button', { name: 'Remove old copy' }).click();
  await expect(confirm.getByRole('heading', { name: 'Remove the old copy?' })).toBeVisible();
  await confirm.getByRole('button', { name: 'Remove', exact: true }).click();
  await expect(toast(page, /uses this folder now/)).toBeVisible();
  expect(existsSync(join(demo, 'data', 'index.sqlite'))).toBe(true);
});

test('compact database reports the size before and after', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Storage' }).click();
  await expect(settings.getByText(/^Index: /)).toBeVisible();
  const compact = settings.getByRole('button', { name: 'Compact database' });
  await compact.click();
  await expect(settings.getByText(/^Compacted: .+ \u2192 .+/)).toBeVisible();
  await expect(compact).toBeEnabled();
});
