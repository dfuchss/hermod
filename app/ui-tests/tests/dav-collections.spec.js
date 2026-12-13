// Flow: which address books and calendars of the DAV account are synced. Settings → Accounts
// lists every one the demo server has, with a switch each; the Rowing club address book is
// switched off (its coach leaves Contacts and the choice is saved to the accounts file by
// URL) and on again (synced afresh).
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { waitForInbox } from '../support/ui.js';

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
  await page.keyboard.press('p');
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
  await expect.poll(() => accountsFile(testInfo)).toMatch(/unsynced_address_books = \[".*\/rowing-club\/"\]/);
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
