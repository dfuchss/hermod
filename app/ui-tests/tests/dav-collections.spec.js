// Flow: which address books and calendars of the DAV account are synced. Settings → Accounts
// lists every one the demo server has, with a switch each; the Rowing club address book is
// switched off (its coach leaves Contacts and the choice is saved to the accounts file by
// URL) and on again (synced afresh). Work and the Rowing club address book become the
// defaults: new events and contacts start there; a read-only address book cannot be one.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, waitForInbox } from '../support/ui.js';

/** The demo's accounts file, or '' before the app wrote one. */
function accountsFile(testInfo) {
  try {
    return readFileSync(join(outputDir, 'run', testInfo.testId, 'hermod-demo', 'accounts.toml'), 'utf8');
  } catch {
    return '';
  }
}

const settingsRegion = (page) => page.getByRole('region', { name: 'Settings' });
const contacts = (page) => page.getByRole('region', { name: 'Contacts' });
const contactList = (page) => contacts(page).getByRole('navigation', { name: 'Contact list' });

/** Opens Settings → Accounts; returns the group of the Cloud account's collections. */
async function openCollections(page) {
  await page.keyboard.press('Meta+,');
  const settings = settingsRegion(page);
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  const group = settings.getByRole('group', { name: 'Address books and calendars of Cloud' });
  await expect(group).toBeVisible();
  return group;
}

async function closeSettings(page) {
  await settingsRegion(page).getByRole('button', { name: 'Close settings' }).click();
}

/** Whether the contacts list has the rowing club's coach. */
async function coachListed(page) {
  await page.keyboard.press('Meta+3');
  await expect(contacts(page)).toBeVisible();
  await contacts(page).getByRole('searchbox', { name: 'Search contacts' }).fill('Kirsten');
  return contactList(page).getByRole('button', { name: /Kirsten Holm/ });
}

test('dav collections: an address book switched off and on again', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await expect(await coachListed(page)).toBeVisible();

  const group = await openCollections(page);
  // Every address book and calendar of the server, synced as nothing was chosen yet.
  for (const name of ['address book Contacts', 'address book Larkspur directory', 'address book Rowing club',
    'calendar Personal', 'calendar Rowing club', 'calendar Work']) {
    await expect(group.getByRole('checkbox', { name: `Sync ${name}` })).toBeChecked();
  }
  const club = group.getByRole('checkbox', { name: 'Sync address book Rowing club' });
  await shoot(page, 'settings-dav-collections');

  await club.uncheck();
  // Still listed (loaded again once the change is done), switched off, and so saved by URL.
  await expect(group.getByText('not synced, nothing of it is kept here')).toBeVisible();
  await expect(club).not.toBeChecked();
  expect(app.bridge.callsOf('set_dav_collection_sync')).toHaveLength(1);
  expect(app.bridge.callsOf('set_dav_collection_sync').at(-1).error).toBeUndefined();
  // The calendar of the same name is another collection: untouched.
  await expect(group.getByRole('checkbox', { name: 'Sync calendar Rowing club' })).toBeChecked();
  await expect.poll(() => accountsFile(testInfo)).toMatch(/unsynced_address_books = \[".*\/rowing-club"\]/);
  await shoot(page, 'settings-dav-collection-off');

  await closeSettings(page);
  await expect(await coachListed(page)).toHaveCount(0);

  // On again: synced afresh in the background, the coach comes back.
  const again = await openCollections(page);
  await again.getByRole('checkbox', { name: 'Sync address book Rowing club' }).check();
  await expect(again.getByText('not synced, nothing of it is kept here')).toHaveCount(0);
  await expect(again.getByRole('checkbox', { name: 'Sync address book Rowing club' })).toBeChecked();
  expect(app.bridge.callsOf('set_dav_collection_sync').at(-1).error).toBeUndefined();
  await expect.poll(() => accountsFile(testInfo)).not.toContain('unsynced_address_books');
  await closeSettings(page);
  await expect(await coachListed(page)).toBeVisible({ timeout: 20_000 });
});

test('dav collections: the default calendar and address book are where new things go', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  const group = await openCollections(page);
  // Read-only (the company directory): it cannot be the default.
  await expect(group.getByRole('button', { name: 'Make Larkspur directory the default address book' })).toHaveCount(0);

  const work = group.getByRole('button', { name: 'Make Work the default calendar' });
  await expect(work).toHaveAttribute('aria-pressed', 'false');
  await work.click();
  await expect(work).toHaveAttribute('aria-pressed', 'true');
  await expect(group.getByText('new events go here')).toBeVisible();
  const book = group.getByRole('button', { name: 'Make Rowing club the default address book' });
  await book.click();
  await expect(book).toHaveAttribute('aria-pressed', 'true');
  for (const call of app.bridge.callsOf('set_default_dav_collection')) expect(call.error).toBeUndefined();
  await expect.poll(() => accountsFile(testInfo)).toMatch(/default_calendar = ".*\/work"/);
  await expect.poll(() => accountsFile(testInfo)).toMatch(/default_address_book = ".*\/rowing-club"/);
  await shoot(page, 'settings-dav-defaults');
  await closeSettings(page);

  // A new event starts in Work, a new contact in the Rowing club.
  await page.getByRole('button', { name: 'Calendar' }).click();
  const calendar = page.getByRole('region', { name: 'Calendar' });
  await calendar.getByRole('button', { name: 'New event' }).click();
  const editor = dialog(page);
  await expect(editor.getByRole('combobox', { name: 'Calendar' }).locator('option:checked')).toHaveText('Work · Cloud');
  await editor.getByRole('button', { name: 'Cancel' }).click();
  await expect(editor).toBeHidden();
  await page.keyboard.press('Meta+3');
  await contacts(page).getByRole('button', { name: 'New contact' }).click();
  await expect(contacts(page).getByRole('combobox', { name: 'Address book' }).locator('option:checked'))
    .toHaveText('Rowing club');

  // Pressed again: no default; a new event goes to the first writable calendar as before.
  const again = await openCollections(page);
  await again.getByRole('button', { name: 'Make Work the default calendar' }).click();
  await expect(again.getByRole('button', { name: 'Make Work the default calendar' })).toHaveAttribute('aria-pressed', 'false');
  await expect.poll(() => accountsFile(testInfo)).not.toContain('default_calendar');
});

test('dav collections: a calendar renamed and made read-only in Hermod only', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  const group = await openCollections(page);
  const name = group.getByRole('textbox', { name: 'Name of Work in Hermod' });
  await name.fill('Office');
  await name.press('Enter');
  await name.blur();
  // Shown by its new name; the server's stays in the hint and the file keeps it by URL.
  await expect(group.getByRole('textbox', { name: 'Name of Office in Hermod' })).toHaveValue('Office');
  await expect(group.getByText('“Work” on the server')).toBeVisible();
  await expect.poll(() => accountsFile(testInfo)).toMatch(/calendar_overrides\..*\/work"\]\s*name = "Office"/);

  await group.getByRole('checkbox', { name: 'Keep Office read-only in Hermod' }).check();
  await expect(group.getByRole('button', { name: 'Make Office the default calendar' })).toHaveCount(0);
  await expect.poll(() => accountsFile(testInfo)).toContain('read_only = true');
  for (const call of app.bridge.callsOf('set_calendar_override')) expect(call.error).toBeUndefined();

  // Back to the server's: nothing of it is left in the file.
  await group.getByRole('checkbox', { name: 'Keep Office read-only in Hermod' }).uncheck();
  await group.getByRole('button', { name: 'Server name' }).click();
  await expect(group.getByRole('textbox', { name: 'Name of Work in Hermod' })).toHaveValue('');
  await expect.poll(() => accountsFile(testInfo)).not.toContain('calendar_overrides');
});
