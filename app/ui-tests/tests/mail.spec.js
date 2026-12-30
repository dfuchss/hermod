// Flow 2: reading and triaging mail in the inbox.
import { test, expect, shoot } from '../support/fixtures.js';
import {
  dialog, expectFocusTrapAndEscape, mailbox, messageList, openMessage, reader, row, waitForInbox,
} from '../support/ui.js';

test('read a message: reader, attachments, HTML, add to contacts', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  const message = reader(page);
  await expect(message.getByText('mara@larkspur.example')).toBeVisible();
  const attachments = message.getByRole('region', { name: 'Attachments' });
  await expect(attachments.getByRole('button', { name: /^Atlas-floor-plan-rev4\.pdf/ })).toBeVisible();
  await expect(attachments.getByRole('button', { name: /^site-photo-north\.png/ })).toBeVisible();
  await expect(attachments).toContainText('2 attachments');
  await shoot(page, 'mail-reader');

  // An HTML message: the Text/HTML switch and the sandboxed frame.
  await mailbox(page, 'Personal', /^Inbox/).click();
  await openMessage(page, /Tidewater Dispatch/);
  const as = message.getByRole('group', { name: 'Show the message as' });
  await as.getByRole('button', { name: 'HTML' }).click();
  const frame = message.locator('iframe[title="Message as HTML"]');
  await expect(frame).toBeVisible();
  await expect(frame).toHaveAttribute('sandbox', /^((?!allow-scripts).)*$/);
  // The sanitised HTML, without scripts (read from the attribute: looking into the frame
  // would inject Playwright's scripts, which the sandbox refuses).
  const html = await frame.getAttribute('srcdoc');
  expect(html).toMatch(/Winter routes/i);
  expect(html).not.toMatch(/<script/i);
  await shoot(page, 'mail-reader-html');
  await as.getByRole('button', { name: 'Text' }).click();
  await expect(frame).toHaveCount(0);

  // Add the sender to the contacts from its menu: the contacts view opens a new card with the
  // address (more in address-menu.spec.js).
  await message.getByRole('button', { name: /Tidewater Bikes/ }).click();
  await page.getByRole('menu').getByRole('menuitem', { name: 'Add to contacts…' }).click();
  const contacts = page.getByRole('region', { name: 'Contacts' });
  await expect(contacts.getByRole('heading', { name: 'New contact' })).toBeVisible();
  await expect(contacts.getByRole('textbox', { name: 'Email' })).toHaveValue('dispatch@tidewater-bikes.example');
  await expect(contacts.getByRole('textbox', { name: 'Display name' })).toHaveValue('Tidewater Bikes');
  // The last word of the name is the family name.
  await expect(contacts.getByRole('textbox', { name: 'First name' })).toHaveValue('Tidewater');
  await expect(contacts.getByRole('textbox', { name: 'Last name' })).toHaveValue('Bikes');
  await shoot(page, 'mail-add-contact');
  await contacts.getByRole('button', { name: 'Save' }).click();
  await expect(contacts.getByRole('navigation', { name: 'Contact list' })
    .getByRole('button', { name: /Tidewater Bikes/ })).toBeVisible();
});

test('keyboard: j/k and arrows move, ? lists the shortcuts', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  await page.keyboard.press('j');
  await expect(reader(page).getByRole('heading', { level: 2 })).toHaveText(/site meeting moved/);
  await page.keyboard.press('ArrowDown');
  await expect(reader(page).getByRole('heading', { level: 2 })).toHaveText(/client presentation/);
  await page.keyboard.press('k');
  await expect(reader(page).getByRole('heading', { level: 2 })).toHaveText(/site meeting moved/);
  await page.keyboard.press('ArrowUp');
  await expect(reader(page).getByRole('heading', { level: 2 })).toHaveText(/revised floor plan/);

  await page.keyboard.press('?');
  const help = dialog(page);
  await expect(help).toBeVisible();
  await expect(help).toContainText('Next message');
  await expect(help).toContainText('Extend the selection');
  // The Mac's symbols (Desktop Safari says Macintosh).
  await expect(help).toContainText('⌘A');
  await shoot(page, 'mail-shortcuts');
  await expectFocusTrapAndEscape(page);
});

test.describe('on Linux', () => {
  test.use({ userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko)' });

  test('shortcuts show Ctrl and key names, not the Mac symbols', async ({ app }) => {
    const page = app.main;
    await waitForInbox(page);
    await expect(page.getByRole('button', { name: 'Settings' })).toHaveAttribute('data-tooltip', 'Settings  Ctrl+,');
    await openMessage(page, /revised floor plan/);
    await expect(page.getByRole('button', { name: 'Print' }).first()).toHaveAttribute('data-tooltip', 'Print  Ctrl+P');
    await expect(page.getByRole('button', { name: 'Reply all' }).first()).toHaveAttribute('data-tooltip', 'Reply all  Shift+R');
    await page.keyboard.press('?');
    const help = dialog(page);
    await expect(help).toContainText('Ctrl+A');
    await expect(help).toContainText('Shift+J');
    await expect(help).toContainText('Ctrl-click');
    await expect(help).not.toContainText(/[⌘⇧⌫]/);
    await page.keyboard.press('Escape');

    await page.keyboard.press('c');
    const compose = await app.compose();
    await expect(compose.getByRole('button', { name: /^Send/ })).toHaveAttribute('data-tooltip', 'Send  Ctrl+Enter');
  });
});

test('multi-select, bulk archive and delete, undo, select next', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  await page.keyboard.press('Shift+J');
  await page.keyboard.press('Shift+J');
  await expect(messageList(page).getByRole('row', { selected: true })).toHaveCount(3);
  await shoot(page, 'mail-bulk-selected');

  // Archive the three: they leave the list, the Undo toast offers them back.
  await page.keyboard.press('e');
  const undo = page.getByRole('button', { name: 'Undo' });
  await expect(page.getByText('Archived 3 messages')).toBeVisible();
  await expect(row(page, /revised floor plan/)).toHaveCount(0);
  await expect(row(page, /client presentation/)).toHaveCount(0);
  // The next message is selected.
  await expect(messageList(page).getByRole('row', { selected: true })).toHaveCount(1);
  await expect(reader(page).getByRole('heading', { level: 2 })).toHaveText(/Load calculations/);
  await shoot(page, 'mail-bulk-archived');
  await undo.click();
  await expect(row(page, /revised floor plan/)).toBeVisible();
  await expect(row(page, /client presentation/)).toBeVisible();

  // Delete two: they go to Trash.
  await openMessage(page, /Kenji|Lunch on Friday/);
  await page.keyboard.press('Shift+J');
  await page.keyboard.press('Delete');
  await expect(page.getByText('Moved 2 messages to Trash')).toBeVisible();
  await expect(row(page, /Lunch on Friday/)).toHaveCount(0);
  await expect(row(page, /venue shortlist/)).toHaveCount(0);
  await mailbox(page, 'Work', 'Trash').click();
  await expect(row(page, /Lunch on Friday/)).toBeVisible();
  await expect(row(page, /venue shortlist/)).toBeVisible();
});

test('own Markdown shows formatted, its source a click away; a forged sender stays text', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const message = reader(page);
  const as = message.getByRole('group', { name: 'Show the message as' });
  const formatted = message.locator('iframe[title="Formatted message"]');

  // Written in Hermod and sent: formatted at once, in the same sandbox as HTML mail.
  await mailbox(page, 'Work', 'Sent').click();
  await openMessage(page, /Studio handover notes/);
  await expect(as.getByRole('button', { name: 'Formatted' })).toHaveAttribute('aria-pressed', 'true');
  await expect(formatted).toBeVisible();
  await expect(formatted).toHaveAttribute('sandbox', '');
  const html = await formatted.getAttribute('srcdoc');
  for (const element of [
    '<h2>Studio handover</h2>', '<strong>short version</strong>', '<em>lighting test</em>',
    '<li>Keys are with reception</li>', '<blockquote>', '<code>02:00</code>',
  ]) {
    expect(html).toContain(element);
  }
  // Its table has borders and its columns' alignment.
  expect(html).toMatch(/<th style="border:1px solid[^"]*text-align:right[^"]*">Hours<\/th>/);
  expect(html).toMatch(/<td style="border:1px solid[^"]*text-align:center">Tuesday<\/td>/);
  // Its link goes through Hermod's confirmation, as links in HTML mail do.
  expect(html).toMatch(/<a href="[^"]*hermod-link[^"]*wiki\.larkspur\.example[^"]*"[^>]*>the studio wiki<\/a>/);
  expect(html).not.toMatch(/<script/i);
  // Never the choice for HTML mail: this is the user's own.
  await expect(message.locator('details.html-choice')).toHaveCount(0);
  await shoot(page, 'mail-reader-markdown');

  // The source: the Markdown as written.
  await as.getByRole('button', { name: 'Markdown' }).click();
  await expect(formatted).toHaveCount(0);
  await expect(message.locator('pre.body')).toContainText('**short version**');
  await expect(message.locator('pre.body')).toContainText('## Studio handover');
  await as.getByRole('button', { name: 'Formatted' }).click();
  await expect(formatted).toBeVisible();

  // A mail to oneself, in the Inbox (the copy in Sent proves it is the user's): formatted.
  await mailbox(page, 'Work', /^Inbox/).click();
  const list = messageList(page);
  await expect(async () => {
    // The rows scroll inside the grid (its column headers, when shown, stay above them).
    await list.evaluate((grid) => {
      const scroller = grid.querySelector('.message-list') ?? grid;
      scroller.scrollTop = scroller.scrollHeight;
    });
    await expect(row(page, /Note to self: parking permit/)).toBeVisible({ timeout: 1000 });
  }).toPass({ timeout: 30_000 });
  await openMessage(page, /Note to self: parking permit/);
  await expect(formatted).toHaveAttribute('srcdoc', /<strong>Renew<\/strong>/);

  // The user's address claimed by someone else (in Junk): the text, no switch, no frame.
  await mailbox(page, 'Work', 'Junk').click();
  await openMessage(page, /mailbox is almost full/);
  await expect(message.locator('pre.body')).toContainText('**Action needed:**');
  await expect(message.locator('iframe')).toHaveCount(0);
  await expect(as).toHaveCount(0);
});

test('Ctrl+A selects the text of the open message, or the messages of the list', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  const selected = () => page.evaluate(() => getSelection().toString().trim());
  // From the message: its text, nothing around it.
  await reader(page).locator('pre.body').click({ position: { x: 5, y: 5 } });
  await page.keyboard.press('ControlOrMeta+a');
  await expect.poll(selected).toMatch(/^Hi Robin,[^]*larkspur\.example$/);
  // From the list: its messages, no text.
  await page.evaluate(() => getSelection().removeAllRanges());
  await row(page, /revised floor plan/).click();
  await page.keyboard.press('ControlOrMeta+a');
  await expect(page.getByText(/\d+ messages selected/).first()).toBeVisible();
  expect(await selected()).toBe('');
});

test('sent mail gets no sender-domain check, received mail does', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  const domain = reader(page).getByRole('group', { name: 'Sender domain' });
  await expect(domain).toBeVisible();
  const checks = app.bridge.callsOf('check_message_authentication').length;
  await mailbox(page, 'Work', 'Sent').click();
  await openMessage(page, /Stair core position/);
  await expect(reader(page)).toContainText('Moving it two metres east');
  await expect(domain).toHaveCount(0);
  // Not even asked for: no DNS lookups for mail in Sent.
  expect(app.bridge.callsOf('check_message_authentication')).toHaveLength(checks);
});
