// Flow 5: settings, remote images, signed and encrypted mail, offline and the toasts.
import { existsSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, mailbox, messageList, openMessage, reader, row, waitForInbox } from '../support/ui.js';

const SECTIONS = ['General', 'Accounts', 'Identities & signatures', 'Security', 'Remote images'];

test('settings: every section, density at once, remote-images list', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await expect(settings).toBeVisible();
  const nav = settings.getByRole('navigation', { name: 'Settings sections' });
  for (const section of SECTIONS) {
    await nav.getByRole('button', { name: section }).click();
    await expect(settings.getByRole('heading', { level: 2, name: section })).toBeVisible();
    await shoot(page, `settings-${section.toLowerCase().replace(/[^a-z]+/g, '-')}`);
  }

  // Density applies at once: the list rows get shorter.
  await nav.getByRole('button', { name: 'General' }).click();
  await settings.getByRole('button', { name: 'Close settings' }).click();
  const firstRow = messageList(page).getByRole('row').first();
  const comfortable = (await firstRow.boundingBox()).height;
  await page.keyboard.press('Meta+,');
  await settings.getByRole('button', { name: 'Compact' }).click();
  await expect(settings.getByRole('button', { name: 'Compact' })).toHaveAttribute('aria-pressed', 'true');
  await settings.getByRole('button', { name: 'Close settings' }).click();
  await expect.poll(async () => (await firstRow.boundingBox()).height).toBeLessThan(comfortable);
  await shoot(page, 'settings-compact-list');
  expect(app.bridge.callsOf('set_general_settings').at(-1).args.settings?.density ?? 'compact')
    .toMatch(/compact/i);
});

/** The demo's accounts file: under the throwaway TMPDIR the fixture gives the app. */
function accountsFile(testInfo) {
  return join(outputDir, 'run', testInfo.testId, 'hermod-demo', 'accounts.toml');
}

test('settings: edit a mail server and a DAV account, both saved to the accounts file', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  const accountRow = (name) => settings.locator('.account-row').filter({ hasText: name });
  await accountRow('Work').getByRole('button', { name: 'Edit' }).click();
  const form = dialog(page);
  await expect(form.getByRole('heading', { name: 'Edit Work' })).toBeVisible();
  const server = form.getByLabel('Server', { exact: true });
  const save = form.getByRole('button', { name: 'Save' });

  // A server outside the address's domain: the discovery warning, and no saving unconfirmed.
  await server.fill('imap.elsewhere.example');
  const warning = form.getByRole('alert').filter({ hasText: 'Your mail would go to imap.elsewhere.example' });
  await expect(warning).toBeVisible();
  await expect(save).toBeDisabled();
  await expect(form.getByText('Type the password again')).toBeVisible();
  await shoot(page, 'settings-edit-foreign-server');
  await form.getByRole('checkbox', { name: 'I trust imap.elsewhere.example' }).check();
  await expect(save).toBeEnabled();

  // Back inside the domain: nothing to confirm, but the password goes to a new server.
  await server.fill('mail.larkspur.example');
  await expect(warning).toBeHidden();
  await form.getByRole('combobox', { name: 'Security' }).first().selectOption('starttls');
  await expect(form.getByLabel('Port', { exact: true }).first()).toHaveValue('143');
  await form.getByLabel('SMTP user name').fill('robin.submit@larkspur.example');
  const password = form.getByLabel('Password', { exact: true });
  await expect(password).toHaveAttribute('required', '');
  await password.fill('demo password');
  await shoot(page, 'settings-edit-account');
  await save.click();
  await expect(form).toBeHidden();
  expect(app.bridge.callsOf('update_account').at(-1).error).toBeUndefined();

  const file = accountsFile(testInfo);
  let text = readFileSync(file, 'utf8');
  expect(text).toContain('host = "mail.larkspur.example"');
  expect(text).toMatch(/host = "mail\.larkspur\.example"\s+port = 143\s+security = "starttls"/);
  expect(text).toContain('username = "robin.submit@larkspur.example"');
  expect(text).not.toContain('demo password');
  expect(statSync(file).mode & 0o777).toBe(0o600);

  // Opened again, the form shows what was saved.
  await accountRow('Work').getByRole('button', { name: 'Edit' }).click();
  await expect(form.getByLabel('Server', { exact: true })).toHaveValue('mail.larkspur.example');
  await expect(form.getByLabel('SMTP user name')).toHaveValue('robin.submit@larkspur.example');
  await expect(form.getByRole('combobox', { name: 'Security' }).first()).toHaveValue('starttls');
  await form.getByRole('button', { name: 'Cancel' }).click();
  await expect(form).toBeHidden();

  // The DAV account: its calendars switched off, its (local test) server kept as it is.
  await accountRow('Cloud').getByRole('button', { name: 'Edit' }).click();
  await expect(form.getByRole('heading', { name: 'Edit Cloud' })).toBeVisible();
  const url = await form.getByLabel('Server URL').inputValue();
  await form.getByRole('checkbox', { name: 'Sync calendars' }).uncheck();
  await shoot(page, 'settings-edit-dav');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(form).toBeHidden();
  expect(app.bridge.callsOf('update_dav_account').at(-1).error).toBeUndefined();
  text = readFileSync(file, 'utf8');
  const dav = text.slice(text.indexOf('[[dav]]'));
  expect(dav).toContain('calendars = false');
  expect(dav).toContain(`url = "${url}"`);
  await accountRow('Cloud').getByRole('button', { name: 'Edit' }).click();
  await expect(form.getByRole('checkbox', { name: 'Sync calendars' })).not.toBeChecked();
  await form.getByRole('button', { name: 'Cancel' }).click();
});

test('settings: an account\'s keys and authserv-id are saved, a bad fingerprint is refused', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Security' }).click();
  await expect(settings.getByRole('heading', { name: 'S/MIME' })).toBeVisible();
  const authserv = settings.getByRole('textbox', { name: "Own server's authserv-id" });
  await authserv.fill('mx.larkspur.example');
  await authserv.press('Enter');
  await settings.getByRole('checkbox', { name: 'Encrypt with S/MIME' }).check();
  // Both saved before the next change (each save sends all the account's settings).
  const answered = () => app.bridge.callsOf('set_account_security').filter((call) => 'ok' in call || 'error' in call);
  await expect.poll(() => answered().length).toBe(2);
  const key = settings.getByRole('textbox', { name: 'Own OpenPGP key' });
  await key.fill('not a key');
  await key.press('Enter');
  await expect(page.getByText(/fingerprint of 40 or 64 hex digits/)).toBeVisible();
  await expect(key).toHaveValue('');
  await shoot(page, 'settings-security-accounts');
  const file = accountsFile(testInfo);
  const text = readFileSync(file, 'utf8');
  expect(text).toContain('authserv_id = "mx.larkspur.example"');
  expect(text).toContain('encrypt_by_default = true');
  expect(text).not.toContain('signing_key');
  expect(existsSync(file) && statSync(file).mode & 0o777).toBe(0o600);
});

test('remote images: load once, always for the sender, then in the settings list', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Personal', /^Inbox/).click();
  await openMessage(page, /Tidewater Dispatch/);
  const message = reader(page);
  const asHtml = () => message.getByRole('group', { name: 'Show the message as' })
    .getByRole('button', { name: 'HTML' }).click();
  await asHtml();
  await expect(message.getByText('Remote images blocked')).toBeVisible();
  await shoot(page, 'remote-images-blocked');
  await message.getByRole('button', { name: 'Load once' }).click();
  await expect(message.getByText('Remote images blocked')).toBeHidden();
  expect(app.bridge.callsOf('load_remote_images')).toHaveLength(1);

  // Again, and this time for good for the sender.
  await openMessage(page, /Sunday dinner/);
  await openMessage(page, /Tidewater Dispatch/);
  await asHtml();
  await message.getByRole('button', { name: 'Always for this sender' }).click();
  // The sender is listed, but its mail is not signed by its domain: a listed sender's images
  // load on their own only when the domain vouches for the mail.
  expect(app.bridge.callsOf('allow_remote_images').at(-1).error).toBeUndefined();
  await expect(message.getByText('Remote images blocked: sender not verified')).toBeVisible();
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('button', { name: 'Remote images' }).click();
  const list = settings.getByRole('region', { name: 'Remote images' });
  await expect(list).toContainText('tidewater');
  await shoot(page, 'remote-images-settings');
  await list.getByRole('button', { name: /^Remove/ }).first().click();
  await expect(list.getByText('No senders yet.')).toBeVisible();
});

test('signed and encrypted mail, and the key-changed warning', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const message = reader(page);
  const verdicts = [
    [/site meeting moved/, 'Verified signature', 'security-verified'],
    [/Load calculations/, 'Unverified signature', 'security-unverified'],
    [/Scheduled maintenance/, 'Invalid signature', 'security-invalid'],
    [/Encrypted: tender figures/, 'Encrypted', 'security-encrypted'],
  ];
  for (const [subject, verdict, shot] of verdicts) {
    await openMessage(page, subject);
    await expect(message.getByText(verdict, { exact: false }).first()).toBeVisible({ timeout: 15_000 });
    await shoot(page, shot);
  }
  // Locked until decrypted on request.
  await openMessage(page, /salary bands/);
  await expect(message.getByText('This message is encrypted')).toBeVisible();
  await shoot(page, 'security-locked');

  // Writing to Ines, whose pinned key changed: the compose window warns.
  await page.keyboard.press('c');
  const compose = await app.compose();
  await compose.getByRole('combobox', { name: 'To' }).fill('Ines Moreau <ines.moreau@ferrowpike.example>');
  await compose.getByRole('textbox', { name: 'Subject' }).click();
  await compose.getByRole('button', { name: /^Encrypt/ }).last().click();
  const keys = compose.getByRole('region', { name: 'Encryption keys' });
  await expect(keys).toContainText('Key changed', { timeout: 15_000 });
  await shoot(compose, 'security-key-changed');
});

test('offline indicator, queued changes and the toast stack', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  // The fake server does not go offline: the engine's event is played to the page.
  await page.evaluate(() => window.__hermodEmit('engine', {
    kind: 'connection-changed', account: 'Work', state: 'offline', retry_seconds: 30,
  }));
  const header = page.getByRole('navigation', { name: 'Accounts and mailboxes' })
    .getByRole('button', { name: /Work$/ });
  await expect(header).toHaveAccessibleName(/Offline/);
  await shoot(page, 'status-offline');

  // Three changes in a row: a stack of toasts, each with Undo.
  await openMessage(page, /Lunch on Friday/);
  await page.keyboard.press('s');
  await page.keyboard.press('u');
  await page.keyboard.press('e');
  await expect(page.getByRole('button', { name: 'Undo' })).not.toHaveCount(0);
  await shoot(page, 'status-toasts');
  await page.evaluate(() => window.__hermodEmit('engine', {
    kind: 'connection-changed', account: 'Work', state: 'online',
  }));
  await expect(header).toHaveAccessibleName(/Online/);
});
