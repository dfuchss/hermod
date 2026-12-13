// The context menu of the message list's rows: right-click, the context menu key or
// Shift+F10; it acts on the selection the row is part of, else on the row.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, mailbox, messageList, row, waitForInbox } from '../support/ui.js';

const menu = (page) => page.getByRole('menu', { name: 'Message actions' });
const item = (page, name) => menu(page).getByRole('menuitem', { name });

test('right-click a row: its actions, on that row', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await row(page, /site meeting moved/).click({ button: 'right' });
  await expect(menu(page)).toBeVisible();
  // The row is selected: what the menu does is what the reader shows.
  await expect(row(page, /site meeting moved/)).toHaveAttribute('aria-selected', 'true');
  await expect(menu(page).getByRole('menuitem')).toHaveText([
    /Open in new window/, /^\s*Reply(?! all)/, /Reply all/, /Forward/, /Mark as (read|unread)/, /^\s*Flag/, /Move to…/, /Archive/, /Delete/,
  ]);
  await expect(item(page, /Open in new window/)).toBeFocused();
  await shoot(page, 'row-menu');

  await item(page, /^Flag/).click();
  await expect(menu(page)).toHaveCount(0);
  await expect(row(page, /site meeting moved/).getByLabel('Flagged')).toBeVisible();

  // Move to… opens the folder picker for it.
  await row(page, /site meeting moved/).click({ button: 'right' });
  await item(page, /Move to…/).click();
  await expect(dialog(page).getByRole('heading', { name: 'Move message' })).toBeVisible();
  await dialog(page).getByRole('button', { name: 'Receipts' }).click();
  await expect(page.getByText('Moved to Receipts')).toBeVisible();
  await expect(row(page, /site meeting moved/)).toHaveCount(0);

  // Open in new window, and Delete.
  await row(page, /revised floor plan/).click({ button: 'right' });
  await item(page, /Open in new window/).click();
  await app.message();
  await row(page, /Load calculations/).click({ button: 'right' });
  await item(page, /Delete/).click();
  await expect(page.getByText('Moved to Trash')).toBeVisible();
  await expect(row(page, /Load calculations/)).toHaveCount(0);
});

test('the menu of a selected row acts on the whole selection', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await row(page, /revised floor plan/).getByRole('gridcell').first().click();
  await page.keyboard.press('Shift+J');
  await expect(messageList(page).getByRole('row', { selected: true })).toHaveCount(2);
  const second = messageList(page).getByRole('row', { selected: true }).nth(1);
  await second.click({ button: 'right' });
  // Several messages: nothing that answers or opens one of them.
  await expect(item(page, /Open in new window/)).toHaveCount(0);
  await expect(item(page, /^Reply/)).toHaveCount(0);
  await expect(messageList(page).getByRole('row', { selected: true })).toHaveCount(2);
  await item(page, /Archive/).click();
  await expect(page.getByText('Archived 2 messages')).toBeVisible();
  await expect(row(page, /revised floor plan/)).toHaveCount(0);

  // A row outside the selection: the menu selects it and acts on it alone.
  await row(page, /Load calculations/).getByRole('gridcell').first().click();
  await page.keyboard.press('Shift+J');
  await row(page, /Lunch on Friday/).click({ button: 'right' });
  await expect(messageList(page).getByRole('row', { selected: true })).toHaveCount(1);
  await expect(item(page, /Open in new window/)).toBeVisible();
});

test('the keyboard opens and works the menu; outside clicks and scrolling close it', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const target = row(page, /site meeting moved/);
  await target.getByRole('gridcell').first().click();
  await expect(target).toBeFocused();
  await page.keyboard.press('Shift+F10');
  await expect(item(page, /Open in new window/)).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(item(page, /^Reply(?! all)/)).toBeFocused();
  await page.keyboard.press('ArrowUp');
  await page.keyboard.press('ArrowUp');
  await expect(item(page, /Delete/)).toBeFocused();
  // The list's keys do nothing while it is open.
  await page.keyboard.press('j');
  await expect(target).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('Escape');
  await expect(menu(page)).toHaveCount(0);
  await expect(target).toBeFocused();

  // The context menu key; Enter presses the focused entry.
  await page.keyboard.press('ContextMenu');
  await expect(menu(page)).toBeVisible();
  for (let step = 0; step < 5; step += 1) await page.keyboard.press('ArrowDown');
  await expect(item(page, /^Flag/)).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(menu(page)).toHaveCount(0);
  await expect(target.getByLabel('Flagged')).toBeVisible();
  await expect(target).toBeFocused();

  // A click elsewhere closes it, and so does scrolling.
  await target.click({ button: 'right' });
  await page.mouse.click(5, 5);
  await expect(menu(page)).toHaveCount(0);
  await target.click({ button: 'right' });
  await page.mouse.wheel(0, 200);
  await expect(menu(page)).toHaveCount(0);
});

test('Archive is offered only where the mail can go to Archive', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await mailbox(page, 'Work', 'Archive').click();
  // A message row (the first row of the stacked layout is its column header row).
  await row(page, /Summer party photos/).click({ button: 'right' });
  await expect(item(page, /Archive/)).toBeDisabled();
  await expect(item(page, /Archive/)).toHaveAttribute('title', 'Already in Archive');
});
