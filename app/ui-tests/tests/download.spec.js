// Mail too large to download by itself (over 4 MB in the demo): the reader shows its size and
// a Download button instead of the body, and once downloaded the whole message.
import { test, expect, shoot } from '../support/fixtures.js';
import { mailbox, openMessage, reader, waitForInbox } from '../support/ui.js';

test('a too-large IMAP message is downloaded by hand', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Work', 'Projects').click();
  await openMessage(page, /Harbor site survey scans/);
  const offer = reader(page).getByRole('region', { name: 'Not downloaded' });
  await expect(offer).toContainText(/This message is \d+ MB, too large to download by itself/);
  await expect(reader(page)).not.toContainText('Here they are');
  await shoot(page, 'download-by-hand');

  await offer.getByRole('button', { name: /^Download \(\d+ MB\)$/ }).click();
  await expect(reader(page)).toContainText('Here they are, all of them in full resolution.', { timeout: 30_000 });
  await expect(offer).toBeHidden();
  await expect(reader(page)).toContainText('scans.zip');
});

test('a too-large POP3 message is listed and downloaded by hand', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Club POP3', 'Inbox').click();
  await openMessage(page, /Regatta photos in full resolution/);
  const offer = reader(page).getByRole('region', { name: 'Not downloaded' });
  await offer.getByRole('button', { name: /^Download \(\d+ MB\)$/ }).click();
  await expect(reader(page)).toContainText('Here they are, all of them in full resolution.', { timeout: 30_000 });
  await expect(offer).toBeHidden();
});
