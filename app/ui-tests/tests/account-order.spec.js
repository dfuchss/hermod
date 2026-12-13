// Flow: the order of the mail accounts and the calendar for their invitations, both set in
// Settings → Accounts. An account moves up or down with buttons (keyboard included); the
// sidebar follows at once and the accounts file has the entries in that order. A mail
// account's "Calendar for invitations" is saved to the accounts file by the DAV account and
// the calendar's URL, and is the calendar an invitation view offers first.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, openMessage, sidebar, waitForInbox } from '../support/ui.js';

/** The demo's accounts file, or '' before the app wrote one. */
function accountsFile(testInfo) {
  try {
    return readFileSync(join(outputDir, 'run', testInfo.testId, 'hermod-demo', 'accounts.toml'), 'utf8');
  } catch {
    return '';
  }
}

/** The mail accounts in the order of the file. */
function savedOrder(testInfo) {
  const text = accountsFile(testInfo);
  const mail = text.includes('[[dav]]') ? text.slice(0, text.indexOf('[[dav]]')) : text;
  return [...mail.matchAll(/^id = "([^"]+)"/gm)].map((found) => found[1]);
}

async function openAccounts(page) {
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  return settings;
}

test('accounts: moved up and down in Settings, the sidebar follows, the file keeps the order', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  const settings = await openAccounts(page);
  const names = () => settings.locator('.account-row .setting-label').allTextContents();
  expect(await names()).toEqual(['Work', 'Personal', 'Club', 'Cloud']);
  // The ends cannot move further out.
  await expect(settings.getByRole('button', { name: 'Move Work up' })).toBeDisabled();
  await expect(settings.getByRole('button', { name: 'Move Club down' })).toBeDisabled();
  await shoot(page, 'settings-account-order');

  // By keyboard: focus stays with the button, so it can be pressed again.
  const clubUp = settings.getByRole('button', { name: 'Move Club up' });
  await clubUp.focus();
  await page.keyboard.press('Enter');
  await expect.poll(names).toEqual(['Work', 'Club', 'Personal', 'Cloud']);
  await expect(clubUp).toBeFocused();
  await page.keyboard.press('Enter');
  await expect.poll(names).toEqual(['Club', 'Work', 'Personal', 'Cloud']);
  // At the top now: the focus goes to the button that still works.
  await expect(settings.getByRole('button', { name: 'Move Club up' })).toBeDisabled();
  await expect(settings.getByRole('button', { name: 'Move Club down' })).toBeFocused();
  for (const call of app.bridge.callsOf('move_account')) expect(call.error).toBeUndefined();
  expect(app.bridge.callsOf('move_account')).toHaveLength(2);
  await expect.poll(() => savedOrder(testInfo)).toEqual(['Club', 'Work', 'Personal']);

  await settings.getByRole('button', { name: 'Move Work down' }).click();
  await expect.poll(names).toEqual(['Club', 'Personal', 'Work', 'Cloud']);
  await expect.poll(() => savedOrder(testInfo)).toEqual(['Club', 'Personal', 'Work']);

  // The sidebar lists the accounts in that order.
  await settings.getByRole('button', { name: 'Close settings' }).click();
  const headers = sidebar(page).getByRole('button', { name: /(Club POP3|Personal|Work)$/ });
  await expect(headers).toHaveText([/Club/, /Personal/, /Work/]);
});

test('accounts: the calendar for invitations is chosen per mail account and offered first', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  const settings = await openAccounts(page);
  const row = (name) => settings.locator('.account-row').filter({ hasText: name });
  await row('Work').getByRole('button', { name: 'Edit' }).click();
  const form = dialog(page);
  const select = form.getByRole('combobox', { name: 'Calendar for invitations' });
  await expect(select).toBeVisible();
  await expect(select.locator('option:checked')).toHaveText('Default calendar');
  // Only calendars of the DAV accounts, not address books.
  await expect(select.locator('option')).toHaveText(['Default calendar', 'Personal · Cloud', 'Rowing club · Cloud', 'Work · Cloud']);
  await shoot(page, 'settings-invitation-calendar');
  await select.selectOption({ label: 'Work · Cloud' });
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toBeHidden();
  expect(app.bridge.callsOf('set_invitation_calendar').at(-1).error).toBeUndefined();
  await expect.poll(() => accountsFile(testInfo))
    .toMatch(/\[account\.invitation_calendar\]\s+account = "Cloud"\s+href = ".*\/work"/);

  // Opened again it shows the choice; another account has none.
  await row('Work').getByRole('button', { name: 'Edit' }).click();
  await expect(select.locator('option:checked')).toHaveText('Work · Cloud');
  await form.getByRole('button', { name: 'Cancel' }).click();
  await row('Personal').getByRole('button', { name: 'Edit' }).click();
  await expect(select.locator('option:checked')).toHaveText('Default calendar');
  await form.getByRole('button', { name: 'Cancel' }).click();
  await settings.getByRole('button', { name: 'Close settings' }).click();

  // An invitation that arrived in Work offers that calendar first.
  await openMessage(page, 'Invitation: Atlas: client presentation');
  const picker = page.getByRole('combobox', { name: 'Calendar for the event' });
  await expect(picker.locator('option:checked')).toContainText('Work');
  await shoot(page, 'invitation-account-calendar');

  // Back to the default calendar: the choice leaves the file.
  const again = await openAccounts(page);
  await again.locator('.account-row').filter({ hasText: 'Work' }).getByRole('button', { name: 'Edit' }).click();
  await select.selectOption({ label: 'Default calendar' });
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toBeHidden();
  await expect.poll(() => accountsFile(testInfo)).not.toContain('invitation_calendar');
});
