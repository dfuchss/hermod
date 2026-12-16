// Flow 4: folders (context menu by mouse and keyboard, create/rename/delete, drag and drop)
// and search.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, mailbox, messageList, row, waitForInbox } from '../support/ui.js';

const folderMenu = (page) => page.getByRole('menu', { name: 'Folder actions' });

test('folder menu by right-click and by keyboard; create, rename, delete', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const receipts = mailbox(page, 'Work', 'Receipts');

  // Right-click: the menu, and Escape closes it.
  await receipts.click({ button: 'right' });
  await expect(folderMenu(page)).toBeVisible();
  await shoot(page, 'folders-context-menu');
  await page.keyboard.press('Escape');
  await expect(folderMenu(page)).toBeHidden();

  // Keyboard: Shift+F10 opens it with the first entry focused, arrows move, Escape gives the
  // focus back to the folder.
  await receipts.focus();
  await page.keyboard.press('Shift+F10');
  const menu = folderMenu(page);
  await expect(menu).toBeVisible();
  const items = menu.getByRole('menuitem');
  await expect(items.first()).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(items.nth(1)).toBeFocused();
  await page.keyboard.press('ArrowUp');
  await expect(items.first()).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(menu).toBeHidden();
  await expect(receipts).toBeFocused();

  // Create a folder inside Receipts with Enter on the first entry.
  await page.keyboard.press('Shift+F10');
  await expect(items.first()).toHaveText(/New folder inside/);
  await page.keyboard.press('Enter');
  const form = dialog(page);
  await expect(form.getByRole('heading', { name: 'New folder' })).toBeVisible();
  await form.getByLabel('Name').fill('Travel');
  await shoot(page, 'folders-create');
  await form.getByRole('button', { name: 'Create' }).click();
  await expect(form).toBeHidden();
  const travel = mailbox(page, 'Work', 'Travel');
  await expect(travel).toBeVisible();

  // Rename it.
  await travel.click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: /Rename/ }).click();
  await expect(form.getByRole('heading', { name: 'Rename folder' })).toBeVisible();
  await form.getByLabel('Name').fill('Trips');
  await form.getByRole('button', { name: 'Save' }).click();
  await expect(mailbox(page, 'Work', 'Trips')).toBeVisible();
  await expect(mailbox(page, 'Work', 'Travel')).toHaveCount(0);

  // A folder inside it.
  await mailbox(page, 'Work', 'Trips').click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: /New folder inside/ }).click();
  await form.getByLabel('Name').fill('Flights');
  await form.getByRole('button', { name: 'Create' }).click();
  await expect(form).toBeHidden();
  await expect(mailbox(page, 'Work', 'Flights')).toBeVisible();

  // Delete it with the folder inside, after the confirmation that says so.
  await mailbox(page, 'Work', 'Trips').click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: /Delete/ }).click();
  await expect(form.getByRole('heading', { name: /Delete “(Receipts\/)?Trips”/ })).toBeVisible();
  await expect(form).toContainText('It has 1 folder inside, which is deleted too.');
  await shoot(page, 'folders-delete');
  await form.getByRole('button', { name: 'Delete folder' }).click();
  await expect(mailbox(page, 'Work', 'Trips')).toHaveCount(0);
  await expect(mailbox(page, 'Work', 'Flights')).toHaveCount(0);

  // The inbox cannot be renamed.
  await mailbox(page, 'Work', /^Inbox/).click({ button: 'right' });
  await expect(folderMenu(page).getByRole('menuitem', { name: /Rename/ })).toBeDisabled();
  await page.keyboard.press('Escape');
});

test('drag a message onto a folder', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const message = row(page, /Lunch on Friday/);
  await message.dragTo(mailbox(page, 'Work', 'Receipts'));
  await expect(page.getByText('Moved to Receipts')).toBeVisible();
  await expect(row(page, /Lunch on Friday/)).toHaveCount(0);
  await mailbox(page, 'Work', 'Receipts').click();
  await expect(row(page, /Lunch on Friday/)).toBeVisible();
});

test('search: filter chips, scope, a too-long query, paging', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const box = page.getByRole('searchbox', { name: 'Search mail' });
  await page.keyboard.press('/');
  await expect(box).toBeFocused();
  await box.fill('is:flagged');
  await box.press('Enter');
  const chips = page.getByRole('list', { name: 'Filters' });
  await expect(chips.getByRole('button', { name: /Remove filter/ })).toHaveCount(1);
  await expect(row(page, /revised floor plan/)).toBeVisible();
  await expect(row(page, /site meeting moved/)).toHaveCount(0);
  await shoot(page, 'search-chips');

  // Scope: everywhere finds the Personal account's flagged mail too.
  const scope = page.getByRole('group', { name: 'Search in' });
  await scope.getByRole('button', { name: 'Everywhere' }).click();
  await expect(row(page, /Climbing on Thursday/)).toBeVisible();
  await scope.getByRole('button', { name: 'This folder' }).click();
  await expect(row(page, /Climbing on Thursday/)).toHaveCount(0);

  // Removing the chip clears the filter.
  await chips.getByRole('button', { name: /Remove filter/ }).click();
  await expect(chips.getByRole('button', { name: /Remove filter/ })).toHaveCount(0);

  // Too long: the error shows at the box.
  await box.fill('x'.repeat(600));
  await box.press('Enter');
  await expect(page.getByRole('alert')).toContainText('too long');
  await shoot(page, 'search-too-long');
  await box.fill('');
  await box.press('Escape');
  await expect(row(page, /revised floor plan/)).toBeVisible();
});

test('search as you type: no Enter, ArrowDown to the first hit, Ctrl+K and Ctrl+F to the box', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const box = page.getByRole('searchbox', { name: 'Search mail' });
  await page.keyboard.press('Control+K');
  await expect(box).toBeFocused();
  // Searched once typing pauses, without Enter.
  await box.pressSequentially('is:flagged');
  await expect(row(page, /revised floor plan/)).toBeVisible();
  await expect(row(page, /site meeting moved/)).toHaveCount(0);
  await box.press('ArrowDown');
  await expect(page.locator('.message-list .message-row').first()).toBeFocused();
  await page.keyboard.press('Control+F');
  await expect(box).toBeFocused();
  await box.press('Escape');
  await expect(row(page, /site meeting moved/)).toBeVisible();
});

test.describe('paging', () => {
  test.use({ demoEnv: { HERMOD_DEMO_SITE_LOG: '450' } });

  test('a long mailbox and a long search load page by page', async ({ app }) => {
    const page = app.main;
    await waitForInbox(page);
    await mailbox(page, 'Work', 'Archive').click();
    const list = messageList(page);
    // Newest first: the last entry on top, the first one (the oldest) on the third page,
    // which scrolling down loads.
    await expect(row(page, /entry 450(?!\d)/)).toBeVisible({ timeout: 30_000 });
    await expect(async () => {
      await list.evaluate((grid) => {
        const scroller = grid.querySelector('.message-list') ?? grid;
        scroller.scrollTop = scroller.scrollHeight;
      });
      await expect(row(page, /entry 1(?!\d)/)).toBeVisible({ timeout: 1000 });
    }).toPass({ timeout: 30_000 });
    await shoot(page, 'paging-mailbox-end');

    // A search with more than a page of hits (from the inbox: a search first lists as many
    // hits as the list showed before).
    await mailbox(page, 'Work', /^Inbox/).click();
    await expect(row(page, /revised floor plan/)).toBeVisible();
    const box = page.getByRole('searchbox', { name: 'Search mail' });
    await box.fill('"site log"');
    await box.press('Enter');
    await expect(row(page, /site log, entry/).first()).toBeVisible();
    await expect(async () => {
      await list.evaluate((grid) => {
        const scroller = grid.querySelector('.message-list') ?? grid;
        scroller.scrollTop = scroller.scrollHeight;
      });
      // Scrolled to the end of the first page of hits, the next one is asked for.
      expect(app.bridge.callsOf('search').filter((call) => call.args.request?.after ?? call.args.after).length)
        .toBeGreaterThan(0);
    }).toPass({ timeout: 30_000 });
  });
});

test('Mark all as read: every message of the folder, its count at once', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const inbox = mailbox(page, 'Work', /^Inbox/);
  await expect(inbox.locator('.pill')).toBeVisible();
  await expect(messageList(page).locator('.message-row.unread').first()).toBeVisible();
  await inbox.click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: 'Mark all as read' }).click();
  await expect(folderMenu(page)).toBeHidden();
  await expect(inbox.locator('.pill')).toHaveCount(0);
  await expect(messageList(page).locator('.message-row.unread')).toHaveCount(0);
  await expect(page.getByText(/^Marked( \d+ messages)? as read$/)).toBeVisible();
  expect(app.bridge.callsOf('mark_mailbox_read')).toHaveLength(1);
  // Read again after a reload of the counts, and nothing left to mark.
  await mailbox(page, 'Work', 'Receipts').click();
  await inbox.click();
  await expect(row(page, /revised floor plan/)).not.toHaveClass(/unread/);
  await inbox.click({ button: 'right' });
  await expect(folderMenu(page).getByRole('menuitem', { name: 'Mark all as read' })).toBeDisabled();
  await page.keyboard.press('Escape');
});

test('account header: the dot and the name line up with the folder icons and names', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const header = page.locator('.account-header').first();
  const x = async (locator) => (await locator.boundingBox()).x;
  const entry = page.locator('.mailboxes .entry').first();
  const dot = header.locator('.connection-dot');
  const dotCentre = (await x(dot)) + (await dot.boundingBox()).width / 2;
  const iconBox = await entry.locator('svg').first().boundingBox();
  expect(Math.abs(dotCentre - (iconBox.x + iconBox.width / 2))).toBeLessThanOrEqual(0.5);
  expect(Math.abs((await x(header.locator('.ellipsis'))) - (await x(entry.locator('.label'))))).toBeLessThanOrEqual(0.5);
  // The chevron closes the row; collapsing keeps the behaviour.
  const chevron = header.locator(':scope > svg');
  expect((await chevron.boundingBox()).x).toBeGreaterThan((await x(header.locator('.ellipsis'))));
  await expect(header).toHaveAttribute('aria-expanded', 'true');
  await header.click();
  await expect(header).toHaveAttribute('aria-expanded', 'false');
  await header.click();
  await expect(header).toHaveAttribute('aria-expanded', 'true');
});
