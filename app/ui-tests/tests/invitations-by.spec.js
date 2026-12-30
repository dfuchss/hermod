// Flow: who sends invitations and answers, per calendar account. The demo's server does not
// schedule, so Automatic leaves the answer to Hermod; set to the calendar server, the
// invitation card and the event editor say the server sends it, and the choice is saved.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, openMessage, reader, waitForInbox } from '../support/ui.js';

const card = (page) => reader(page).getByRole('region', { name: 'Invitation' });
const calendar = (page) => page.getByRole('region', { name: 'Calendar' });

test('invitations: the account chooses who sends answers, and the card says who', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /Atlas: client presentation/);
  await expect(card(page).getByText('Hermod will email your answer.')).toBeVisible();

  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  await settings.locator('.account-row').filter({ hasText: 'Cloud' }).getByRole('button', { name: 'Edit' }).click();
  const form = dialog(page);
  const choice = form.getByRole('combobox', { name: 'Invitations and replies sent by' });
  await expect(choice).toHaveValue('automatic');
  await expect(form.getByText('A change applies to new events and new replies')).toBeVisible();
  await choice.selectOption('server');
  await shoot(page, 'settings-invitations-by');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toBeHidden();
  expect(app.bridge.callsOf('update_dav_account').at(-1).error).toBeUndefined();
  const file = join(outputDir, 'run', testInfo.testId, 'hermod-demo', 'accounts.toml');
  const text = readFileSync(file, 'utf8');
  expect(text.slice(text.indexOf('[[dav]]'))).toContain('invitations_by = "server"');
  await settings.locator('.account-row').filter({ hasText: 'Cloud' }).getByRole('button', { name: 'Edit' }).click();
  await expect(choice).toHaveValue('server');
  await expect(form.getByText('This server does not send invitations or replies')).toBeVisible();
  await form.getByRole('button', { name: 'Cancel' }).click();
  await settings.getByRole('button', { name: 'Close settings' }).click();

  // The invitation is not in the calendar yet: the server answers, but not a decline.
  await openMessage(page, /Atlas: client presentation/);
  await expect(card(page).getByText(/^Your calendar server will send your answer\. Hermod will email a decline/))
    .toBeVisible();
  await shoot(page, 'invitation-answered-by-server');

  // The stored invitation in the calendar: its server sends the answer.
  await page.getByRole('button', { name: 'Calendar' }).click();
  await calendar(page).getByRole('group', { name: 'View' }).getByRole('button', { name: 'List' }).click();
  await calendar(page).getByText('Atlas weekly sync').first().click();
  const editor = dialog(page);
  await expect(editor.getByText('Your calendar server will send your answer.')).toBeVisible();
  await editor.getByRole('button', { name: 'Accept' }).click();
  await expect(page.getByText('Accepted; your calendar server sends the reply')).toBeVisible();
  expect(app.bridge.callsOf('respond_to_event').at(-1).error).toBeUndefined();
});
