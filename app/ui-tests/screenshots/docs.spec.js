// The screenshots of the README and the wiki (docs/screenshots), taken from the demo app by
// scripts/screenshots.sh. Every name is saved in the light and the dark theme as
// output/docs-screenshots/<name>-<light|dark>.png; the script scales them into docs/.
import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, mailbox, openMessage, reader, skipIntro, waitForInbox } from '../support/ui.js';

const DIR = join(outputDir, 'docs-screenshots');

/**
 * Saves `page` in both themes, as the user's system setting would show it. The mouse first
 * moves to the window's bottom-left corner, which no control covers, so no hover state (the
 * message row's toolbar, a tooltip) shows; the text caret is hidden.
 */
async function capture(page, name) {
  mkdirSync(DIR, { recursive: true });
  const { height } = page.viewportSize() ?? { height: 800 };
  await page.mouse.move(1, height - 1);
  for (const scheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: scheme });
    await page.waitForTimeout(300);
    await page.screenshot({ path: join(DIR, `${name}-${scheme}.png`), caret: 'hide' });
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

test('main window, security chips, invitation', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  await expect(reader(page).getByRole('region', { name: 'Attachments' })).toBeVisible();
  await capture(page, 'main');

  await openMessage(page, /Encrypted: tender figures/);
  await expect(reader(page).getByText('Encrypted', { exact: false }).first()).toBeVisible({ timeout: 15_000 });
  await capture(page, 'security');

  await openMessage(page, /Invitation: Atlas: client presentation/);
  await expect(reader(page).getByRole('button', { name: 'Accept' }).first()).toBeVisible({ timeout: 15_000 });
  await capture(page, 'invitation');
});

test('reader large', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Work', 'Projects').click();
  await openMessage(page, /Harbor site survey scans/);
  await expect(reader(page).getByRole('region', { name: 'Not downloaded' })).toBeVisible();
  await expect(reader(page).getByRole('button', { name: /^Download \(\d+ MB\)$/ })).toBeVisible();
  await capture(page, 'reader-large');
});

test('compose', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('c');
  const compose = await app.compose();
  const to = compose.getByRole('combobox', { name: 'To' });
  await expect(to).toBeVisible();
  await to.pressSequentially('farah');
  await compose.getByRole('listbox', { name: 'Suggested recipients' }).getByRole('option').first().waitFor();
  await to.press('Enter');
  await compose.getByRole('textbox', { name: 'Subject' }).fill('Daylight figures for the north wing');
  await compose.getByRole('textbox', { name: 'Message (Markdown)' }).fill(
    'Hi Farah,\n\nthe **new figures** for the north wing:\n\n- level 2: 340 lx\n- level 3: 410 lx\n\n'
    + 'The full table is in the [project folder](https://larkspur.example/atlas).\n\nRobin\n',
  );
  await capture(compose, 'compose');

  // A second recipient: both show as chips.
  await to.pressSequentially('hana');
  await compose.getByRole('listbox', { name: 'Suggested recipients' }).getByRole('option').first().waitFor();
  await to.press('Enter');
  await capture(compose, 'compose-recipients');
});

// One view per test, each from a fresh inbox.
test('calendar', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  const calendar = page.getByRole('region', { name: 'Calendar' });
  await calendar.getByRole('group', { name: 'View' }).getByRole('button', { name: 'Week' }).click();
  await expect(calendar.locator('.week-column:visible').nth(2)).toBeVisible();
  await capture(page, 'calendar');
});

test('contacts', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+3');
  const contacts = page.getByRole('region', { name: 'Contacts' });
  await contacts.getByRole('navigation', { name: 'Contact list' }).getByRole('button', { name: /Hana Sato/ }).click();
  await expect(contacts.getByRole('heading', { name: 'Hana Sato' })).toBeVisible();
  await capture(page, 'contacts');
});

async function openSettings(page, section) {
  if (!(await page.getByRole('region', { name: 'Settings' }).isVisible())) await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: section }).click();
  await expect(settings.getByRole('heading', { level: 2, name: section })).toBeVisible();
  return settings;
}

test('settings', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  for (const [section, name] of [['General', 'settings'], ['Security', 'settings-security'], ['Signatures', 'settings-signatures']]) {
    await openSettings(page, section);
    await capture(page, name);
  }
});

test('rules', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /Lunch on Friday/);
  await page.getByRole('button', { name: 'Create rule from this message…' }).click();
  const form = dialog(page);
  await expect(form.getByRole('heading', { name: 'New rule' })).toBeVisible();
  await form.getByRole('button', { name: 'Remove condition' }).nth(1).click();
  await form.getByLabel('Folder').selectOption({ label: 'Receipts' });
  await capture(page, 'rule-editor');
  await form.getByRole('button', { name: 'Save rule' }).click();
  await expect(form).toBeHidden();
  const settings = await openSettings(page, 'Rules');
  await expect(settings.getByRole('list', { name: 'Rules' }).getByRole('listitem')).toHaveCount(1);
  await capture(page, 'settings-rules');
});

test('storage', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const settings = await openSettings(page, 'Storage');
  await expect(settings.getByRole('table').getByRole('rowheader', { name: 'Work' })).toBeVisible();
  await settings.locator('.settings-content').evaluate((content) => { content.scrollTop = 0; });
  await capture(page, 'settings-storage');
});

test('import and export', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Work', 'Receipts').click({ button: 'right' });
  await page.getByRole('menu', { name: 'Folder actions' }).getByRole('menuitem', { name: 'Import mail…' }).click();
  await expect(dialog(page).getByRole('heading', { name: 'Import finished' })).toBeVisible();
  await capture(page, 'import-export');
});

test.describe('add an account', () => {
  test.use({ view: 'discover' });

  test('autodiscovery', async ({ app }) => {
    const page = app.main;
    const form = dialog(page);
    await expect(form).toBeVisible({ timeout: 30_000 });
    await expect(form.getByLabel('Server', { exact: true }).first()).toHaveValue(/fjordmail/, { timeout: 30_000 });
    await expect(form.getByLabel('Your name')).toHaveValue('Robin Vale');
    await capture(page, 'add-account');
  });
});

test.describe('own key', () => {
  test.use({ view: 'welcome' });

  test('key setup', async ({ app }) => {
    const page = app.main;
    await skipIntro(page);
    await expect(page.getByRole('heading', { name: 'Welcome to Hermod' })).toBeVisible();
    await page.getByRole('button', { name: /Add (an )?account/ }).first().click();
    const form = dialog(page);
    await expect(form).toBeVisible();
    await form.getByLabel('Email address').first().fill('robin@studio.example');
    await form.getByRole('button', { name: 'Enter settings manually' }).click();
    for (const [label, value] of [
      ['Account name', 'Studio'], ['Server', 'imap.studio.example'], ['User name', 'robin@studio.example'],
      ['Password', 'demo password'], ['Your name', 'Robin Vale'], ['SMTP server', 'smtp.studio.example'],
    ]) {
      const field = form.getByLabel(label, { exact: true }).first();
      if (!(await field.inputValue())) await field.fill(value);
    }
    await form.getByRole('button', { name: 'Add account' }).click();
    await expect(form.getByRole('heading', { name: 'Your OpenPGP key' })).toBeVisible();
    await capture(page, 'key-setup');
  });
});
