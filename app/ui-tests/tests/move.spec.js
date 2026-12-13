// Flow: "Move to…" for a contact and for an event. The dialog lists only the other writable
// address books or calendars of the DAV accounts (and Local, on this device), by account; the
// arrow keys go through it and Escape closes it. After the move the item shows in its new place.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, waitForInbox } from '../support/ui.js';

const contacts = (page) => page.getByRole('region', { name: 'Contacts' });
const contactList = (page) => contacts(page).getByRole('navigation', { name: 'Contact list' });
const calendar = (page) => page.getByRole('region', { name: 'Calendar' });

/** The open "Move to…" dialog (on top of the event editor, if that is open). */
const moveDialog = (page) => page.locator('dialog.move-dialog[open]');

test('move: a contact to another address book', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+3');
  await contacts(page).getByRole('searchbox', { name: 'Search contacts' }).fill('hana');
  await contactList(page).getByRole('button', { name: /Hana Sato/ }).click();
  await expect(contacts(page).getByRole('heading', { name: 'Hana Sato' })).toBeVisible();

  const move = contacts(page).getByRole('button', { name: 'Move to…' });
  await move.click();
  const picker = moveDialog(page);
  await expect(picker.getByRole('heading', { name: 'Move Hana Sato' })).toBeVisible();
  // Only the other writable address books: not its own, not the read-only directory; Local
  // (on this device) after the DAV account's.
  const targets = picker.locator('button.move-target');
  await expect(targets).toHaveText(['Rowing club', 'Local']);
  await expect(picker.getByRole('group', { name: 'On this device' }).getByRole('button')).toHaveText('Local');
  await expect(targets.first()).toBeFocused();
  await expect(targets.first().locator('.label')).toHaveCSS('text-overflow', 'ellipsis');
  await shoot(page, 'move-contact');
  await page.keyboard.press('Escape');
  await expect(picker).toHaveCount(0);

  // With the keyboard: open, go to the end of the list and back, press Enter.
  await move.focus();
  await page.keyboard.press('Enter');
  await expect(targets.first()).toBeFocused();
  await page.keyboard.press('End');
  await expect(targets.last()).toBeFocused();
  await page.keyboard.press('ArrowUp');
  await page.keyboard.press('Enter');
  await expect(page.getByText('Hana Sato moved to Rowing club')).toBeVisible();
  expect(app.bridge.callsOf('move_contact').at(-1).error).toBeUndefined();
  await expect(contacts(page).getByRole('heading', { name: 'Hana Sato' })).toBeVisible();
  await expect(contacts(page).locator('.contact-book')).toContainText('Rowing club');

  // A read-only contact cannot move.
  await contacts(page).getByRole('searchbox', { name: 'Search contacts' }).fill('reception');
  await contactList(page).getByRole('button', { name: /Larkspur reception/ }).click();
  await expect(contacts(page).getByRole('button', { name: 'Move to…' })).toBeDisabled();
});

test('move: a contact to Local and back to the server', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+3');
  await contacts(page).getByRole('searchbox', { name: 'Search contacts' }).fill('hana');
  await contactList(page).getByRole('button', { name: /Hana Sato/ }).click();
  await contacts(page).getByRole('button', { name: 'Move to…' }).click();
  await moveDialog(page).getByRole('group', { name: 'On this device' }).getByRole('button', { name: 'Local' }).click();
  await expect(page.getByText('Hana Sato moved to Local')).toBeVisible();
  expect(app.bridge.callsOf('move_contact').at(-1).error).toBeUndefined();
  await expect(contacts(page).locator('.contact-book')).toContainText('Local');

  // Back to a synced address book: shown there at once.
  await contacts(page).getByRole('button', { name: 'Move to…' }).click();
  await moveDialog(page).getByRole('button', { name: 'Rowing club' }).click();
  await expect(page.getByText('Hana Sato moved to Rowing club')).toBeVisible();
  expect(app.bridge.callsOf('move_contact').at(-1).error).toBeUndefined();
  await expect(contacts(page).locator('.contact-book')).toContainText('Rowing club');
  await expect(contactList(page).getByRole('button', { name: /Hana Sato/ })).toHaveCount(1);
});

test('move: a repeating event to another calendar', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await calendar(page).getByRole('group', { name: 'View' }).getByRole('button', { name: 'List' }).click();
  await calendar(page).getByText('Team stand-up').first().click();
  const editor = dialog(page).first();
  await expect(editor.getByRole('textbox', { name: 'Title' })).toHaveValue('Team stand-up');

  await editor.getByRole('button', { name: 'Move to…' }).click();
  const picker = moveDialog(page);
  await expect(picker.getByRole('heading', { name: 'Move “Team stand-up”' })).toBeVisible();
  await expect(picker.getByText('All its events move.')).toBeVisible();
  const group = picker.getByRole('group', { name: 'Cloud' });
  await expect(group.getByRole('button')).toHaveText(['Personal', 'Rowing club']);
  await page.keyboard.press('ArrowDown');
  await expect(group.getByRole('button', { name: 'Rowing club' })).toBeFocused();
  await shoot(page, 'move-event');
  await page.keyboard.press('Enter');
  await expect(page.getByText('Event moved to Rowing club')).toBeVisible();
  expect(app.bridge.callsOf('move_event').at(-1).error).toBeUndefined();
  await expect(picker).toHaveCount(0);

  // It is in the Rowing club calendar now (once the list has loaded again).
  const standUp = calendar(page).locator('.agenda-item').filter({ hasText: 'Team stand-up' }).first();
  await expect(standUp).toContainText('Rowing club');
  await standUp.click();
  const calendarChoice = dialog(page).first().getByRole('combobox', { name: 'Calendar' });
  await expect(calendarChoice.locator('option:checked')).toHaveText(/Rowing club/);
});

test('move: changes in the editor go along', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await calendar(page).getByRole('group', { name: 'View' }).getByRole('button', { name: 'List' }).click();

  // A single event with a new title: saved and moved in one step.
  await calendar(page).getByText('Dentist').first().click();
  let editor = dialog(page).first();
  await editor.getByRole('textbox', { name: 'Title' }).fill('Dentist (new place)');
  await editor.getByRole('button', { name: 'Move to…' }).click();
  await moveDialog(page).getByRole('button', { name: 'Work' }).click();
  await expect(page.getByText('Event moved to Work')).toBeVisible();
  expect(app.bridge.callsOf('update_event').at(-1).error).toBeUndefined();
  const dentist = calendar(page).locator('.agenda-item').filter({ hasText: 'Dentist (new place)' }).first();
  await expect(dentist).toContainText('Work');

  // A change to one occurrence of a series: asked first, then saved and moved.
  await calendar(page).getByText('Team stand-up').first().click();
  editor = dialog(page).first();
  await editor.getByRole('textbox', { name: 'Location' }).fill('Boathouse');
  await editor.getByRole('button', { name: 'Move to…' }).click();
  await moveDialog(page).getByRole('button', { name: 'Personal' }).click();
  const ask = page.locator('dialog.save-first-dialog[open]');
  await expect(ask).toBeVisible();
  await shoot(page, 'move-save-first');
  await ask.getByRole('button', { name: 'Save and move' }).click();
  await expect(page.getByText('Event moved to Personal')).toBeVisible();
  expect(app.bridge.callsOf('update_event').at(-1).error).toBeUndefined();
  expect(app.bridge.callsOf('move_event').at(-1).error).toBeUndefined();
  await expect(calendar(page).getByText('Boathouse').first()).toBeVisible();
});
