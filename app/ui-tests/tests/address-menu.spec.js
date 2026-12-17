// Flow: every address in the reader (sender, To, Cc) opens a menu: Add to contacts… (the
// editor prefilled, in the default address book or Local), Edit contact for an address of a
// contact, New message to… and Copy address; with the keyboard too. The Local address book
// (on this device) is listed in Settings → Accounts and can be the default for new contacts.
// In a message window the menu is the same; its contact entries open the card in the main
// window's Contacts.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, openMessage, reader, row, textCell, waitForInbox } from '../support/ui.js';

const contacts = (page) => page.getByRole('region', { name: 'Contacts' });
const contactList = (page) => contacts(page).getByRole('navigation', { name: 'Contact list' });
const settingsRegion = (page) => page.getByRole('region', { name: 'Settings' });

/** The demo's accounts file, or '' before the app wrote one. */
function accountsFile(testInfo) {
  try {
    return readFileSync(join(outputDir, 'run', testInfo.testId, 'hermod-demo', 'accounts.toml'), 'utf8');
  } catch {
    return '';
  }
}

test('address menu: add a sender to the Local address book, then edit it', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  const message = reader(page);
  const sender = message.getByRole('button', { name: /Mara Lindqvist/ });
  await expect(sender).toHaveAttribute('aria-haspopup', 'menu');
  await expect(sender).toContainText('mara@larkspur.example');
  await sender.click();
  const menu = page.getByRole('menu', { name: 'mara@larkspur.example' });
  await expect(menu).toBeVisible();
  await expect(sender).toHaveAttribute('aria-expanded', 'true');
  await expect(menu.getByRole('menuitem')).toHaveText(['Add to contacts…', 'New message to…', 'Copy address']);
  await expect(menu.getByRole('menuitem', { name: 'Add to contacts…' })).toBeFocused();
  await shoot(page, 'address-menu');

  await menu.getByRole('menuitem', { name: 'Add to contacts…' }).click();
  const view = contacts(page);
  await expect(view.getByRole('heading', { name: 'New contact' })).toBeVisible();
  await expect(view.getByRole('textbox', { name: 'Email' })).toHaveValue('mara@larkspur.example');
  await expect(view.getByRole('textbox', { name: 'Display name' })).toHaveValue('Mara Lindqvist');
  // The demo's writable DAV address book comes first; Local is offered under "On this device".
  const book = view.getByRole('combobox', { name: 'Address book' });
  await expect(book.locator('option:checked')).toHaveText('Contacts');
  await expect(book.locator('optgroup[label="On this device"] option')).toHaveText(['Local']);
  await book.selectOption({ label: 'Local' });
  await shoot(page, 'address-menu-add-local');
  await view.getByRole('button', { name: 'Save' }).click();
  expect(app.bridge.callsOf('create_contact').at(-1).error).toBeUndefined();
  await expect(view.getByRole('heading', { name: 'Mara Lindqvist' })).toBeVisible();
  await expect(view.locator('.contact-book')).toContainText('Local');
  await expect(contactList(page).getByRole('button', { name: /Mara Lindqvist/ })).toBeVisible();

  // Back in the reader the sender is a contact: Edit contact opens the card in the editor.
  await page.keyboard.press('Meta+1');
  await openMessage(page, /revised floor plan/);
  await reader(page).getByRole('button', { name: /Mara Lindqvist/ }).click();
  const known = page.getByRole('menu', { name: 'mara@larkspur.example' });
  await expect(known.getByRole('menuitem')).toHaveText(['Edit contact', 'New message to…', 'Copy address']);
  await known.getByRole('menuitem', { name: 'Edit contact' }).click();
  await expect(view.getByRole('heading', { name: 'Edit contact' })).toBeVisible();
  await expect(view.getByRole('textbox', { name: 'Display name' })).toHaveValue('Mara Lindqvist');
  await view.getByRole('button', { name: 'Cancel' }).click();

  // Deleting it from Local says so.
  await view.getByRole('button', { name: 'Delete contact' }).click();
  await expect(page.getByText('The contact is deleted from this device.')).toBeVisible();
  await dialog(page).getByRole('button', { name: 'Delete', exact: true }).click();
  await expect(contactList(page).getByRole('button', { name: /Mara Lindqvist/ })).toHaveCount(0);
});

test('address menu in a message window: add and edit the contact in the main window', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await textCell(row(page, /revised floor plan/)).dblclick();
  const window = await app.message();
  const sender = reader(window).getByRole('button', { name: /Mara Lindqvist/ });
  await sender.click();
  const menu = window.getByRole('menu', { name: 'mara@larkspur.example' });
  await expect(menu.getByRole('menuitem')).toHaveText(['Add to contacts…', 'New message to…', 'Copy address']);
  await expect(menu.getByRole('menuitem', { name: 'Add to contacts…' })).toBeFocused();
  await shoot(window, 'address-menu-message-window');

  // The main window opens the editor, prefilled; the message window stays.
  await menu.getByRole('menuitem', { name: 'Add to contacts…' }).click();
  await expect(menu).toHaveCount(0);
  const view = contacts(page);
  await expect(view.getByRole('heading', { name: 'New contact' })).toBeVisible();
  expect(app.bridge.callsOf('contact_from_window').at(-1).error).toBeUndefined();
  await expect(view.getByRole('textbox', { name: 'Email' })).toHaveValue('mara@larkspur.example');
  await expect(view.getByRole('textbox', { name: 'Display name' })).toHaveValue('Mara Lindqvist');
  await view.getByRole('combobox', { name: 'Address book' }).selectOption({ label: 'Local' });
  await view.getByRole('button', { name: 'Save' }).click();
  expect(app.bridge.callsOf('create_contact').at(-1).error).toBeUndefined();
  await expect(view.getByRole('heading', { name: 'Mara Lindqvist' })).toBeVisible();
  await expect(reader(window).getByRole('heading', { level: 2 })).toContainText('revised floor plan');

  // Now a contact: the message window's menu offers Edit contact, which opens it in the main window.
  await sender.click();
  await expect(menu.getByRole('menuitem')).toHaveText(['Edit contact', 'New message to…', 'Copy address']);
  await menu.getByRole('menuitem', { name: 'Edit contact' }).click();
  await expect(view.getByRole('heading', { name: 'Edit contact' })).toBeVisible();
  await expect(view.getByRole('textbox', { name: 'Display name' })).toHaveValue('Mara Lindqvist');
  await view.getByRole('button', { name: 'Cancel' }).click();
});

test('address menu: the keyboard, a recipient, copy and a new message', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  const message = reader(page);
  // A recipient in To opens its menu too; Enter opens it on the first entry.
  const recipient = message.locator('.recipients').getByRole('button').first();
  await recipient.focus();
  await page.keyboard.press('Enter');
  const menu = page.getByRole('menu');
  await expect(menu).toBeVisible();
  const items = menu.getByRole('menuitem');
  await expect(items.first()).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(items.nth(1)).toBeFocused();
  await page.keyboard.press('End');
  await expect(items.last()).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(items.first()).toBeFocused();
  // Escape closes it and gives the focus back; the message stays open.
  await page.keyboard.press('Escape');
  await expect(menu).toHaveCount(0);
  await expect(recipient).toBeFocused();
  await expect(recipient).toHaveAttribute('aria-expanded', 'false');
  await expect(message.getByRole('heading', { level: 2 })).toContainText(/revised floor plan/);
  // The up arrow opens it on the last entry (and does not go to the previous message).
  await page.keyboard.press('ArrowUp');
  await expect(menu.getByRole('menuitem', { name: 'Copy address' })).toBeFocused();
  await expect(message.getByRole('heading', { level: 2 })).toContainText(/revised floor plan/);

  // Copy address: to the clipboard (caught here, the test browser has none to read back).
  await page.evaluate(() => {
    window.copiedText = null;
    navigator.clipboard.writeText = async (text) => { window.copiedText = text; };
  });
  await page.keyboard.press('Enter');
  await expect(menu).toHaveCount(0);
  const copied = await page.evaluate(() => window.copiedText);
  expect(copied).toMatch(/@/);
  await expect(page.getByText(`${copied} copied`)).toBeVisible();

  // New message to…: a compose window with the address in To.
  await message.getByRole('button', { name: /Mara Lindqvist/ }).click();
  await page.getByRole('menuitem', { name: 'New message to…' }).click();
  const compose = await app.compose();
  await expect(compose.getByRole('list', { name: 'To recipients' }).getByRole('listitem'))
    .toHaveText([/mara@larkspur\.example/]);
});

test('address menu: a contact of the DAV account is edited where it is', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /client presentation/);
  await reader(page).getByRole('button', { name: /Amara Okafor/ }).click();
  const menu = page.getByRole('menu', { name: 'amara.okafor@larkspur.example.invalid' });
  await expect(menu.getByRole('menuitem').first()).toHaveText('Edit contact');
  await page.keyboard.press('Enter');
  const view = contacts(page);
  await expect(view.getByRole('heading', { name: 'Edit contact' })).toBeVisible();
  await expect(view.getByRole('textbox', { name: 'Display name' })).toHaveValue('Amara Okafor');
  // Editing has no address book choice: the contact stays where it is.
  await expect(view.getByRole('combobox', { name: 'Address book' })).toHaveCount(0);
});

test('Local: on this device in Settings, the default for new contacts when chosen', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = settingsRegion(page);
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  const group = settings.getByRole('group', { name: 'Address books on this device' });
  await expect(group).toBeVisible();
  await expect(group).toContainText('on this device only, synced nowhere');
  await group.getByRole('button', { name: 'Settings of Local' }).click();
  const options = dialog(page);
  const local = options.getByRole('checkbox', { name: 'Make Local the default address book' });
  // A writable address book of the DAV account takes new contacts: Local is not the default.
  await expect(local).not.toBeChecked();
  await local.check();
  await expect(local).toBeChecked();
  await options.getByRole('button', { name: 'Done' }).click();
  await expect(options).toBeHidden();
  await expect(group.getByText('new contacts go here')).toBeVisible();
  expect(app.bridge.callsOf('set_default_dav_collection').at(-1).error).toBeUndefined();
  await expect.poll(() => accountsFile(testInfo)).toMatch(/\[contacts\]\s*local_default = true/);
  await shoot(page, 'settings-local-address-book');
  // One default address book: choosing the DAV account's takes it back.
  const cloud = settings.getByRole('group', { name: 'Address books and calendars of Cloud' });
  await cloud.getByRole('button', { name: 'Settings of Rowing club' }).first().click();
  await expect(options.getByRole('checkbox', { name: 'Make Rowing club the default address book' })).not.toBeChecked();
  await options.getByRole('button', { name: 'Done' }).click();
  await expect(options).toBeHidden();

  await settings.getByRole('button', { name: 'Close settings' }).click();
  await page.keyboard.press('Meta+3');
  await contacts(page).getByRole('button', { name: 'New contact' }).click();
  await expect(contacts(page).getByRole('combobox', { name: 'Address book' }).locator('option:checked'))
    .toHaveText('Local');
});
