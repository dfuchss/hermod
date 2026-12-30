// Flow 5: settings, remote images, signed and encrypted mail, offline and the toasts.
import { existsSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { outputDir } from '../support/paths.js';
import { dialog, mailbox, messageList, openMessage, reader, row, waitForInbox } from '../support/ui.js';

const SECTIONS = ['General', 'Accounts', 'Identities', 'Signatures', 'Rules', 'Storage', 'Security', 'Remote images'];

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
  const firstRow = row(page, /revised floor plan/);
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

test('settings: a login that fails saves nothing until the check is skipped', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  await settings.locator('.account-row').filter({ hasText: 'Work' }).getByRole('button', { name: 'Edit' }).click();
  const form = dialog(page);
  const skip = form.getByRole('button', { name: 'Save without checking' });
  await expect(skip).toBeHidden();

  // The demo's incoming server refuses the password "wrong".
  await form.getByLabel('Password', { exact: true }).fill('wrong');
  await form.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(form.locator('.form-error'))
    .toContainText('The incoming mail server refused the user name or password');
  await shoot(page, 'settings-edit-login-refused');
  expect(app.bridge.callsOf('update_account')).toHaveLength(0);

  await skip.click();
  await expect(form).toBeHidden();
  expect(app.bridge.callsOf('check_account_edit')).toHaveLength(1);
  expect(app.bridge.callsOf('update_account')).toHaveLength(1);
});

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
  // Unix permissions: Windows files carry none.
  if (process.platform !== 'win32') expect(statSync(file).mode & 0o777).toBe(0o600);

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

test('settings: signatures are added, renamed, deleted and chosen per identity', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  const nav = settings.getByRole('navigation', { name: 'Settings sections' });
  await nav.getByRole('button', { name: 'Signatures' }).click();
  const cards = settings.locator('.signature-card');
  // The demo's two.
  await expect(cards).toHaveCount(2);
  await expect(cards.nth(0).getByLabel('Name')).toHaveValue('Studio');
  await expect(cards.nth(1).getByLabel('Name')).toHaveValue('Short');

  // Rename one, delete one, add one (Markdown characters stay plain text).
  await cards.nth(1).getByLabel('Name').fill('Initials');
  await cards.nth(0).getByRole('button', { name: 'Delete' }).click();
  await expect(cards).toHaveCount(1);
  await settings.getByRole('button', { name: 'Add signature' }).click();
  await cards.nth(1).getByLabel('Name').fill('Club');
  await cards.nth(1).getByLabel('Text').fill('Robin\n**Rowing** club');
  await shoot(page, 'settings-signatures');
  await settings.getByRole('button', { name: 'Save signatures' }).click();
  await expect(page.getByText('Signatures saved')).toBeVisible();
  const saved = app.bridge.callsOf('set_signatures').at(-1);
  expect(saved.error).toBeUndefined();
  const club = saved.ok.find((signature) => signature.name === 'Club');
  expect(club.id).toBe('s3');

  // A name is needed.
  await settings.getByRole('button', { name: 'Add signature' }).click();
  await cards.nth(2).getByLabel('Text').fill('Nameless');
  await settings.getByRole('button', { name: 'Save signatures' }).click();
  await expect(settings.getByRole('alert').filter({ hasText: 'every signature needs a name' })).toBeVisible();
  await cards.nth(2).getByRole('button', { name: 'Delete' }).click();

  // The Work address uses Club for new mail and Initials for replies.
  await nav.getByRole('button', { name: 'Identities' }).click();
  const card = settings.locator('.identity-card').first();
  await card.getByRole('combobox', { name: 'Signature for new mail' }).selectOption({ label: 'Club' });
  await card.getByRole('combobox', { name: 'Signature for replies' }).selectOption({ label: 'Initials' });
  await shoot(page, 'settings-identity-signatures');
  await settings.getByRole('button', { name: 'Save identities' }).click();
  await expect(page.getByText('Identities saved')).toBeVisible();

  const file = accountsFile(testInfo);
  const text = readFileSync(file, 'utf8');
  expect(text).toContain('[[signature]]');
  expect(text).toContain('name = "Initials"');
  expect(text).toContain('name = "Club"');
  expect(text).not.toContain('Studio');
  expect(text).toContain('new_mail_signature = "s3"');
  expect(text).toContain('reply_signature = "s2"');
  // Unix permissions: Windows files carry none.
  if (process.platform !== 'win32') expect(statSync(file).mode & 0o777).toBe(0o600);

  // New mail from Work starts with Club, as plain text.
  await settings.getByRole('button', { name: 'Close settings' }).click();
  await page.keyboard.press('c');
  const compose = await app.compose();
  await expect(compose.getByRole('combobox', { name: 'Signature' })).toHaveValue('s3');
  await expect(compose.getByRole('textbox', { name: 'Message (Markdown)' }))
    .toHaveValue('\n\n-- \nRobin  \n\\*\\*Rowing\\*\\* club\n');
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
  await settings.getByText('Advanced: key by fingerprint').click();
  const key = settings.getByRole('textbox', { name: 'Key fingerprint' });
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
  if (process.platform === 'win32') expect(existsSync(file)).toBe(true);
  else expect(existsSync(file) && statSync(file).mode & 0o777).toBe(0o600);
});

test('settings: the own OpenPGP key is picked from the keyring and set up again', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Security' }).click();
  const picker = settings.getByRole('combobox', { name: 'Own OpenPGP key' });
  await expect(picker).toHaveValue('');
  const robin = picker.locator('option', { hasText: 'Robin Vale <robin@larkspur.example>' });
  await expect(robin).toHaveCount(1);
  const fingerprint = await robin.getAttribute('value');
  expect(fingerprint).toMatch(/^[0-9A-F]{40,64}$/);
  await picker.selectOption(fingerprint);
  await expect.poll(() => app.bridge.callsOf('set_account_security').at(-1)?.args.security.signing_key)
    .toBe(fingerprint);
  await expect(settings.getByRole('button', { name: 'Back up secret key…' })).toBeEnabled();
  await shoot(page, 'settings-own-key');

  // The setup confirms the one key there is.
  await settings.getByRole('button', { name: 'Set up OpenPGP key…' }).click();
  const setup = dialog(page);
  await expect(setup.getByText('Hermod uses this key of your GnuPG keyring:')).toBeVisible();
  await expect(setup.getByRole('radio')).toBeChecked();
  await setup.getByRole('button', { name: 'Use this key' }).click();
  await expect(setup.getByRole('checkbox', { name: 'Sign new mail by default' })).toBeVisible();
  await setup.getByRole('button', { name: 'Use this key' }).click();
  await expect(setup).toBeHidden();
  const used = app.bridge.callsOf('use_own_key');
  expect(used).toHaveLength(1);
  expect(used[0].error).toBeUndefined();
  expect(used[0].args.choice.fingerprint).toBe(fingerprint);
  await expect(picker).toHaveValue(fingerprint);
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
  // The badges on the sender line: the signature badge is named by its full verdict.
  const badges = message.getByRole('group', { name: 'Signature and encryption' });
  const verdicts = [
    [/site meeting moved/, badges.getByRole('button', { name: /^Verified .* signature/ }), 'security-verified'],
    [/Load calculations/, badges.getByRole('button', { name: /^Unverified .* signature/ }), 'security-unverified'],
    [/Scheduled maintenance/, badges.getByRole('button', { name: /^Invalid .* signature/ }), 'security-invalid'],
    [/Encrypted: tender figures/, badges.getByText('Encrypted', { exact: true }), 'security-encrypted'],
  ];
  // A click on the signature badge opens its details under the header.
  await openMessage(page, /site meeting moved/);
  await verdicts[0][1].click();
  await expect(message.getByRole('region', { name: 'Signature details' })).toBeVisible();
  for (const [subject, verdict, shot] of verdicts) {
    await openMessage(page, subject);
    await expect(verdict).toBeVisible({ timeout: 15_000 });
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
    // The header's name is the connection's state, the account, then any queued changes.
    .getByRole('button', { name: /^(Online|Offline|Connecting…|Not connected yet|Password rejected)\s*Work(?![a-z])/ });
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

test('adding another account fills in the name the first one sends with', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();
  await settings.getByRole('button', { name: 'Add account' }).click();
  const form = dialog(page);
  await form.getByLabel('Email address').first().fill('robin@studio.example');
  await form.getByRole('button', { name: 'Enter settings manually' }).click();
  await expect(form.getByLabel('Your name')).toHaveValue('Robin Vale');
});
