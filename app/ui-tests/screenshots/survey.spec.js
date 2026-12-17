// A layout survey: every screen of the app at the usual window size and at a small one, in
// both themes, for reviewing spacing, widths and alignment (not part of a normal test run).
// Run with `scripts/screenshots.sh -g survey`; the images land in output/survey/ as
// <screen>-<width>x<height>-<light|dark>.png.
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, intro, mailbox, openMessage, reader, row, skipIntro, waitForInbox } from '../support/ui.js';

const DIR = join(outputDir, 'survey');
const MAIN_SIZES = [{ width: 1280, height: 800 }, { width: 900, height: 640 }];
// The compose window opens at 780×720 (its minimum is 560×460).
const COMPOSE_SIZES = [{ width: 780, height: 720 }, { width: 1280, height: 800 }, { width: 600, height: 560 }];

/** Saves `page` at its current size in both themes. */
async function shootBoth(page, name) {
  mkdirSync(DIR, { recursive: true });
  const { width, height } = page.viewportSize();
  for (const scheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: scheme });
    await page.waitForTimeout(200);
    await page.screenshot({ path: join(DIR, `${name}-${width}x${height}-${scheme}.png`), caret: 'initial' });
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

/**
 * Saves `page` at every size of `sizes`; `prepare` (optional) brings back what a resize
 * closes (a menu), `name` may be a function of nothing for late names.
 */
async function survey(page, name, { sizes = MAIN_SIZES, prepare } = {}) {
  for (const size of sizes) {
    await page.setViewportSize(size);
    await page.mouse.move(1, size.height - 1);
    if (prepare) await prepare();
    await page.waitForTimeout(150);
    await shootBoth(page, name);
  }
  await page.setViewportSize(sizes[0]);
}

async function openSettings(page, section) {
  if (!(await page.getByRole('region', { name: 'Settings' }).isVisible())) await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: section }).click();
  await expect(settings.getByRole('heading', { level: 2, name: section })).toBeVisible();
  return settings;
}

test('survey: mail', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await survey(page, 'inbox');
  await openMessage(page, /revised floor plan/);
  await survey(page, 'reader');
  await openMessage(page, /Encrypted: tender figures/);
  await expect(reader(page).getByText('Encrypted', { exact: false }).first()).toBeVisible({ timeout: 15_000 });
  await survey(page, 'reader-security');
  await openMessage(page, /Invitation: Atlas: client presentation/);
  await expect(reader(page).getByRole('button', { name: 'Accept' }).first()).toBeVisible({ timeout: 15_000 });
  await survey(page, 'reader-invitation');

  await mailbox(page, 'Personal', /^Inbox/).click();
  await openMessage(page, /Tidewater Dispatch/);
  await survey(page, 'reader-html-blocked');

  await mailbox(page, 'Work', /^Inbox/).click();
  await openMessage(page, /revised floor plan/);
  await page.keyboard.press('Shift+J');
  await page.keyboard.press('Shift+J');
  await survey(page, 'bulk');

  await page.keyboard.press('Escape');
  await openMessage(page, /revised floor plan/);
  const folderMenu = page.getByRole('menu', { name: 'Folder actions' });
  await survey(page, 'folder-menu', {
    prepare: async () => {
      if (await folderMenu.isVisible()) await page.keyboard.press('Escape');
      await mailbox(page, 'Work', 'Receipts').click({ button: 'right' });
      await expect(folderMenu).toBeVisible();
    },
  });
  await page.keyboard.press('Escape');

  const box = page.getByRole('combobox', { name: 'Search mail' });
  await box.fill('is:flagged from:mara');
  await box.press('Enter');
  await expect(page.getByRole('list', { name: 'Filters' }).getByRole('button', { name: /Remove filter/ }).first()).toBeVisible();
  await survey(page, 'search');
  await box.fill('');
  // The first Escape closes the suggestions of the empty box, the second leaves it.
  await box.press('Escape');
  await box.press('Escape');

  await page.keyboard.press('?');
  await expect(dialog(page)).toBeVisible();
  await survey(page, 'shortcuts');
  await page.keyboard.press('Escape');

  await page.evaluate(() => window.__hermodEmit('password-needed', 'Work'));
  await expect(dialog(page)).toBeVisible();
  await survey(page, 'password');
  await page.keyboard.press('Escape');

  await openMessage(page, /revised floor plan/);
  await page.keyboard.press('e');
  await expect(page.getByRole('button', { name: 'Undo' })).toBeVisible();
  await survey(page, 'toast');
});

test('survey: compose', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('c');
  const compose = await app.compose();
  const to = compose.getByRole('combobox', { name: 'To' });
  await expect(to).toBeVisible();
  await survey(compose, 'compose-empty', { sizes: COMPOSE_SIZES });
  await to.pressSequentially('farah');
  await compose.getByRole('listbox', { name: 'Suggested recipients' }).getByRole('option').first().waitFor();
  await shootBoth(compose, 'compose-autocomplete');
  await to.press('Enter');
  await to.pressSequentially('hana');
  await compose.getByRole('listbox', { name: 'Suggested recipients' }).getByRole('option').first().waitFor();
  await to.press('Enter');
  await compose.getByRole('textbox', { name: 'Subject' }).fill('Daylight figures for the north wing');
  await compose.getByRole('textbox', { name: 'Message (Markdown)' }).fill(
    'Hi Farah,\n\nthe **new figures** for the north wing:\n\n- level 2: 340 lx\n- level 3: 410 lx\n\nRobin\n',
  );
  const cc = compose.getByRole('button', { name: /^Cc/ });
  if (await cc.isVisible()) await cc.click();
  await survey(compose, 'compose-filled', { sizes: COMPOSE_SIZES });
  const from = compose.getByRole('combobox', { name: 'From' });
  await from.click();
  await expect(compose.getByRole('listbox', { name: 'From' })).toBeVisible();
  await shootBoth(compose, 'compose-from-picker');
  await compose.keyboard.press('Escape');
});

test('survey: settings', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  for (const section of ['General', 'Accounts', 'Identities', 'Signatures', 'Rules', 'Security', 'Remote images']) {
    await openSettings(page, section);
    await survey(page, `settings-${section.toLowerCase().replace(/[^a-z]+/g, '-')}`);
  }
  const settings = await openSettings(page, 'Accounts');
  await settings.locator('.account-row').filter({ hasText: 'Work' }).getByRole('button', { name: 'Edit' }).click();
  await expect(dialog(page)).toBeVisible();
  await survey(page, 'settings-account-edit');
  await dialog(page).getByRole('button', { name: 'Cancel' }).click();

  await openSettings(page, 'Rules');
  const add = settings.getByRole('button', { name: /Add rule|New rule/ }).first();
  if (await add.isVisible()) {
    await add.click();
    await expect(dialog(page)).toBeVisible();
    await survey(page, 'settings-rule-editor');
    await page.keyboard.press('Escape');
  }

  await openSettings(page, 'Security');
  const setUp = settings.getByRole('button', { name: /Set up|Change key|Choose key/ }).first();
  if (await setUp.isVisible()) {
    await setUp.click();
    await expect(dialog(page)).toBeVisible();
    await survey(page, 'settings-key-setup');
    await page.keyboard.press('Escape');
  }
});

test('survey: storage', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const settings = await openSettings(page, 'Storage');
  await expect(settings.getByRole('table').getByRole('rowheader', { name: 'Work' })).toBeVisible();
  await settings.getByRole('checkbox', { name: 'Sync Receipts' }).uncheck();
  await expect(settings.getByText('Not synced: fetched when opened')).toBeVisible();
  const top = () => settings.locator('.settings-content').evaluate((content) => { content.scrollTop = 0; });
  const scrollTo = (name) => () => settings.getByRole('heading', { level: 3, name }).evaluate((h) => h.scrollIntoView({ block: 'start' }));
  await survey(page, 'settings-storage', { prepare: top });
  await survey(page, 'settings-storage-folders', { prepare: scrollTo('Folders') });
  await survey(page, 'settings-storage-free-space', { prepare: scrollTo('Space on this computer') });
  await settings.getByRole('button', { name: 'Headers only' }).click();
  await expect(settings.getByRole('combobox', { name: 'Whole if younger than' })).toBeHidden();
  await survey(page, 'settings-storage-headers', { prepare: top });

  await settings.getByRole('combobox', { name: 'Older than' }).selectOption({ label: 'Any age' });
  await settings.getByRole('combobox', { name: 'Or larger than' }).selectOption({ label: '1 MB' });
  await settings.getByRole('button', { name: 'Show what it frees' }).click();
  await expect(dialog(page).getByRole('heading', { name: /Free space for/ })).toBeVisible();
  await survey(page, 'storage-free-space-dialog');
  await dialog(page).getByRole('button', { name: 'Cancel' }).click();
  await settings.getByRole('button', { name: 'Close settings' }).click();

  // The greyed folder and the search on the server.
  await expect(mailbox(page, 'Work', 'Receipts')).toHaveClass(/unsynced/);
  const box = page.getByRole('combobox', { name: 'Search mail' });
  await box.fill('widths');
  await box.press('Enter');
  await page.getByRole('button', { name: 'On the server' }).click();
  await expect(page.getByRole('button', { name: 'On the server' })).toHaveAttribute('aria-pressed', 'true');
  await expect(row(page, /revised floor plan/)).toBeVisible();
  await survey(page, 'search-on-server');
});

test('survey: import and export', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Work', 'Receipts').click({ button: 'right' });
  await page.getByRole('menu', { name: 'Folder actions' }).getByRole('menuitem', { name: 'Import mail…' }).click();
  await expect(dialog(page).getByRole('heading', { name: 'Import finished' })).toBeVisible();
  await survey(page, 'transfer-import-summary');
  await dialog(page).getByRole('button', { name: 'Close' }).click();

  await openSettings(page, 'Accounts');
  await page.getByRole('region', { name: 'Settings' }).getByRole('button', { name: 'Import settings…' }).click();
  await expect(dialog(page).getByRole('heading', { name: 'Import settings' })).toBeVisible();
  await survey(page, 'transfer-settings-preview');
  await dialog(page).getByRole('button', { name: 'Cancel' }).click();
});

test('survey: calendar and contacts', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  const calendar = page.getByRole('region', { name: 'Calendar' });
  const views = calendar.getByRole('group', { name: 'View' });
  await views.getByRole('button', { name: 'List' }).click();
  await expect(calendar.getByText('Team stand-up').first()).toBeVisible();
  await survey(page, 'calendar-list');
  await views.getByRole('button', { name: 'Week' }).click();
  await expect(calendar.locator('.week-column').nth(2)).toBeVisible();
  await survey(page, 'calendar-week');
  await calendar.locator('.week-column').nth(2).click({ position: { x: 40, y: 400 } });
  await expect(dialog(page).getByRole('textbox', { name: 'Title' })).toBeVisible();
  await survey(page, 'event-editor');
  await page.keyboard.press('Escape');
  await views.getByRole('button', { name: 'List' }).click();
  await calendar.getByText('Atlas weekly sync').first().click();
  await expect(dialog(page)).toBeVisible();
  await survey(page, 'event-invitation');
  await page.keyboard.press('Escape');

  await page.keyboard.press('Meta+3');
  const contacts = page.getByRole('region', { name: 'Contacts' });
  const list = contacts.getByRole('navigation', { name: 'Contact list' });
  await list.getByRole('button', { name: /Hana Sato/ }).click();
  await expect(contacts.getByRole('heading', { name: 'Hana Sato' })).toBeVisible();
  await survey(page, 'contacts');
  await contacts.getByRole('button', { name: 'Edit' }).click();
  await expect(contacts.getByRole('textbox', { name: 'Organization' })).toBeVisible();
  await survey(page, 'contact-editor');
});

test.describe('survey: add an account', () => {
  test.use({ view: 'discover' });

  test('discovery', async ({ app }) => {
    const page = app.main;
    const form = dialog(page);
    await expect(form).toBeVisible({ timeout: 30_000 });
    await expect(form.getByLabel('Server', { exact: true }).first()).toHaveValue(/fjordmail/, { timeout: 30_000 });
    await survey(page, 'add-account-found');
  });
});

test.describe('survey: first start', () => {
  test.use({ view: 'welcome' });

  test('welcome and the manual form', async ({ app }) => {
    const page = app.main;
    await expect(intro(page)).toBeVisible({ timeout: 30_000 });
    await survey(page, 'intro');
    await skipIntro(page);
    await expect(page.getByRole('heading', { name: 'Welcome to Hermod' })).toBeVisible();
    await survey(page, 'welcome');
    await page.getByRole('button', { name: /Add (an )?account/ }).first().click();
    const form = dialog(page);
    await expect(form).toBeVisible();
    await survey(page, 'add-account-email');
    await form.getByLabel('Email address').first().fill('robin@studio.example');
    await form.getByRole('button', { name: 'Enter settings manually' }).click();
    for (const [label, value] of [
      ['Account name', 'Studio'], ['Server', 'imap.studio.example'], ['User name', 'robin@studio.example'],
      ['Password', 'demo password'], ['Your name', 'Robin Vale'], ['SMTP server', 'smtp.studio.example'],
    ]) {
      const field = form.getByLabel(label, { exact: true }).first();
      if (!(await field.inputValue())) await field.fill(value);
    }
    await survey(page, 'add-account-manual');
    await form.getByRole('button', { name: 'Add account' }).click();
    await expect(form.getByRole('heading', { name: 'Your OpenPGP key' })).toBeVisible();
    await survey(page, 'add-account-key');
  });
});
