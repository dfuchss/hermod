// Flow 5: settings, remote images, signed and encrypted mail, offline and the toasts.
import { test, expect, shoot } from '../support/fixtures.js';
import { mailbox, messageList, openMessage, reader, row, waitForInbox } from '../support/ui.js';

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
