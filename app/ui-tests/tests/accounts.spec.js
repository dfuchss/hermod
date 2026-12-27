// Flow 1: from the welcome page to a first account in the sidebar.
//
// The add-account dialog is being reworked (server autodiscovery, an email-first step): the
// form filling lives in `fillAccountForm` alone, to be updated with it.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, sidebar, skipIntro } from '../support/ui.js';

test.use({ view: 'welcome' });

// The intro opens first (tests/intro.spec.js); these flows start from the welcome page.
test.beforeEach(async ({ app }) => {
  await skipIntro(app.main);
});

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

  // No key in the keyring for the new address: the dialog offers to make one.
  await expect(form.getByRole('heading', { name: 'Your OpenPGP key' })).toBeVisible();
  await expect(form.getByRole('button', { name: /Create a key/ })).toBeVisible();
  await expect(form.getByRole('button', { name: /Import a key file/ })).toBeVisible();
  await shoot(page, 'accounts-key-offer');
  await form.getByRole('button', { name: 'Skip' }).click();

  await expect(form).toBeHidden();
  await expect(sidebar(page).getByRole('button', { name: /robin@studio\.example$/ })).toBeVisible();
  await expect(sidebar(page).getByRole('button', { name: /^Inbox/ })).toBeVisible();
  const added = app.bridge.callsOf('add_account');
  expect(added).toHaveLength(1);
  expect(added[0].error).toBeUndefined();
  await shoot(page, 'accounts-added');
});

test('add an account without a key, create one and choose how its mail starts', async ({ app }) => {
  const page = app.main;
  await page.getByRole('button', { name: /Add (an )?account/ }).first().click();
  const form = dialog(page);
  await fillAccountForm(form, {
    name: 'Atelier', host: 'imap.atelier.example', email: 'robin@atelier.example',
    smtp: 'smtp.atelier.example',
  });
  await form.getByRole('button', { name: 'Add account' }).click();
  await form.getByRole('button', { name: /Create a key/ }).click();

  // The user ID and the expiry (two years unless changed); GnuPG asks for the passphrase.
  await expect(form.getByLabel('Name', { exact: true })).toHaveValue('Robin Vale');
  await expect(form.getByRole('combobox', { name: 'Address' })).toHaveValue('robin@atelier.example');
  await expect(form.getByRole('combobox', { name: 'Expires after' })).toHaveValue('1');
  await expect(form.getByText("Hermod never sees it")).toBeVisible();
  await shoot(page, 'accounts-key-create');
  await form.getByRole('button', { name: 'Create key' }).click();

  // Signing is offered, encryption stays off unless chosen.
  await expect(form.getByText('Robin Vale <robin@atelier.example>')).toBeVisible();
  await expect(form.getByRole('checkbox', { name: 'Sign new mail by default' })).toBeChecked();
  await expect(form.getByRole('checkbox', { name: /Encrypt new mail by default/ })).not.toBeChecked();
  await shoot(page, 'accounts-key-created');
  await form.getByRole('button', { name: 'Use this key' }).click();
  await expect(form).toBeHidden();

  const created = app.bridge.callsOf('create_own_key');
  expect(created).toHaveLength(1);
  expect(created[0].error).toBeUndefined();
  expect(created[0].args.key).toMatchObject({ email: 'robin@atelier.example', expires_in_days: 730 });
  const used = app.bridge.callsOf('use_own_key');
  expect(used).toHaveLength(1);
  expect(used[0].error).toBeUndefined();
  expect(used[0].args.choice).toMatchObject({ sign_by_default: true, encrypt_by_default: false });
});

test('a failed login adds nothing until it works or the check is skipped', async ({ app }) => {
  const page = app.main;
  await page.getByRole('button', { name: /Add (an )?account/ }).first().click();
  const form = dialog(page);
  await fillAccountForm(form, {
    name: 'Atelier', host: 'imap.atelier.example', email: 'robin@atelier.example',
    smtp: 'smtp.offline.example',
  });
  const add = form.getByRole('button', { name: 'Add account' });
  const skip = form.getByRole('button', { name: 'Add without checking' });
  const failure = form.locator('.form-error');
  const password = form.getByLabel('Password', { exact: true });
  await expect(skip).toBeHidden();

  // The demo's incoming server refuses the password "wrong".
  await password.fill('wrong');
  await add.click();
  await expect(failure).toContainText('The incoming mail server refused the user name or password');
  await expect(skip).toBeVisible();
  await shoot(page, 'accounts-login-refused');

  // After an edit, only the checked way is left; now the sending server does not answer.
  await password.fill('demo password');
  await expect(skip).toBeHidden();
  await add.click();
  await expect(failure).toContainText("The sending server (SMTP) can't be reached");
  await expect(sidebar(page).getByRole('button', { name: /robin@atelier\.example$/ })).toHaveCount(0);

  await skip.click();
  await expect(form.getByRole('heading', { name: 'Your OpenPGP key' })).toBeVisible();
  await form.getByRole('button', { name: 'Skip' }).click();
  await expect(sidebar(page).getByRole('button', { name: /robin@atelier\.example$/ })).toBeVisible();
  // Two checks, and one adding once the check was skipped.
  expect(app.bridge.callsOf('check_account_login')).toHaveLength(2);
  expect(app.bridge.callsOf('add_account')).toHaveLength(1);
});
