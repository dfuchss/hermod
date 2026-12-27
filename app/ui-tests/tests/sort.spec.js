// Sorting and filtering a mailbox's list. Above the reader the text column headers sort (a
// second click turns the order round) and the icon headers (unread, flag, attachment) filter;
// beside the reader a compact control under the search box does both. The order is saved for
// every mailbox and survives a reload; the filter lasts from folder to folder, unsaved. In
// Sent the From column is To and sorts by recipient. A click on a row's dot or flag marks that
// message only. Search hits keep their own order and are not filtered.
import { test, expect } from '../support/fixtures.js';
import { mailbox, messageList, textCell, waitForInbox } from '../support/ui.js';

const header = (page, name) => messageList(page).getByRole('columnheader', { name, exact: true });
const headerButton = (page, name) => header(page, name).getByRole('button');
const sortControl = (page) => page.getByRole('combobox', { name: 'Sort by' });
const direction = (page) => page.getByRole('button', { name: /^Order:/ });
const filterHint = (page) => page.locator('.list-toolbar .list-filter-hint');
const savedSort = (app) => app.bridge.callsOf('set_mail_layout').at(-1)?.args.messageSort;
const rowOf = (page, id) => messageList(page).locator(`.message-row[data-id="${id}"]`);
const cellOf = (page, id, at) => rowOf(page, id).getByRole('gridcell').nth(at);

/** Lower case without accents, as the list compares names and subjects. */
const fold = (text) => text.normalize('NFD').replace(/[̀-ͯ]/g, '').toLowerCase();

/** A subject without its `Re:`, `Fwd:`, `AW:` ... */
function subjectKey(subject) {
  let rest = subject.trim();
  for (;;) {
    const prefix = rest.match(/^(re|fwd?|aw|wg|sv|vs|antw|tr|rif|enc)\s*(\[\d+\]|\(\d+\))?\s*:/i);
    if (!prefix) return fold(rest.trim());
    rest = rest.slice(prefix[0].length).trim();
  }
}

/** The rows rendered at the top of the list, in list order, once their summaries are in. */
async function rendered(page) {
  await expect(messageList(page).locator('.message-row.placeholder')).toHaveCount(0);
  return messageList(page).locator('.message-row').evaluateAll((elements) => elements
    .map((row) => ({
      index: Number(row.getAttribute('aria-rowindex')),
      id: row.getAttribute('data-id'),
      from: row.querySelector('.sender')?.textContent.trim() ?? '',
      subject: row.querySelector('.subject')?.textContent.trim() ?? '',
      unread: row.classList.contains('unread'),
      flagged: row.querySelector('.flag-toggle.on') !== null,
      attachments: row.querySelector('[aria-label="Has attachments"]') !== null,
    }))
    .sort((first, second) => first.index - second.index));
}

/** Like [`rendered`], for a list long enough to tell orders apart. */
async function listed(page) {
  await expect(messageList(page).locator('.message-row').first()).toBeVisible();
  const rows = await rendered(page);
  expect(rows.length).toBeGreaterThan(3);
  return rows;
}

/** How many messages the list has (not only those rendered), without the header row. */
async function listLength(page) {
  return Number(await messageList(page).getAttribute('aria-rowcount')) - 1;
}

/** Whether `keys` never go down (or, `descending`, never up). */
function inOrder(keys, descending) {
  return keys.every((key, at) => at === 0 || (descending ? keys[at - 1] >= key : keys[at - 1] <= key));
}

/** The subject keys of the listed rows that have a subject of their own. */
const subjects = (rows) => rows
  .map((row) => row.subject)
  .filter((subject) => subject !== '(no subject)' && subject !== 'Encrypted subject')
  .map(subjectKey);

test('the column headers sort the list, a second click turns it round, and it is kept', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  // Newest first until something else is chosen; nothing saved for it. No sort menu above
  // the reader: the headers sort.
  await expect(header(page, 'Date')).toHaveAttribute('aria-sort', 'descending');
  await expect(header(page, 'Subject')).not.toHaveAttribute('aria-sort');
  await expect(sortControl(page)).toHaveCount(0);
  expect(app.bridge.callsOf('set_mail_layout')).toHaveLength(0);
  const byDate = await listed(page);

  await headerButton(page, 'Subject').click();
  await expect(header(page, 'Subject')).toHaveAttribute('aria-sort', 'ascending');
  await expect(header(page, 'Date')).not.toHaveAttribute('aria-sort');
  await expect.poll(() => savedSort(app)).toEqual({ key: 'subject', descending: false });
  await expect.poll(async () => inOrder(subjects(await listed(page)), false)).toBe(true);
  const ascending = await listed(page);
  expect(ascending.map((row) => row.id)).not.toEqual(byDate.map((row) => row.id));

  await headerButton(page, 'Subject').click();
  await expect(header(page, 'Subject')).toHaveAttribute('aria-sort', 'descending');
  await expect.poll(() => savedSort(app)).toEqual({ key: 'subject', descending: true });
  await expect.poll(async () => inOrder(subjects(await listed(page)), true)).toBe(true);

  // The keyboard: a header is a button; j moves to the next row of the new order.
  await headerButton(page, 'From').focus();
  await page.keyboard.press('Enter');
  await expect(header(page, 'From')).toHaveAttribute('aria-sort', 'ascending');
  await expect.poll(async () => inOrder((await listed(page)).map((row) => fold(row.from)), false))
    .toBe(true);
  const byFrom = await listed(page);
  await textCell(rowOf(page, byFrom[0].id)).click();
  await page.keyboard.press('j');
  const selected = messageList(page).locator('.message-row[aria-selected="true"]');
  await expect(selected).toHaveCount(1);
  await expect(selected).toHaveAttribute('data-id', byFrom[1].id);

  // Kept across a reload, for every mailbox.
  await page.reload();
  await expect(header(page, 'From')).toHaveAttribute('aria-sort', 'ascending', { timeout: 30_000 });
  await expect.poll(async () => (await listed(page)).map((row) => row.id))
    .toEqual(byFrom.map((row) => row.id));

  // The date header sorts newest first again. The icon headers do not sort.
  await headerButton(page, 'Date').click();
  await expect(header(page, 'Date')).toHaveAttribute('aria-sort', 'descending');
  await expect.poll(() => savedSort(app)).toEqual({ key: 'date', descending: true });
  await expect.poll(async () => (await listed(page)).map((row) => row.id))
    .toEqual(byDate.map((row) => row.id));
  for (const name of ['Unread', 'Flagged', 'Attachments', 'Answered']) {
    await expect(header(page, name)).not.toHaveAttribute('aria-sort');
  }
});

test('in Sent the From column is To: it names the recipients and sorts by them', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Work', 'Sent').click();
  await expect(header(page, 'To')).toBeVisible({ timeout: 30_000 });
  await expect(header(page, 'From')).toHaveCount(0);
  await headerButton(page, 'To').click();
  await expect(header(page, 'To')).toHaveAttribute('aria-sort', 'ascending');
  // Saved as the correspondent column: the Inbox then sorts by sender.
  await expect.poll(() => savedSort(app)).toEqual({ key: 'from', descending: false });
  const recipient = (row) => fold(row.from.replace(/ \+\d+$/, ''));
  await expect.poll(async () => inOrder((await rendered(page)).map(recipient), false)).toBe(true);
  await mailbox(page, 'Work', 'Inbox').click();
  await expect(header(page, 'From')).toHaveAttribute('aria-sort', 'ascending', { timeout: 30_000 });
});

test('search hits keep their order: the headers and filters rest', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await headerButton(page, 'Unread').click();
  await expect(filterHint(page)).toHaveText('Filtered: unread');
  const search = page.getByRole('combobox', { name: 'Search mail' });
  await search.fill('plan');
  await search.press('Enter');
  await expect(headerButton(page, 'Subject')).toBeDisabled();
  await expect(header(page, 'Date')).not.toHaveAttribute('aria-sort');
  // Search hits are not filtered: the filter rests and says nothing.
  await expect(headerButton(page, 'Unread')).toBeDisabled();
  await expect(headerButton(page, 'Unread')).toHaveAttribute('aria-pressed', 'false');
  await expect(filterHint(page)).toHaveCount(0);
  await search.press('Escape');
  await expect(headerButton(page, 'Subject')).toBeEnabled();
  await expect(headerButton(page, 'Unread')).toHaveAttribute('aria-pressed', 'true');
  await expect(filterHint(page)).toHaveText('Filtered: unread');
});

test('the icon headers filter the list, several together, from folder to folder', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const total = await listLength(page);
  const unread = headerButton(page, 'Unread');
  await expect(unread).toHaveAttribute('aria-pressed', 'false');
  await expect(unread).toHaveAttribute('data-tooltip', 'Show only unread messages');
  await expect(filterHint(page)).toHaveCount(0);

  await unread.click();
  await expect(unread).toHaveAttribute('aria-pressed', 'true');
  await expect(unread).toHaveAttribute('data-tooltip', 'Showing only unread — click to show all');
  await expect(filterHint(page)).toHaveText('Filtered: unread');
  await expect.poll(async () => (await rendered(page)).every((row) => row.unread)).toBe(true);
  await expect.poll(() => listLength(page)).toBeLessThan(total);
  // A filter is neither an order nor saved.
  await expect(header(page, 'Date')).toHaveAttribute('aria-sort', 'descending');
  expect(app.bridge.callsOf('set_mail_layout')).toHaveLength(0);

  await headerButton(page, 'Flagged').click();
  await expect(headerButton(page, 'Flagged')).toHaveAttribute('aria-pressed', 'true');
  await expect(filterHint(page)).toHaveText('Filtered: unread, flagged');
  await expect.poll(async () => (await rendered(page)).every((row) => row.unread && row.flagged))
    .toBe(true);

  // All three: what is left has every mark; an empty list says why and offers all again.
  await headerButton(page, 'Attachments').click();
  await expect(filterHint(page)).toHaveText('Filtered: unread, flagged, with attachments');
  const showAll = messageList(page).getByRole('button', { name: 'Show all messages' });
  await expect.poll(async () => ((await listLength(page)) === 0
    ? showAll.isVisible()
    : (await rendered(page)).every((row) => row.unread && row.flagged && row.attachments)))
    .toBe(true);

  // Another folder keeps the filter.
  await mailbox(page, 'Work', 'Sent').click();
  await expect(header(page, 'To')).toBeVisible({ timeout: 30_000 });
  await expect(headerButton(page, 'Attachments')).toHaveAttribute('aria-pressed', 'true');
  await expect(filterHint(page)).toHaveText('Filtered: unread, flagged, with attachments');

  await mailbox(page, 'Work', 'Inbox').click();
  await expect(header(page, 'From')).toBeVisible({ timeout: 30_000 });
  for (const name of ['Unread', 'Flagged', 'Attachments']) {
    await headerButton(page, name).click();
    await expect(headerButton(page, name)).toHaveAttribute('aria-pressed', 'false');
  }
  await expect(filterHint(page)).toHaveCount(0);
  await expect.poll(() => listLength(page)).toBe(total);
});

test('a click on a row\'s dot or flag marks that message only; the unread list keeps it until the selection moves', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const read = (await listed(page)).find((row) => !row.unread);
  expect(read).toBeTruthy();
  const selected = messageList(page).locator('.message-row[aria-selected="true"]');

  // The dot: unread again, without selecting or opening it.
  await cellOf(page, read.id, 0).click();
  await expect(rowOf(page, read.id)).toHaveClass(/\bunread\b/);
  await expect(selected).toHaveCount(0);
  // The flag: on and off again; a double-click opens no window.
  await cellOf(page, read.id, 1).click();
  await expect(cellOf(page, read.id, 1)).toHaveClass(/\bon\b/);
  await cellOf(page, read.id, 1).dblclick();
  await expect(cellOf(page, read.id, 1)).toHaveClass(/\bon\b/);
  await cellOf(page, read.id, 1).click();
  await expect(cellOf(page, read.id, 1)).not.toHaveClass(/\bon\b/);
  await expect(selected).toHaveCount(0);

  // Only the unread: marked read there, it stays (no row vanishes under the pointer) until
  // another message is selected.
  await headerButton(page, 'Unread').click();
  await expect.poll(async () => (await rendered(page)).every((row) => row.unread)).toBe(true);
  await expect(rowOf(page, read.id)).toBeVisible();
  const other = (await rendered(page)).find((row) => row.id !== read.id);
  expect(other).toBeTruthy();
  await cellOf(page, read.id, 0).click();
  await expect(rowOf(page, read.id)).not.toHaveClass(/\bunread\b/);
  await expect(rowOf(page, read.id)).toBeVisible();
  await textCell(rowOf(page, other.id)).click();
  await expect(selected).toHaveAttribute('data-id', other.id);
  await expect(rowOf(page, read.id)).toHaveCount(0);
  // The selected one stays, read or not.
  await expect(rowOf(page, other.id)).toBeVisible();
});

test('beside the reader, the control by the title sorts and filters the list', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('ControlOrMeta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'General' }).click();
  await settings.getByRole('button', { name: 'Columns', exact: true }).click();
  await settings.getByRole('button', { name: 'Close settings' }).click();
  await waitForInbox(page);
  await expect(messageList(page).getByRole('columnheader')).toHaveCount(0);

  await expect(sortControl(page)).toHaveValue('date');
  await expect(sortControl(page).locator('option')).toHaveText(['Date', 'From', 'Subject']);
  await expect(direction(page)).toHaveAccessibleName('Order: newest first');
  await sortControl(page).selectOption('subject');
  await expect.poll(() => savedSort(app)).toEqual({ key: 'subject', descending: false });
  await expect(direction(page)).toHaveAccessibleName('Order: a to z');
  await expect.poll(async () => inOrder(subjects(await listed(page)), false)).toBe(true);

  await direction(page).click();
  await expect.poll(() => savedSort(app)).toEqual({ key: 'subject', descending: true });
  await expect(direction(page)).toHaveAccessibleName('Order: z to a');
  await expect.poll(async () => inOrder(subjects(await listed(page)), true)).toBe(true);

  // The layout is saved with the sort, not instead of it.
  expect(app.bridge.callsOf('set_mail_layout').at(-1).args.layout).toBe('columns');

  // The same filters as the headers above the reader.
  const filters = page.getByRole('group', { name: 'Show only' });
  const onlyUnread = filters.getByRole('button', { name: 'Unread' });
  await expect(onlyUnread).toHaveAttribute('aria-pressed', 'false');
  await onlyUnread.click();
  await expect(onlyUnread).toHaveAttribute('aria-pressed', 'true');
  await expect(filterHint(page)).toHaveText('Filtered: unread');
  await expect.poll(async () => (await rendered(page)).every((row) => row.unread)).toBe(true);
  await onlyUnread.click();
  await expect(filterHint(page)).toHaveCount(0);
});

test('Undo of a flag set on several messages leaves those that had it before', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const rows = await listed(page);
  const at = rows.findIndex((row, index) => !row.flagged && rows[index + 1]?.flagged === false);
  const [had, changed] = [rowOf(page, rows[at].id), rowOf(page, rows[at + 1].id)];
  const flagged = (message) => message.locator('.flag-toggle.on');
  await had.locator('.flag-toggle').click();
  await expect(flagged(had)).toHaveCount(1);

  await textCell(had).click();
  await page.keyboard.press('Shift+J');
  await expect(messageList(page).locator('.message-row[aria-selected="true"]')).toHaveCount(2);
  await page.keyboard.press('s');
  await expect(page.getByText('Flagged 2 messages')).toBeVisible();
  await expect(flagged(changed)).toHaveCount(1);
  await page.getByRole('button', { name: 'Undo' }).click();
  await expect(flagged(changed)).toHaveCount(0);
  await expect(flagged(had)).toHaveCount(1);
});
