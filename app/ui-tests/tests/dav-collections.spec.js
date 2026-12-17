// Flow: which address books and calendars of the DAV account are synced. Settings → Accounts
// lists every one the demo server has as a calm row (name, a short hint) with a button for its
// settings dialog, which holds the sync switch, Default and, for a calendar, the options kept
// in Hermod only; the Rowing club address book is switched off (its coach leaves Contacts and
// the choice is saved to the accounts file by URL) and on again (synced afresh). Work and the
// Rowing club address book become the defaults: new events and contacts start there; a
// read-only address book cannot be one. A calendar is coloured from the swatches (by keyboard)
// and the custom colour input, the dialog and its controls staying as they are while each
// change is saved; the collections a sync finds show in Settings without leaving the page.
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

/**
 * Opens the settings dialog of a collection from its row in `group` (address books come
 * first, so of a name both kinds have, the address book is the first button and the calendar
 * the last).
 */
async function openOptions(page, group, name, kind = 'address book') {
  const button = group.getByRole('button', { name: `Settings of ${name}` });
  await (kind === 'calendar' ? button.last() : button.first()).click();
  const options = dialog(page);
  await expect(options.getByRole('heading', { name: `Settings of ${name}` })).toBeVisible();
  return options;
}

async function closeOptions(page) {
  await dialog(page).getByRole('button', { name: 'Done' }).click();
  await expect(dialog(page)).toBeHidden();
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
  for (const [kind, name] of [['address book', 'Contacts'], ['address book', 'Larkspur directory'],
    ['address book', 'Rowing club'], ['calendar', 'Personal'], ['calendar', 'Rowing club'], ['calendar', 'Work']]) {
    const options = await openOptions(page, group, name, kind);
    await expect(options.getByRole('checkbox', { name: `Sync ${kind} ${name}` })).toBeChecked();
    await closeOptions(page);
  }
  await shoot(page, 'settings-dav-collections');

  const options = await openOptions(page, group, 'Rowing club');
  const club = options.getByRole('checkbox', { name: 'Sync address book Rowing club' });
  await shoot(page, 'settings-dav-collection-dialog');
  await club.uncheck();
  // Still listed (loaded again once the change is done), switched off, and so saved by URL.
  await expect(club).not.toBeChecked();
  await expect(options.getByText('not synced, nothing of it is kept here')).toBeVisible();
  await closeOptions(page);
  await expect(group.getByText('not synced')).toBeVisible();
  expect(app.bridge.callsOf('set_dav_collection_sync')).toHaveLength(1);
  expect(app.bridge.callsOf('set_dav_collection_sync').at(-1).error).toBeUndefined();
  // The calendar of the same name is another collection: untouched.
  const calendar = await openOptions(page, group, 'Rowing club', 'calendar');
  await expect(calendar.getByRole('checkbox', { name: 'Sync calendar Rowing club' })).toBeChecked();
  await closeOptions(page);
  await expect.poll(() => accountsFile(testInfo)).toMatch(/unsynced_address_books = \[".*\/rowing-club"\]/);
  await shoot(page, 'settings-dav-collection-off');

  await closeSettings(page);
  await expect(await coachListed(page)).toHaveCount(0);

  // On again: synced afresh in the background, the coach comes back.
  const again = await openCollections(page);
  const back = await openOptions(page, again, 'Rowing club');
  await back.getByRole('checkbox', { name: 'Sync address book Rowing club' }).check();
  await expect(back.getByText('not synced, nothing of it is kept here')).toHaveCount(0);
  await expect(back.getByRole('checkbox', { name: 'Sync address book Rowing club' })).toBeChecked();
  await closeOptions(page);
  await expect(again.getByText('not synced')).toHaveCount(0);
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
  const directory = await openOptions(page, group, 'Larkspur directory');
  await expect(directory.getByRole('checkbox', { name: 'Make Larkspur directory the default address book' })).toHaveCount(0);
  await closeOptions(page);

  const workOptions = await openOptions(page, group, 'Work', 'calendar');
  const work = workOptions.getByRole('checkbox', { name: 'Make Work the default calendar' });
  await expect(work).not.toBeChecked();
  await work.check();
  await expect(work).toBeChecked();
  await expect(workOptions.getByText('new events go here').first()).toBeVisible();
  await closeOptions(page);
  const bookOptions = await openOptions(page, group, 'Rowing club');
  const book = bookOptions.getByRole('checkbox', { name: 'Make Rowing club the default address book' });
  await book.check();
  await expect(book).toBeChecked();
  await closeOptions(page);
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

  // Unchecked again: no default; a new event goes to the first writable calendar as before.
  const again = await openCollections(page);
  const workAgain = await openOptions(page, again, 'Work', 'calendar');
  await workAgain.getByRole('checkbox', { name: 'Make Work the default calendar' }).uncheck();
  await expect(workAgain.getByRole('checkbox', { name: 'Make Work the default calendar' })).not.toBeChecked();
  await expect.poll(() => accountsFile(testInfo)).not.toContain('default_calendar');
});

test('dav collections: a calendar renamed and made read-only in Hermod only', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  const group = await openCollections(page);
  const options = await openOptions(page, group, 'Work', 'calendar');
  const name = options.getByRole('textbox', { name: 'Name of Work in Hermod' });
  await name.fill('Office');
  await name.press('Enter');
  await name.blur();
  // Shown by its new name; the server's stays in the hint and the file keeps it by URL.
  await expect(options.getByRole('textbox', { name: 'Name of Office in Hermod' })).toHaveValue('Office');
  await expect(options.getByRole('heading', { name: 'Settings of Office' })).toBeVisible();
  await expect(options.getByText('“Work” on the server')).toBeVisible();
  await expect.poll(() => accountsFile(testInfo)).toMatch(/calendar_overrides\..*\/work"\]\s*name = "Office"/);

  await options.getByRole('checkbox', { name: 'Keep Office read-only in Hermod' }).check();
  await expect(options.getByRole('checkbox', { name: 'Make Office the default calendar' })).toHaveCount(0);
  await expect.poll(() => accountsFile(testInfo)).toContain('read_only = true');
  for (const call of app.bridge.callsOf('set_calendar_override')) expect(call.error).toBeUndefined();

  // Back to the server's: nothing of it is left in the file.
  await options.getByRole('checkbox', { name: 'Keep Office read-only in Hermod' }).uncheck();
  await options.getByRole('button', { name: 'Server name' }).click();
  await expect(options.getByRole('textbox', { name: 'Name of Work in Hermod' })).toHaveValue('');
  await expect.poll(() => accountsFile(testInfo)).not.toContain('calendar_overrides');
});

test('dav collections: a calendar coloured from the swatches and a custom colour', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  const group = await openCollections(page);
  const options = await openOptions(page, group, 'Work', 'calendar');
  const swatches = options.getByRole('radiogroup', { name: 'Colour of Work in Hermod' });
  // Work's colour on the server is one of the swatches.
  const amber = swatches.getByRole('radio', { name: 'Amber' });
  await expect(amber).toBeChecked();
  await shoot(page, 'settings-dav-calendar-colour');

  // The arrow keys move through the swatches, each saved at once; the focus stays on the
  // swatch (the dialog is not made anew as the list loads again) and the dialog stays open.
  await amber.focus();
  await page.keyboard.press('ArrowLeft');
  const green = swatches.getByRole('radio', { name: 'Green' });
  await expect(green).toBeChecked();
  await expect(green).toBeFocused();
  await expect.poll(() => accountsFile(testInfo)).toMatch(/calendar_overrides\..*\/work"\]\s*color = "#2e9e6b"/);
  await expect(green).toBeFocused();
  await expect(options).toBeVisible();
  await expect(options.getByRole('button', { name: 'Server colour' })).toBeVisible();

  // Any other colour in the custom input; a colour panel sends one change after another, and
  // the input must stay the same, enabled element meanwhile (else WebKit closes the panel).
  const custom = options.getByLabel('Custom colour of Work in Hermod');
  await custom.evaluate((input) => { input.dataset.kept = 'yes'; });
  await custom.fill('#123456');
  await custom.fill('#654321');
  await expect(custom).toBeEnabled();
  await expect.poll(() => accountsFile(testInfo)).toMatch(/calendar_overrides\..*\/work"\]\s*color = "#654321"/);
  await expect(custom).toHaveValue('#654321');
  await expect(custom).toHaveAttribute('data-kept', 'yes');
  await expect(swatches.getByRole('radio', { checked: true })).toHaveCount(0);
  for (const call of app.bridge.callsOf('set_calendar_override')) expect(call.error).toBeUndefined();

  // Back to the server's colour: nothing of it is left in the file.
  await options.getByRole('button', { name: 'Server colour' }).click();
  await expect(amber).toBeChecked();
  await expect.poll(() => accountsFile(testInfo)).not.toContain('calendar_overrides');
  await expect(custom).toHaveAttribute('data-kept', 'yes');
  await closeOptions(page);
});

test('dav collections: the calendars a sync finds show without leaving the page', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  // As before the first sync of a newly added account: its collections are not found yet.
  await page.evaluate(() => {
    const invoke = window.__TAURI__.core.invoke;
    window.__hermodHideCollections = true;
    window.__TAURI__.core.invoke = async (cmd, args) => {
      const answer = await invoke(cmd, args);
      if (cmd !== 'list_dav_accounts' || !window.__hermodHideCollections) return answer;
      return answer.map((account) => ({ ...account, collections: [] }));
    };
  });
  await page.keyboard.press('Meta+,');
  const settings = settingsRegion(page);
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  await expect(settings.getByText(/^Contacts & calendars ·/)).toBeVisible();
  const group = settings.getByRole('group', { name: 'Address books and calendars of Cloud' });
  await expect(group).toHaveCount(0);

  // The sync has found them: listed at once, on the same page.
  await page.evaluate(() => {
    window.__hermodHideCollections = false;
    window.__hermodEmit('engine', { kind: 'dav-sync-finished', account: 'Cloud' });
  });
  await expect(group).toBeVisible();
  await expect(group.getByRole('button', { name: 'Settings of Work' })).toBeVisible();
  await expect(group.getByRole('button', { name: 'Settings of Personal' })).toBeVisible();
});
