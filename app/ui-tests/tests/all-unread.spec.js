// All unread: off until chosen in Settings → General, then one list of the unread mail of the
// accounts taking part, with their account and folder. What is read there stays until another
// folder is opened. Messages of several accounts are not moved together.
import { test, expect, shoot } from '../support/fixtures.js';
import { mailbox, messageList, sidebar, textCell, waitForInbox } from '../support/ui.js';

const entry = (page) => sidebar(page).getByRole('button', { name: /^All unread/ });
const settings = (page) => page.getByRole('region', { name: 'Settings' });
const rows = (page) => messageList(page).locator('.message-row[data-id]');
const rowOf = (page, id) => messageList(page).locator(`.message-row[data-id="${id}"]`);
const accountOf = (row) => row.locator('.account-name').innerText();
const count = async (page) => {
  const pill = entry(page).locator('.pill');
  return (await pill.count()) === 0 ? 0 : Number(await pill.innerText());
};

/** Switches All unread on in the settings and opens it. */
async function openAllUnread(page) {
  await waitForInbox(page);
  await expect(entry(page)).toHaveCount(0);
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await settings(page).getByRole('checkbox', { name: 'All unread' }).check();
  await expect(entry(page)).toBeVisible();
  await entry(page).click();
  await expect(entry(page)).toHaveAttribute('aria-current', 'page');
  await expect(rows(page).first()).toBeVisible();
}

test('all unread: accounts and folders in one list, a read message stays until another folder is opened', async ({ app }) => {
  const page = app.main;
  await openAllUnread(page);
  for (const name of ['Account', 'Folder']) {
    await expect(messageList(page).getByRole('columnheader', { name, exact: true })).toBeVisible();
  }
  await shoot(page, 'all-unread');
  const before = await count(page);
  const id = await rows(page).first().getAttribute('data-id');
  await textCell(rowOf(page, id)).click();
  await expect.poll(() => count(page)).toBe(before - 1);
  await expect(rowOf(page, id)).not.toHaveClass(/unread/);

  // Another message, then the settings: still there.
  await page.keyboard.press('j');
  await expect(rowOf(page, id)).toBeVisible();
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Close settings' }).click();
  await expect(rowOf(page, id)).toBeVisible();

  await mailbox(page, 'Work', 'Sent').click();
  await expect(messageList(page).getByRole('columnheader', { name: 'To', exact: true })).toBeVisible();
  await entry(page).click();
  await expect(rows(page).first()).toBeVisible();
  await expect(rowOf(page, id)).toHaveCount(0);
});

test('all unread: Move waits for messages of one account', async ({ app }) => {
  const page = app.main;
  await openAllUnread(page);
  const listed = await rows(page).all();
  const first = await accountOf(listed[0]);
  let other = null;
  for (const row of listed) {
    if (await accountOf(row) !== first) { other = await row.getAttribute('data-id'); break; }
  }
  test.skip(other === null, 'the rows in view are of one account');
  await textCell(listed[0]).click();
  await textCell(rowOf(page, other)).click({ modifiers: ['ControlOrMeta'] });
  const move = page.getByRole('button', { name: /^Move/ }).first();
  await expect(move).toBeDisabled();
  await page.keyboard.press('v');
  await expect(page.locator('dialog[open]')).toHaveCount(0);
});

test('all unread: an account left out, and switched off while it is open', async ({ app }) => {
  const page = app.main;
  await openAllUnread(page);
  const all = await count(page);
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await settings(page).getByRole('checkbox', { name: 'Work', exact: true }).uncheck();
  await expect.poll(() => count(page)).toBeLessThan(all);
  await expect.poll(() => app.bridge.callsOf('set_smart_inbox').at(-1)?.args.settings.leave_out).toEqual(['Work']);
  await settings(page).getByRole('checkbox', { name: 'All unread' }).uncheck();
  await expect(entry(page)).toHaveCount(0);
  await page.getByRole('button', { name: 'Close settings' }).click();
  await waitForInbox(page);
  await expect(mailbox(page, 'Work', 'Inbox')).toHaveAttribute('aria-current', 'page');
});
