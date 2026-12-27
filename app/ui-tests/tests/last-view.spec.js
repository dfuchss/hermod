// Hermod opens with the view it was closed with: the folder and its selected message, or the
// calendar. A reload of the page stands for a restart; the engine keeps the view in a file.
import { test, expect } from '../support/fixtures.js';
import { mailbox, messageList, reader, textCell, waitForInbox } from '../support/ui.js';

const rows = (page) => messageList(page).locator('.message-row[data-id]');
const selected = (page) => messageList(page).locator('.message-row[aria-selected="true"]');
const saved = (app) => app.bridge.callsOf('save_last_view').at(-1)?.args.view;

/** Opens Work's Atlas folder and its first message; gives the message's id. */
async function openAtlas(app) {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Work', 'Atlas').click();
  await expect(mailbox(page, 'Work', 'Atlas')).toHaveAttribute('aria-current', 'page');
  await expect.poll(() => saved(app)?.folder?.mailbox?.name).toBe('Projects/Atlas');
  await textCell(rows(page).first()).click();
  await expect(selected(page)).toHaveCount(1);
  const id = Number(await selected(page).getAttribute('data-id'));
  await expect.poll(() => saved(app)?.message).toBe(id);
  return id;
}

test('last view: the folder and its message are open again', async ({ app }) => {
  const page = app.main;
  const id = await openAtlas(app);
  const subject = await reader(page).getByRole('heading', { level: 2 }).innerText();
  await page.reload();
  await expect(mailbox(page, 'Work', 'Atlas')).toHaveAttribute('aria-current', 'page', { timeout: 30_000 });
  await expect(selected(page)).toHaveAttribute('data-id', String(id));
  await expect(reader(page).getByRole('heading', { level: 2 })).toHaveText(subject);
});

test('last view: a message that is gone leaves nothing selected', async ({ app }) => {
  const page = app.main;
  const id = await openAtlas(app);
  // Gone while Hermod was closed: the saved view still names it.
  const view = saved(app);
  await app.bridge.call('main', 'delete_messages', { ids: [id] });
  await expect.poll(() => saved(app)?.message).not.toBe(id);
  await app.bridge.call('main', 'save_last_view', { view });
  await page.reload();
  await expect(mailbox(page, 'Work', 'Atlas')).toHaveAttribute('aria-current', 'page', { timeout: 30_000 });
  await expect(rows(page).first()).toBeVisible();
  await expect(messageList(page).locator(`.message-row[data-id="${id}"]`)).toHaveCount(0);
  await expect(selected(page)).toHaveCount(0);
  await expect(page.getByText('No message selected')).toBeVisible();
  await expect(page.locator('.toast')).toHaveCount(0);
});

test('last view: the calendar is open again', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(page.getByRole('region', { name: 'Calendar' })).toBeVisible();
  await expect.poll(() => saved(app)?.screen).toBe('calendar');
  await page.reload();
  await expect(page.getByRole('region', { name: 'Calendar' })).toBeVisible({ timeout: 30_000 });
});
