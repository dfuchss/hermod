// Flow 1: from the welcome page to a first account in the sidebar.
//
// The add-account dialog is being reworked (server autodiscovery, an email-first step): the
// form filling lives in `fillAccountForm` alone, to be updated with it.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, sidebar } from '../support/ui.js';

test.use({ view: 'welcome' });

/**
 * Fills the add-account dialog: the address first, then the settings by hand (the demo has
 * no server to discover). Fields the dialog filled in from the address are kept.
 */
async function fillAccountForm(form, account) {
  await form.getByLabel('Email address').first().fill(account.email);
  await form.getByRole('button', { name: 'Enter settings manually' }).click();
  const fields = [
    ['Account name', account.name], ['Server', account.host], ['User name', account.email],
    ['Password', 'demo password'], ['Your name', 'Robin Vale'], ['Email address', account.email],
    ['SMTP server', account.smtp],
  ];
  for (const [label, value] of fields) {
    const field = form.getByLabel(label, { exact: true }).first();
    await expect(field).toBeVisible();
    if (!(await field.inputValue())) await field.fill(value);
  }
}

test('welcome, add an account, see it in the sidebar', async ({ app }) => {
  const page = app.main;
  await expect(page.getByRole('heading', { name: 'Welcome to Hermod' })).toBeVisible();
  await shoot(page, 'accounts-welcome');

  await page.getByRole('button', { name: /Add (an )?account/ }).first().click();
  const form = dialog(page);
  await expect(form).toBeVisible();
  await shoot(page, 'accounts-add-dialog');
  await fillAccountForm(form, {
    name: 'Studio', host: 'imap.studio.example', email: 'robin@studio.example',
    smtp: 'smtp.studio.example',
  });
  await shoot(page, 'accounts-add-filled');
  await form.getByRole('button', { name: 'Add account' }).click();

  await expect(form).toBeHidden();
  await expect(sidebar(page).getByRole('button', { name: /Studio$/ })).toBeVisible();
  await expect(sidebar(page).getByRole('button', { name: /^Inbox/ })).toBeVisible();
  const added = app.bridge.callsOf('add_account');
  expect(added).toHaveLength(1);
  expect(added[0].error).toBeUndefined();
  await shoot(page, 'accounts-added');
});
