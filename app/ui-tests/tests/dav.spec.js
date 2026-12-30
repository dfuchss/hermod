// Flow 6: contacts and calendar, and a conflict with the server.
import { request as httpRequest } from 'node:http';
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, expectFocusTrapAndEscape, waitForInbox } from '../support/ui.js';

const contacts = (page) => page.getByRole('region', { name: 'Contacts' });
const contactList = (page) => contacts(page).getByRole('navigation', { name: 'Contact list' });
const calendar = (page) => page.getByRole('region', { name: 'Calendar' });

test('contacts: list, search, detail, edit, save, delete, read-only', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+3');
  await expect(contacts(page)).toBeVisible();
  await expect(contactList(page).getByRole('button', { name: /Hana Sato/ })).toBeVisible();
  await shoot(page, 'contacts-list');

  await contacts(page).getByRole('searchbox', { name: 'Search contacts' }).fill('hana');
  await expect(contactList(page).getByRole('button')).toHaveCount(1);
  await contactList(page).getByRole('button', { name: /Hana Sato/ }).click();
  await expect(contacts(page).getByRole('heading', { name: 'Hana Sato' })).toBeVisible();
  await shoot(page, 'contacts-detail');

  await contacts(page).getByRole('button', { name: 'Edit' }).click();
  await contacts(page).getByRole('textbox', { name: 'Organization' }).fill('Quiet Pine Studio');
  await shoot(page, 'contacts-edit');
  await contacts(page).getByRole('button', { name: 'Save' }).click();
  await expect(contacts(page).getByText('Quiet Pine Studio')).toBeVisible();
  expect(app.bridge.callsOf('update_contact').at(-1).error).toBeUndefined();

  await contacts(page).getByRole('button', { name: 'Delete contact' }).click();
  const confirm = dialog(page);
  await expect(confirm.getByRole('heading', { name: /Delete Hana Sato/ })).toBeVisible();
  await shoot(page, 'contacts-delete');
  await confirm.getByRole('button', { name: 'Delete' }).click();
  await expect(contactList(page).getByRole('button', { name: /Hana Sato/ })).toHaveCount(0);

  // The company directory is read-only: no editing, a banner says why.
  await contacts(page).getByRole('searchbox', { name: 'Search contacts' }).fill('reception');
  await contactList(page).getByRole('button', { name: /Larkspur reception/ }).click();
  await expect(contacts(page).getByText('Read-only address book')).toBeVisible();
  await expect(contacts(page).getByRole('button', { name: 'Edit' })).toBeDisabled();
  await shoot(page, 'contacts-read-only');
});

test('calendar: list and week, quick-create, editor, series scope, invitation', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(calendar(page)).toBeVisible();
  const views = calendar(page).getByRole('group', { name: 'View' });
  await views.getByRole('button', { name: 'List' }).click();
  await expect(calendar(page).getByText('Team stand-up').first()).toBeVisible();
  await shoot(page, 'calendar-list');
  await views.getByRole('button', { name: 'Week' }).click();
  // Every day of the week takes the grid's full height, past days with events too (WebKit
  // once left them at none: nothing to click, no hour lines). `now` is a Wednesday.
  const columns = calendar(page).locator('.week-column');
  await expect(columns).toHaveCount(7);
  await expect(calendar(page).locator('.week-column.today')).toHaveCount(1);
  for (let day = 0; day < 7; day += 1) await expect(columns.nth(day)).toBeVisible();
  await expect(columns.first().locator('.week-event').filter({ hasText: 'Team stand-up' })).toBeVisible();
  // A short event shows its title, not just its time.
  await expect(calendar(page).locator('.week-event').filter({ hasText: 'Team stand-up' }).first()
    .locator('.week-event-title')).toBeVisible();
  await shoot(page, 'calendar-week');

  // Quick-create on the grid: the editor opens with a time.
  await columns.nth(2).click({ position: { x: 40, y: 400 } });
  const editor = dialog(page);
  await expect(editor.getByRole('textbox', { name: 'Title' })).toBeVisible();
  await editor.getByRole('textbox', { name: 'Title' }).fill('Facade review');
  await editor.getByRole('combobox', { name: 'Time zone' }).selectOption('Europe/Berlin');
  await editor.getByLabel('Repeat').selectOption('weekly');
  await shoot(page, 'calendar-editor');
  await editor.getByRole('checkbox', { name: 'All day' }).check();
  await expect(editor.getByRole('textbox', { name: 'Start time' })).toHaveCount(0);
  await editor.getByRole('checkbox', { name: 'All day' }).uncheck();
  await editor.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText('Event saved')).toBeVisible();
  await expect(calendar(page).getByText('Facade review').first()).toBeVisible();

  // A recurring event: change this one only, or all of them.
  await calendar(page).getByText('Team stand-up').first().click();
  const scope = editor.getByRole('group', { name: 'Change' });
  await expect(scope.getByRole('button', { name: 'This event' })).toBeVisible();
  await expect(scope.getByRole('button', { name: 'All events' })).toBeVisible();
  await shoot(page, 'calendar-scope');
  await expectFocusTrapAndEscape(page);

  // An invitation: answer one occurrence.
  await views.getByRole('button', { name: 'List' }).click();
  await calendar(page).getByText('Atlas weekly sync').first().click();
  await expect(editor.getByText('You have not answered yet.')).toBeVisible();
  await shoot(page, 'calendar-invitation');
  await editor.getByRole('button', { name: 'Accept' }).click();
  await expect(page.getByText(/Hermod emails the reply|You accepted/).first()).toBeVisible();
  expect(app.bridge.callsOf('respond_to_event').at(-1).error).toBeUndefined();
});

test('calendar week: dragging over free time chooses when the event starts and ends', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await calendar(page).getByRole('group', { name: 'View' }).getByRole('button', { name: 'Week' }).click();
  // Saturday is free after 11:00. 44 px an hour.
  const column = calendar(page).locator('.week-column').nth(5);
  const choice = column.locator('.week-selection');
  const editor = dialog(page);
  const time = (name) => editor.getByRole('textbox', { name }).inputValue();
  const drag = async (from, to) => {
    const box = await column.boundingBox();
    await page.mouse.move(box.x + 30, box.y + from * 44);
    await page.mouse.down();
    await page.mouse.move(box.x + 30, box.y + (from + to) * 22, { steps: 4 });
    await page.mouse.move(box.x + 30, box.y + to * 44, { steps: 4 });
  };
  for (const [from, to] of [[12.05, 14.2], [14.2, 12.05]]) {
    await drag(from, to);
    await expect(choice).toHaveText(/^12[:.]00.* – 14[:.]15/);
    if (from < to) await shoot(page, 'calendar-week-drag');
    await page.mouse.up();
    await expect(editor.getByRole('textbox', { name: 'Title' })).toBeVisible();
    await expect(choice).toHaveCount(0);
    expect(await time('Start time')).toMatch(/^12[:.]00/);
    expect(await time('End time')).toMatch(/^14[:.]15/);
    await page.keyboard.press('Escape');
    await expect(editor).toHaveCount(0);
  }
  // A plain click still makes an hour.
  await column.click({ position: { x: 30, y: 12.6 * 44 } });
  await expect(editor.getByRole('textbox', { name: 'Title' })).toBeVisible();
  expect(await time('Start time')).toMatch(/^12[:.]30/);
  expect(await time('End time')).toMatch(/^13[:.]30/);
});

test('conflict banner: keep mine, take theirs', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const accounts = (await app.bridge.call('main', 'list_dav_accounts', {})).ok;
  const account = accounts[0];
  const book = new URL('/remote.php/dav/addressbooks/users/robin/contacts/', account.url);
  const auth = `Basic ${Buffer.from('robin:demo-app-password').toString('base64')}`;
  /** Changes a card on the server behind the app's back. */
  async function changeOnServer(file, name) {
    const card = `BEGIN:VCARD\r\nVERSION:4.0\r\nUID:${file}\r\nFN:${name}\r\nEND:VCARD\r\n`;
    // A fresh connection each time: the fake server answers one request per connection.
    const status = await new Promise((resolve, reject) => {
      const request = httpRequest(new URL(file, book), {
        method: 'PUT', agent: false,
        headers: { authorization: auth, 'content-type': 'text/vcard', connection: 'close' },
      }, (response) => { response.resume(); resolve(response.statusCode); });
      request.on('error', reject);
      request.setTimeout(10_000, () => request.destroy(new Error('the fake DAV server did not answer')));
      request.end(card);
    });
    expect(status).toBeLessThan(300);
  }

  for (const [choice, file, person, result] of [
    ['Keep mine', 'person-3.vcf', 'Dmitri Volkov', 'Mine'],
    ['Keep theirs', 'person-9.vcf', 'Jonah Whitfield', 'Theirs'],
  ]) {
    await page.keyboard.press('Meta+3');
    await contacts(page).getByRole('searchbox', { name: 'Search contacts' }).fill(person.split(' ')[0]);
    await contactList(page).getByRole('button', { name: new RegExp(person) }).click();
    await contacts(page).getByRole('button', { name: 'Edit' }).click();
    await changeOnServer(file, `${person} (${result} on the server)`);
    await contacts(page).getByRole('textbox', { name: 'Organization' }).fill(`${result} here`);
    await contacts(page).getByRole('button', { name: 'Save' }).click();
    const banner = page.getByRole('region', { name: 'Changes not saved' });
    await expect(banner).toBeVisible({ timeout: 20_000 });
    await shoot(page, `conflict-${result.toLowerCase()}`);
    const failure = page.getByRole('alert').filter({ hasText: `“${person}”` });
    await expect(failure).toBeVisible();
    await banner.getByRole('button', { name: choice }).click();
    await expect(banner).toBeHidden({ timeout: 20_000 });
    // The failure's toast goes with the conflict (it would cover the next Save).
    await expect(failure).toBeHidden();
  }
});
