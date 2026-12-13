// Reading a message in a window of its own: opened by a double-click, Mod+O or the toolbar,
// one window per message, following what happens to the message elsewhere.
import { test, expect, shoot } from '../support/fixtures.js';
import { messageList, openMessage, reader, row, waitForInbox } from '../support/ui.js';

const FLOOR_PLAN = /revised floor plan/;

/** The labels of the open message windows. */
const messageWindows = (app) => [...app.bridge.windows].filter((label) => label.startsWith('message-'));

test('double-click opens the message in a window of its own; again, it comes forward', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await row(page, FLOOR_PLAN).getByRole('gridcell').first().dblclick();
  const window = await app.message();
  const message = reader(window);
  // The same reader as the pane: subject, sender, attachments and the actions.
  await expect(message.getByRole('heading', { level: 2 })).toContainText('Atlas: revised floor plan');
  await expect(message.getByText('mara@larkspur.example')).toBeVisible();
  await expect(message.getByRole('region', { name: 'Attachments' })).toContainText('2 attachments');
  const actions = message.getByRole('toolbar', { name: 'Message actions' });
  for (const name of ['Reply', 'Reply all', 'Forward', 'Delete', 'Move to mailbox', 'Print', 'Remove flag']) {
    await expect(actions.getByRole('button', { name, exact: true })).toBeVisible();
  }
  // It is the window already: no button to open it again, and the title is the subject.
  await expect(actions.getByRole('button', { name: 'Open in new window' })).toHaveCount(0);
  await expect.poll(() => app.bridge.callsOf('message_window_title').at(-1)?.args.title)
    .toBe('Atlas: revised floor plan for the north wing');
  // Opening it reads it.
  await expect(row(page, FLOOR_PLAN)).not.toHaveClass(/unread/);
  await shoot(window, 'message-window');

  // A second double-click brings that window forward instead of opening another.
  await row(page, FLOOR_PLAN).getByRole('gridcell').first().dblclick();
  await expect.poll(() => app.bridge.callsOf('open_message_window').length).toBe(2);
  await page.waitForTimeout(500);
  expect(messageWindows(app)).toHaveLength(1);

  // A flag removed in the window shows in the main window's list.
  await actions.getByRole('button', { name: 'Remove flag' }).click();
  await expect(row(page, FLOOR_PLAN).getByLabel('Flagged')).toHaveCount(0);
  await expect(actions.getByRole('button', { name: 'Flag', exact: true })).toBeVisible();
  // And one set in the main window shows in the message window.
  await openMessage(page, FLOOR_PLAN);
  await page.keyboard.press('s');
  await expect(actions.getByRole('button', { name: 'Remove flag' })).toBeVisible();
});

test('Mod+O and the toolbar open the message window; delete there closes it, with Undo', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /site meeting moved/);
  await expect(reader(page).getByRole('button', { name: 'Open in new window' })).toBeVisible();
  await page.keyboard.press('ControlOrMeta+o');
  const window = await app.message();
  await expect(reader(window).getByRole('heading', { level: 2 })).toContainText('site meeting moved');

  // Delete in the window: it closes, the main window confirms it and offers Undo.
  await window.keyboard.press('Delete');
  await app.bridge.waitForWindow(/^message-/, { gone: true });
  await expect(page.getByText('Moved to Trash')).toBeVisible();
  await expect(row(page, /site meeting moved/)).toHaveCount(0);
  await page.getByRole('button', { name: 'Undo' }).click();
  await expect(row(page, /site meeting moved/)).toBeVisible();

  // The toolbar button opens it again (a new window: the last one is gone).
  await openMessage(page, /site meeting moved/);
  await reader(page).getByRole('button', { name: 'Open in new window' }).click();
  await app.bridge.waitForWindow(/^message-/);
  expect(messageWindows(app)).toHaveLength(1);
});

test('a message deleted in the main window shows as gone in its window', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await row(page, FLOOR_PLAN).getByRole('gridcell').first().dblclick();
  const window = await app.message();
  await expect(reader(window).getByRole('heading', { level: 2 })).toContainText('revised floor plan');
  await openMessage(page, FLOOR_PLAN);
  await page.keyboard.press('Delete');
  await expect(page.getByText('Moved to Trash')).toBeVisible();
  const gone = window.getByRole('alert').filter({ hasText: 'This message is no longer here' });
  await expect(gone).toBeVisible();
  await shoot(window, 'message-window-gone');
  await gone.getByRole('button', { name: 'Close' }).click();
  await app.bridge.waitForWindow(/^message-/, { gone: true });
});

test('a delete undone in the main window brings the message back into its window', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await row(page, FLOOR_PLAN).getByRole('gridcell').first().dblclick();
  const window = await app.message();
  const heading = reader(window).getByRole('heading', { level: 2 });
  await expect(heading).toContainText('revised floor plan');
  await openMessage(page, FLOOR_PLAN);
  await page.keyboard.press('Delete');
  const gone = window.getByRole('alert').filter({ hasText: 'This message is no longer here' });
  await expect(gone).toBeVisible();

  // Undo: the window shows the message again, and follows its flags as before.
  await page.getByRole('button', { name: 'Undo' }).click();
  await expect(row(page, FLOOR_PLAN)).toBeVisible();
  await expect(gone).toHaveCount(0);
  await expect(heading).toContainText('revised floor plan');
  const actions = reader(window).getByRole('toolbar', { name: 'Message actions' });
  await expect(actions.getByRole('button', { name: 'Remove flag' })).toBeVisible();
  await openMessage(page, FLOOR_PLAN);
  await page.keyboard.press('s');
  await expect(actions.getByRole('button', { name: 'Flag', exact: true })).toBeVisible();

  // A double-click brings that window forward rather than opening another.
  await row(page, FLOOR_PLAN).getByRole('gridcell').first().dblclick();
  await expect.poll(() => app.bridge.callsOf('open_message_window').length).toBe(2);
  await page.waitForTimeout(500);
  expect(messageWindows(app)).toHaveLength(1);
});

test('stacked layout: a double-click opens the message window too', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('ControlOrMeta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'General' }).click();
  await settings.getByRole('button', { name: 'List above message', exact: true }).click();
  await settings.getByRole('button', { name: 'Close settings' }).click();
  await waitForInbox(page);
  await expect(messageList(page).getByRole('columnheader').first()).toBeVisible();
  await row(page, FLOOR_PLAN).getByRole('gridcell').nth(1).dblclick();
  const window = await app.message();
  await expect(reader(window).getByRole('heading', { level: 2 })).toContainText('revised floor plan');
});

test('a double-click on a draft opens it in the compose window', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  // Left in Drafts by another client; a search lists it among the messages.
  const box = page.getByRole('searchbox', { name: 'Search mail' });
  await box.fill('Glazing samples');
  await box.press('Enter');
  await row(page, /Glazing samples/).getByRole('gridcell').first().dblclick();
  const compose = await app.compose();
  await expect(compose.getByRole('textbox', { name: 'Subject' })).toHaveValue('Glazing samples: open questions');
  expect(messageWindows(app)).toHaveLength(0);
});
